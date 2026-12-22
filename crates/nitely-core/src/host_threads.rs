//! Issues linked to the agent host threads that work on them, and what those threads are told
//! (NIT-805, NIT-804, NIT-809; docs/host-threads.md). The one host so far is T3 Code on this
//! machine, reached through its own `t3` command. Nothing here leaves the machine's own host: no
//! issue is made in a remote tracker, and no listener is opened.
//!
//! Three records stay apart: the decision (`ask`) and the approval (`approval`) are the person's,
//! and `host_delivery` holds only the telling: whether it went out, whether the agent picked it up,
//! and how the run it started ended.
//!
//! A message to a thread starts a turn there, so `before_look` and `judge` decide, over plain data,
//! when one may go. They send only to a thread that finished its turn normally. One the person
//! stopped, archived or settled is never woken: it becomes a handoff in the Inbox instead. A send
//! is claimed in the database first, and one whose outcome is unknown is never repeated without
//! evidence that nothing arrived.

use anyhow::{bail, Context, Result};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::db::Db;
use crate::issues::Actor;

/// The event that says a thread needs the person's look: an Inbox notice until dismissed.
pub const HANDOFF: &str = "thread_handoff";
/// The event a delivery to a thread leaves on the issue.
const DELIVERED: &str = "thread_told";
const LINKED: &str = "thread_linked";
const ACTOR: &str = "nitely:threads";
/// How many times one message is tried.
const MAX_ATTEMPTS: i64 = 2;
/// A send that began this long ago and said nothing died with its process.
const SEND_LEASE: i64 = 10 * 60;
/// How long a session is quiet before its thread is looked at for a stopped run.
const QUIET: i64 = 10 * 60;
/// How long after a normal end of turn an issue still In Progress counts as left behind.
const LEFT: i64 = 6 * 3600;
/// How long a told agent has to pick its answer up.
const PICKUP: i64 = 30 * 60;
/// Threads looked at in one round.
const LOOKS: usize = 10;

/// What the app may do with linked threads on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Look at their state, and hand over what needs the person.
    Observe,
    /// Also tell an idle thread that its question is answered, which starts a turn there.
    Send,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Completed,
    Failed,
    Interrupted,
    Cancelled,
    /// Running, queued, waiting, or a state this build does not know: never written to.
    Busy,
}

/// A thread as its host shows it now.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub missing: bool,
    pub state: RunState,
    pub state_name: String,
    pub run: Option<String>,
    pub archived: bool,
    pub settled: bool,
    pub snoozed: bool,
    /// It waits on a question or a permission: the host would take a message as the answer.
    pub asking: bool,
    pub url: Option<String>,
    /// Its latest messages, to find one already sent.
    pub messages: Vec<String>,
}

/// An agent host on this machine.
pub trait Host {
    fn environment(&self) -> &str;
    fn show(&self, thread: &str) -> Result<Seen>;
    /// Sends one message and returns the run it started. An error leaves its outcome unknown.
    fn send(&self, thread: &str, text: &str) -> Result<Option<String>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Answer,
    Stopped,
}

/// What the board says about a delivery.
#[derive(Debug, Clone, Default)]
struct Facts {
    issue_state: String,
    issue_closed: bool,
    /// Another agent holds the issue.
    held_by: Option<String>,
    /// The thread's own agent holds it.
    own: bool,
    /// Archived project, paused crew, or work the person holds.
    paused: Option<&'static str>,
    /// A submit, land or crew worker runs for the issue.
    job: bool,
    requested: bool,
    attempts: i64,
    run_before: Option<String>,
    may_send: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Send,
    /// The earlier send did arrive.
    Arrived,
    Wait(&'static str),
    HandOff(String),
    Close(String),
}

/// What the board alone decides, before the host is asked anything.
fn before_look(kind: Kind, f: &Facts) -> Option<Step> {
    if f.issue_closed {
        return Some(Step::Close(format!("the issue is {}", f.issue_state)));
    }
    if let Some(other) = &f.held_by {
        return Some(Step::Close(format!("{other} holds the issue now")));
    }
    // Only its owner's thread is ever retried.
    if kind == Kind::Stopped && (!f.own || f.issue_state != "In Progress") {
        return Some(Step::Close("the issue moved on".into()));
    }
    if let Some(why) = f.paused {
        return Some(Step::Wait(why));
    }
    if f.job {
        return Some(Step::Wait("a job of the issue is running"));
    }
    if !matches!(f.issue_state.as_str(), "Todo" | "In Progress" | "In Review") {
        return Some(Step::Wait("the issue waits in another state"));
    }
    None
}

/// What the thread's own state decides. `marker` is what an earlier send of this carried.
fn judge(kind: Kind, f: &Facts, seen: &Seen, marker: &str) -> Step {
    if f.attempts > 0 && seen.messages.iter().any(|m| m.contains(marker)) {
        return Step::Arrived;
    }
    if seen.missing {
        return Step::HandOff("its thread is gone".into());
    }
    if seen.archived {
        return Step::HandOff("its thread is archived".into());
    }
    if seen.asking {
        return Step::Wait("the thread waits on a question of its own");
    }
    if seen.state == RunState::Busy {
        return Step::Wait("the thread is busy");
    }
    if f.attempts > 0 && seen.run != f.run_before {
        return Step::HandOff("an earlier message may have reached it, and the thread has run since".into());
    }
    if seen.state == RunState::Cancelled {
        return Step::HandOff("its run was canceled, and a canceled run is not resumed".into());
    }
    if seen.settled {
        return Step::HandOff("its thread is settled".into());
    }
    if seen.snoozed {
        return Step::Wait("the thread is snoozed");
    }
    match (kind, seen.state) {
        (Kind::Stopped, RunState::Completed) if !f.requested => return Step::HandOff("its turn ended and the issue is still In Progress".into()),
        (_, RunState::Failed) if !f.requested => return Step::HandOff("its last run failed".into()),
        (_, RunState::Interrupted) if !f.requested => return Step::HandOff("its last run was interrupted".into()),
        _ => {}
    }
    if f.attempts >= MAX_ATTEMPTS {
        return Step::HandOff("it could not be told".into());
    }
    if !f.may_send {
        return Step::HandOff("its thread is idle".into());
    }
    Step::Send
}

/// An issue's link to a thread.
#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub id: i64,
    pub host: String,
    pub environment: String,
    pub thread: String,
    pub project: Option<String>,
    pub issue_key: String,
    /// The issue's canonical link, on loopback.
    pub issue_url: String,
    pub session_id: String,
    /// The way back to the thread.
    pub return_url: String,
    pub native_link: Option<String>,
    pub run_id: Option<String>,
    pub host_state: Option<String>,
    pub observed_at: Option<i64>,
    /// The newest event the thread was told.
    pub last_event: Option<i64>,
}

const LINK_COLUMNS: &str = "l.id, l.host, l.environment, l.thread, i.project, l.issue_key, l.session_id, l.return_url,
    COALESCE(l.native_link, (SELECT n.native_link FROM host_thread n WHERE n.environment = l.environment AND n.native_link IS NOT NULL ORDER BY n.updated_at DESC LIMIT 1)),
    l.run_id, l.host_state, l.observed_at,
    (SELECT MAX(d.id) FROM host_delivery d WHERE d.link_id = l.id AND d.sent_at IS NOT NULL)";

fn link_from_row(r: &Row) -> rusqlite::Result<Link> {
    let issue_key: String = r.get(5)?;
    Ok(Link {
        id: r.get(0)?,
        host: r.get(1)?,
        environment: r.get(2)?,
        thread: r.get(3)?,
        project: r.get(4)?,
        issue_url: crate::links::issue_url(&issue_key),
        issue_key,
        session_id: r.get(6)?,
        return_url: r.get(7)?,
        native_link: r.get(8)?,
        run_id: r.get(9)?,
        host_state: r.get(10)?,
        observed_at: r.get(11)?,
        last_event: r.get(12)?,
    })
}

/// One thing a thread is to be told, with its delivery, pickup and outcome.
#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub id: i64,
    pub issue_key: String,
    pub kind: String,
    pub ask_id: Option<i64>,
    /// The ask's or the issue's link.
    pub url: String,
    pub thread: String,
    pub return_url: String,
    pub state: String,
    pub detail: String,
    pub attempts: i64,
    pub snoozed_until: i64,
    pub sent_at: Option<i64>,
    pub acknowledged_at: Option<i64>,
    pub run_id: Option<String>,
    pub outcome: Option<String>,
}

struct Open {
    d: Delivery,
    environment: String,
    requested: bool,
    run_before: Option<String>,
    claimed_at: Option<i64>,
    checks: i64,
}

/// A thread an agent session runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub environment: String,
    pub thread: String,
}

/// A host's id: one word that is not an option, so it is safe as a command's argument.
fn check_id(what: &str, id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 512 || id.starts_with('-') || !id.chars().all(|c| c.is_ascii_alphanumeric() || "-_:.%".contains(c)) {
        bail!("{id:?} is not a {what} id");
    }
    Ok(())
}

fn check_url(url: &str) -> Result<()> {
    let web = url.starts_with("https://") || url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost") || url.starts_with("t3code://");
    if !web || url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control() || "()<>[]\"`".contains(c)) {
        bail!("{url:?} is not a link to a thread");
    }
    Ok(())
}

/// T3 Code's own link to a thread, as its `thread show` prints it.
fn t3_url(place: &Place) -> String {
    let encoded: String = place.thread.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("https://app.t3.codes/threads/{}/{encoded}", place.environment)
}

impl Db {
    /// Links `key` to the thread `session` runs in. `by_hand` also restores a link that was
    /// removed; an automatic one never does.
    pub fn link_thread(&self, key: &str, place: &Place, session: &str, url: Option<&str>, by_hand: bool) -> Result<Link> {
        check_id("environment", &place.environment)?;
        check_id("thread", &place.thread)?;
        let url = url.map(str::to_string).unwrap_or_else(|| t3_url(place));
        check_url(&url)?;
        let issue = self.issue(key)?.with_context(|| format!("no issue {key}"))?;
        let ts = crate::db::now();
        self.saw_thread_session(place, session)?;
        let new = self.conn.execute(
            "INSERT OR IGNORE INTO host_thread (host, environment, thread, issue_key, session_id, return_url, created_at, updated_at)
             VALUES ('t3', ?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![place.environment, place.thread, issue.key, session, url, ts],
        )? > 0;
        let back = by_hand
            && self.conn.execute(
                "UPDATE host_thread SET unlinked_at = NULL, updated_at = ?4 WHERE environment = ?1 AND thread = ?2 AND issue_key = ?3 AND unlinked_at IS NOT NULL",
                params![place.environment, place.thread, issue.key, ts],
            )? > 0;
        if new || back {
            self.log_event(&Actor::Agent(session.into()), Some(&issue.key), None, LINKED, &format!("Linked to its [T3 thread]({url})"))?;
        }
        self.thread_links(Some(&issue.key), true)?.into_iter().find(|l| l.environment == place.environment && l.thread == place.thread).context("the link vanished")
    }

    /// Removes the link; what it still had to say is dropped with it.
    pub fn unlink_thread(&self, key: &str, place: &Place) -> Result<bool> {
        let ts = crate::db::now();
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let id: Option<i64> = tx
            .query_row(
                "UPDATE host_thread SET unlinked_at = ?4, updated_at = ?4 WHERE environment = ?1 AND thread = ?2 AND issue_key = ?3 COLLATE NOCASE AND unlinked_at IS NULL RETURNING id",
                params![place.environment, place.thread, key, ts],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = id {
            tx.execute("UPDATE host_delivery SET state = 'done', outcome = 'unlinked', updated_at = ?2 WHERE link_id = ?1 AND state IN ('waiting', 'handed_off')", params![id, ts])?;
        }
        tx.commit()?;
        Ok(id.is_some())
    }

    /// Whether the host's own tracker takes a loopback link, as an agent found out: known for every
    /// thread there, so no other agent tries again.
    pub fn set_native_link(&self, link: i64, accepted: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE host_thread SET native_link = ?2 WHERE id = ?1",
            params![link, if accepted { "accepted" } else { "rejected" }],
        )?;
        // The newest answer holds for the whole environment.
        self.conn.execute("UPDATE host_thread SET native_link = NULL WHERE id != ?1 AND environment = (SELECT environment FROM host_thread WHERE id = ?1)", [link])?;
        Ok(())
    }

    /// The links in place, of one issue or all; `closed` counts closed issues' too.
    pub fn thread_links(&self, key: Option<&str>, closed: bool) -> Result<Vec<Link>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {LINK_COLUMNS} FROM host_thread l JOIN issue i ON i.key = l.issue_key
             WHERE l.unlinked_at IS NULL AND (?1 IS NULL OR l.issue_key = ?1 COLLATE NOCASE) AND (?2 OR i.state_type NOT IN ('completed', 'canceled')) ORDER BY l.id"
        ))?;
        let rows = stmt.query_map(params![key, closed], link_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Notes that `session` runs in the thread, so what an earlier session of it asked is its own.
    pub fn saw_thread_session(&self, place: &Place, session: &str) -> Result<()> {
        let ts = crate::db::now();
        self.conn.execute(
            "INSERT INTO host_thread_session (environment, thread, session_id, seen_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (environment, thread, session_id) DO UPDATE SET seen_at = excluded.seen_at",
            params![place.environment, place.thread, session, ts],
        )?;
        self.conn.execute(
            "UPDATE host_thread SET session_id = ?3, updated_at = ?4 WHERE environment = ?1 AND thread = ?2 AND session_id != ?3",
            params![place.environment, place.thread, session, ts],
        )?;
        Ok(())
    }

    /// Every session the thread has had.
    pub fn thread_sessions(&self, place: &Place) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT session_id FROM host_thread_session WHERE environment = ?1 AND thread = ?2 ORDER BY seen_at DESC")?;
        let rows = stmt.query_map(params![place.environment, place.thread], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn deliveries_where(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Open>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT d.id, d.issue_key, d.kind, d.ask_id, l.thread, l.return_url, d.state, d.detail, d.attempts, d.snoozed_until, d.sent_at,
                    d.acknowledged_at, d.run_id, d.outcome, l.environment, d.requested, d.run_before, d.claimed_at, d.checks
             FROM host_delivery d JOIN host_thread l ON l.id = d.link_id WHERE {filter}"
        ))?;
        let rows = stmt.query_map(args, |r| {
            let (issue_key, ask_id): (String, Option<i64>) = (r.get(1)?, r.get(3)?);
            Ok(Open {
                d: Delivery {
                    id: r.get(0)?,
                    url: ask_id.map(crate::links::ask_url).unwrap_or_else(|| crate::links::issue_url(&issue_key)),
                    issue_key,
                    kind: r.get(2)?,
                    ask_id,
                    thread: r.get(4)?,
                    return_url: r.get(5)?,
                    state: r.get(6)?,
                    detail: r.get(7)?,
                    attempts: r.get(8)?,
                    snoozed_until: r.get(9)?,
                    sent_at: r.get(10)?,
                    acknowledged_at: r.get(11)?,
                    run_id: r.get(12)?,
                    outcome: r.get(13)?,
                },
                environment: r.get(14)?,
                requested: r.get(15)?,
                run_before: r.get(16)?,
                claimed_at: r.get(17)?,
                checks: r.get(18)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The deliveries of one issue or all, newest first; without `all`, only those not settled.
    pub fn thread_deliveries(&self, key: Option<&str>, all: bool) -> Result<Vec<Delivery>> {
        self.settle_deliveries()?;
        let found = self.deliveries_where(
            "(?1 IS NULL OR d.issue_key = ?1 COLLATE NOCASE) AND (?2 OR d.state NOT IN ('done', 'dismissed')) ORDER BY d.id DESC LIMIT 200",
            &[&key, &all],
        )?;
        Ok(found.into_iter().map(|o| o.d).collect())
    }

    pub fn dismiss_delivery(&self, id: i64) -> Result<()> {
        self.change_delivery(id, "state = 'dismissed'", "it is settled, or going out right now")
    }

    /// Says nothing about it until `minutes` from now.
    pub fn snooze_delivery(&self, id: i64, minutes: i64) -> Result<()> {
        if !(1..=60 * 24 * 30).contains(&minutes) {
            bail!("snooze takes 1 minute to 30 days");
        }
        self.change_delivery(id, &format!("snoozed_until = {}", crate::db::now() + minutes * 60), "it is settled, or going out right now")
    }

    fn change_delivery(&self, id: i64, set: &str, why_not: &str) -> Result<()> {
        let n = self.conn.execute(&format!("UPDATE host_delivery SET {set}, updated_at = ?2 WHERE id = ?1 AND state IN ('waiting', 'sent', 'handed_off')"), params![id, crate::db::now()])?;
        if n == 0 {
            bail!("no open delivery {id}: {why_not}");
        }
        Ok(())
    }

    /// Asks for a handed-off message to be tried once more, by the next round and under the same
    /// checks: a canceled, archived or settled thread still refuses it.
    pub fn retry_delivery(&self, id: i64) -> Result<()> {
        let o = self.deliveries_where("d.id = ?1", &[&id])?.pop().with_context(|| format!("no delivery {id}"))?;
        if o.d.state != "handed_off" {
            bail!("delivery {id} is {}: only a handed-off one is retried", o.d.state);
        }
        if o.d.sent_at.is_some() {
            bail!("delivery {id} already reached its thread; it is not sent twice. Open the thread: {}", o.d.return_url);
        }
        if o.d.attempts >= MAX_ATTEMPTS {
            bail!("delivery {id} was tried {MAX_ATTEMPTS} times; open the thread: {}", o.d.return_url);
        }
        self.conn.execute(
            "UPDATE host_delivery SET state = 'waiting', requested = 1, next_at = 0, snoozed_until = 0, updated_at = ?2 WHERE id = ?1 AND state = 'handed_off'",
            params![id, crate::db::now()],
        )?;
        Ok(())
    }

    /// Queues what linked threads are owed, once each: decisions still open and answers not picked up.
    fn queue_deliveries(&self) -> Result<()> {
        let ts = crate::db::now();
        for (kind, which) in [("decision", "a.answer IS NULL AND a.closed IS NULL"), ("answer", "a.answer IS NOT NULL AND a.delivered_at IS NULL AND a.answered_at >= l.created_at")] {
            self.conn.execute(
                &format!(
                    "INSERT OR IGNORE INTO host_delivery (link_id, issue_key, kind, ask_id, dedupe, state, created_at, updated_at)
                     SELECT l.id, l.issue_key, ?1, a.id, ?1 || ':' || a.id, 'waiting', ?2, ?2
                     FROM host_thread l JOIN ask a ON a.issue_key = l.issue_key COLLATE NOCASE
                     JOIN host_thread_session s ON s.environment = l.environment AND s.thread = l.thread AND s.session_id = a.asked_by
                     WHERE l.unlinked_at IS NULL AND {which}"
                ),
                params![kind, ts],
            )?;
        }
        Ok(())
    }

    /// Settles what the board already answers: an answer its agent read, a decision made.
    fn settle_deliveries(&self) -> Result<()> {
        let ts = crate::db::now();
        self.conn.execute(
            "UPDATE host_delivery SET state = 'done', outcome = 'picked up', updated_at = ?1,
                    acknowledged_at = (SELECT delivered_at FROM ask WHERE id = ask_id)
             WHERE kind = 'answer' AND state IN ('waiting', 'sent', 'handed_off') AND EXISTS (SELECT 1 FROM ask WHERE id = ask_id AND delivered_at IS NOT NULL)",
            [ts],
        )?;
        self.conn.execute(
            "UPDATE host_delivery SET state = 'done', outcome = 'decided', updated_at = ?1
             WHERE kind = 'decision' AND state IN ('waiting', 'sent') AND NOT EXISTS (SELECT 1 FROM ask WHERE id = ask_id AND answer IS NULL AND closed IS NULL)",
            [ts],
        )?;
        Ok(())
    }

    /// What a thread hears when an agent session (re)connects in it: its open questions, its
    /// answers and its handoffs, less what was dismissed or snoozed. Links only: `get_answer`
    /// reads an answer, and that marks it picked up.
    pub fn thread_catch_up(&self, place: &Place, session: &str) -> Result<Option<String>> {
        self.saw_thread_session(place, session)?;
        self.queue_deliveries()?;
        self.settle_deliveries()?;
        let now = crate::db::now();
        let open = self.deliveries_where(
            "l.environment = ?1 AND l.thread = ?2 AND l.unlinked_at IS NULL AND d.snoozed_until <= ?3 AND d.state IN ('waiting', 'sent', 'handed_off')
             AND EXISTS (SELECT 1 FROM active_issue i WHERE i.key = d.issue_key AND i.state_type NOT IN ('completed', 'canceled')) ORDER BY d.id LIMIT 10",
            &[&place.environment, &place.thread, &now],
        )?;
        if open.is_empty() {
            return Ok(None);
        }
        let mut text = String::from("Nitely, for this thread:");
        for o in &open {
            let d = &o.d;
            text.push_str("\n- ");
            text.push_str(&match (d.kind.as_str(), d.ask_id) {
                ("decision", Some(id)) => format!("[Ask {id}]({}) on {} still waits for the person. Show them the link; do not ask again.", d.url, d.issue_key),
                ("answer", Some(id)) => format!("[Ask {id}]({}) on {} is answered. Read it with get_answer.", d.url, d.issue_key),
                _ => format!("[{}]({}) was left unfinished: {}. Read its timeline before you go on.", d.issue_key, d.url, d.detail),
            });
            if d.kind == "decision" && d.state == "waiting" {
                self.conn.execute("UPDATE host_delivery SET state = 'sent', sent_at = ?2, detail = 'told in its thread', updated_at = ?2 WHERE id = ?1 AND state = 'waiting'", params![d.id, now])?;
            }
        }
        Ok(Some(text))
    }

    /// The thread's own agent just asked `ask` and is given its link to show there.
    pub fn told_decision(&self, ask: i64) -> Result<()> {
        self.queue_deliveries()?;
        self.conn.execute(
            "UPDATE host_delivery SET state = 'sent', sent_at = ?2, detail = 'told in its thread', updated_at = ?2 WHERE dedupe = 'decision:' || ?1 AND state = 'waiting'",
            params![ask, crate::db::now()],
        )?;
        Ok(())
    }

    fn delivery_facts(&self, o: &Open, may_send: bool) -> Result<Facts> {
        let issue = self.issue(&o.d.issue_key)?.with_context(|| format!("no issue {}", o.d.issue_key))?;
        let sessions = self.thread_sessions(&Place { environment: o.environment.clone(), thread: o.d.thread.clone() })?;
        let project = issue.project.clone().unwrap_or_default();
        let crew_paused: bool = self.conn.query_row("SELECT EXISTS (SELECT 1 FROM crew_control WHERE project = ?1 COLLATE NOCASE AND paused = 1)", [&project], |r| r.get(0))?;
        let paused = if self.project_archived(&project)? {
            Some("the project is archived")
        } else if crew_paused {
            Some("the project's work is paused")
        } else if issue.owner == "human" {
            Some("the issue is the person's own work")
        } else {
            None
        };
        let own = issue.claimed_by.as_ref().is_some_and(|c| sessions.contains(c));
        Ok(Facts {
            issue_closed: !issue.is_open(),
            held_by: issue.claimed_by.clone().filter(|_| !own),
            own,
            issue_state: issue.state,
            paused,
            job: self.issue_job_runs(&o.d.issue_key)?,
            requested: o.requested,
            attempts: o.d.attempts,
            run_before: o.run_before.clone(),
            may_send,
        })
    }

    fn issue_job_runs(&self, key: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM submit_job WHERE issue_key = ?1 COLLATE NOCASE AND state IN ('queued', 'running'))
                 OR EXISTS (SELECT 1 FROM land_job WHERE issue_key = ?1 COLLATE NOCASE AND state IN ('waiting', 'landing'))
                 OR EXISTS (SELECT 1 FROM crew_worker WHERE issue_key = ?1 COLLATE NOCASE AND ended_at IS NULL)",
            [key],
            |r| r.get(0),
        )?)
    }

    /// Hands the delivery to the person: once, with one Inbox notice.
    fn hand_off(&self, o: &Open, why: &str) -> Result<()> {
        let ts = crate::db::now();
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE host_delivery SET state = 'handed_off', detail = ?2, updated_at = ?3 WHERE id = ?1 AND state = ?4",
            params![o.d.id, why, ts, o.d.state],
        )?;
        if n > 0 {
            let what = match o.d.ask_id {
                Some(id) => format!("[Ask {id}]({}) is answered, but its agent has not picked it up", o.d.url),
                None => "Its agent stopped before the work was finished".to_string(),
            };
            let text = format!("{what}: {why}. Open its [T3 thread]({}) to go on, or give {} to another agent.", o.d.return_url, o.d.issue_key);
            tx.execute("INSERT INTO event (ts, actor, issue_key, type, summary) VALUES (?1, ?2, ?3, ?4, ?5)", params![ts, ACTOR, o.d.issue_key, HANDOFF, text])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Looks again later: soon at first, then at most every 15 minutes.
    fn wait_on(&self, o: &Open, why: &str, now: i64) -> Result<()> {
        let pause = (60i64 << o.checks.min(4)).min(15 * 60);
        self.conn.execute(
            "UPDATE host_delivery SET detail = ?2, checks = checks + 1, next_at = ?3, updated_at = ?4 WHERE id = ?1 AND state = ?5",
            params![o.d.id, why, now + pause, now, o.d.state],
        )?;
        Ok(())
    }

    fn close_delivery(&self, o: &Open, outcome: &str, now: i64) -> Result<()> {
        self.conn.execute("UPDATE host_delivery SET state = 'done', outcome = ?2, updated_at = ?3 WHERE id = ?1 AND state = ?4", params![o.d.id, outcome, now, o.d.state])?;
        Ok(())
    }

    fn sent(&self, o: &Open, run: Option<&str>, now: i64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE host_delivery SET state = 'sent', sent_at = ?2, run_id = ?3, detail = '', checks = 0, next_at = ?4, updated_at = ?2 WHERE id = ?1 AND state = 'sending'",
            params![o.d.id, now, run, now + 60],
        )?;
        if n > 0 {
            let what = o.d.ask_id.map(|id| format!("that [ask {id}]({}) is answered", o.d.url)).unwrap_or_else(|| "to pick its work up again".into());
            self.log_event(&Actor::Agent(ACTOR.into()), Some(&o.d.issue_key), None, DELIVERED, &format!("Told its [T3 thread]({}) {what}", o.d.return_url))?;
        }
        Ok(())
    }

    fn observed(&self, environment: &str, thread: &str, seen: &Seen, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE host_thread SET run_id = ?3, host_state = ?4, return_url = COALESCE(?5, return_url), observed_at = ?6 WHERE environment = ?1 AND thread = ?2",
            params![environment, thread, seen.run, if seen.missing { "missing" } else { &seen.state_name }, seen.url.as_deref().filter(|u| check_url(u).is_ok()), now],
        )?;
        Ok(())
    }
}

fn marker(id: i64) -> String {
    format!("[nitely delivery {id}]")
}

/// What the thread is sent: where to look, never the person's words themselves.
fn message(d: &Delivery) -> String {
    let key = &d.issue_key;
    let what = match d.ask_id {
        Some(id) => format!("Ask {id} on {key} is answered: {}\nRead it with Nitely's get_answer (id {id}), then start_task {key} and go on. If another agent holds {key}, stop.", d.url),
        None => format!(
            "Your work on {key} stopped before it was finished: {}\nRead its timeline (get_issue) and your worktree first. Something may have run before you stopped: check what already took effect, and do not repeat a submit, a land, a push or anything sent to someone. If {key} is closed or another agent holds it, stop.",
            d.url
        ),
    };
    format!("{what}\n\n{}", marker(d.id))
}

/// What one round did.
#[derive(Debug, Default, Serialize)]
pub struct Round {
    pub sent: Vec<i64>,
    pub handed_off: Vec<i64>,
    pub errors: Vec<String>,
}

/// Looks at each thread at most once a round.
struct Looks<'a> {
    host: &'a dyn Host,
    seen: HashMap<String, Option<Seen>>,
}

impl Looks<'_> {
    /// None when the host does not answer, or this round looked at enough.
    fn at(&mut self, db: &Db, thread: &str, now: i64, errors: &mut Vec<String>) -> Result<Option<Seen>> {
        if let Some(seen) = self.seen.get(thread) {
            return Ok(seen.clone());
        }
        // A host that did not answer once will not a moment later.
        if self.seen.len() >= LOOKS || self.seen.values().any(Option::is_none) {
            return Ok(None);
        }
        let seen = match self.host.show(thread) {
            Ok(seen) => {
                db.observed(self.host.environment(), thread, &seen, now)?;
                Some(seen)
            }
            Err(e) => {
                errors.push(format!("{e:#}"));
                None
            }
        };
        self.seen.insert(thread.to_string(), seen.clone());
        Ok(seen)
    }
}

/// One round: queues what is owed, finds threads that stopped with work open, and delivers, waits
/// or hands over. Every step is in the database, so a round after a restart goes on from there, and
/// two at once do not send the same thing.
pub fn tick(db: &Db, host: &dyn Host, may_send: bool, now: i64) -> Result<Round> {
    let mut round = Round::default();
    let mut looks = Looks { host, seen: HashMap::new() };
    db.queue_deliveries()?;
    db.settle_deliveries()?;
    find_stopped(db, &mut looks, now, &mut round)?;
    let due = db.deliveries_where(
        "l.environment = ?1 AND l.unlinked_at IS NULL AND d.kind != 'decision' AND d.next_at <= ?2 AND d.snoozed_until <= ?2
         AND (d.state IN ('waiting', 'sent') OR (d.state = 'sending' AND d.claimed_at <= ?3)) ORDER BY d.next_at, d.id LIMIT 50",
        &[&host.environment(), &now, &(now - SEND_LEASE)],
    )?;
    for o in due {
        if let Err(e) = advance(db, &mut looks, &o, may_send, now, &mut round) {
            round.errors.push(format!("delivery {}: {e:#}", o.d.id));
        }
    }
    Ok(round)
}

fn advance(db: &Db, looks: &mut Looks, o: &Open, may_send: bool, now: i64, round: &mut Round) -> Result<()> {
    let kind = if o.d.kind == "answer" { Kind::Answer } else { Kind::Stopped };
    if o.d.state == "sent" {
        return follow(db, looks, o, kind, now, round);
    }
    let f = db.delivery_facts(o, may_send)?;
    let step = match before_look(kind, &f) {
        Some(step) => step,
        None => match looks.at(db, &o.d.thread, now, &mut round.errors)? {
            Some(seen) => judge(kind, &f, &seen, &marker(o.d.id)),
            None => Step::Wait("T3 Code did not answer"),
        },
    };
    match step {
        Step::Wait(why) => db.wait_on(o, why, now),
        Step::Close(why) => db.close_delivery(o, &why, now),
        Step::HandOff(why) => {
            round.handed_off.push(o.d.id);
            db.hand_off(o, &why)
        }
        Step::Arrived => {
            // Known only from the thread: put it through the same door as a send that answered.
            db.conn.execute("UPDATE host_delivery SET state = 'sending' WHERE id = ?1", [o.d.id])?;
            db.sent(o, None, now)
        }
        Step::Send => {
            let run_before = looks.seen.get(&o.d.thread).cloned().flatten().and_then(|s| s.run);
            // Claimed first: a second process, or this one after a crash, sees it began.
            let claimed = db.conn.execute(
                "UPDATE host_delivery SET state = 'sending', attempts = attempts + 1, claimed_at = ?2, run_before = ?3, updated_at = ?2
                 WHERE id = ?1 AND state = ?4 AND attempts = ?5 AND (state = 'waiting' OR claimed_at IS ?6)",
                params![o.d.id, now, run_before, o.d.state, o.d.attempts, o.claimed_at],
            )?;
            if claimed == 0 {
                return Ok(());
            }
            // The thread runs now: nothing else goes to it this round.
            if let Some(Some(seen)) = looks.seen.get_mut(&o.d.thread) {
                seen.state = RunState::Busy;
            }
            match looks.host.send(&o.d.thread, &message(&o.d)) {
                Ok(run) => {
                    round.sent.push(o.d.id);
                    db.sent(o, run.as_deref(), now)
                }
                // It stays `sending`: once its lease ends, a round looks for it in the thread.
                Err(e) => Err(e.context("the send's outcome is unknown; it is checked before any retry")),
            }
        }
    }
}

/// After a message arrived: whether the agent picked it up, and how its run ended.
fn follow(db: &Db, looks: &mut Looks, o: &Open, kind: Kind, now: i64, round: &mut Round) -> Result<()> {
    if kind == Kind::Answer && now < o.d.sent_at.unwrap_or(now) + PICKUP {
        return Ok(());
    }
    let Some(seen) = looks.at(db, &o.d.thread, now, &mut round.errors)? else { return db.wait_on(o, "T3 Code did not answer", now) };
    if !seen.missing && (seen.state == RunState::Busy || seen.asking) {
        return db.wait_on(o, "its run is going", now);
    }
    if kind == Kind::Stopped && seen.state == RunState::Completed && !seen.missing {
        return db.close_delivery(o, "its run completed", now);
    }
    db.conn.execute("UPDATE host_delivery SET outcome = ?2 WHERE id = ?1", params![o.d.id, seen.state_name])?;
    round.handed_off.push(o.d.id);
    db.hand_off(o, &format!("it was told, and its run {}", if seen.missing { "is gone" } else { "ended without it" }))
}

/// Issues In Progress whose linked thread went quiet: looks at the thread, and only what the host
/// itself says ended counts as stopped. The claim's session ends with it, so the board stops
/// showing an agent at work and another may take the issue.
fn find_stopped(db: &Db, looks: &mut Looks, now: i64, round: &mut Round) -> Result<()> {
    let quiet: Vec<(i64, String, String, String, i64)> = {
        let mut stmt = db.conn.prepare(
            "SELECT l.id, l.thread, l.issue_key, i.claimed_by, COALESCE(s.last_seen_at, l.updated_at) FROM host_thread l
             JOIN active_issue i ON i.key = l.issue_key
             JOIN host_thread_session t ON t.environment = l.environment AND t.thread = l.thread AND t.session_id = i.claimed_by
             LEFT JOIN session s ON s.id = i.claimed_by
             WHERE l.environment = ?1 AND l.unlinked_at IS NULL AND i.state = 'In Progress' AND i.owner != 'human'
               AND COALESCE(s.last_seen_at, l.updated_at) <= ?2 AND COALESCE(l.observed_at, 0) <= ?2
             ORDER BY l.observed_at LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![looks.host.environment(), now - QUIET, LOOKS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (link, thread, key, holder, last_seen) in quiet {
        if db.issue_job_runs(&key)? {
            continue;
        }
        let Some(seen) = looks.at(db, &thread, now, &mut round.errors)? else { continue };
        let ended = seen.missing || (!seen.asking && (seen.archived && seen.state != RunState::Busy || matches!(seen.state, RunState::Failed | RunState::Interrupted | RunState::Cancelled)));
        let left = !seen.asking && seen.state == RunState::Completed && last_seen <= now - LEFT;
        if !ended && !left {
            continue;
        }
        db.conn.execute(
            "INSERT OR IGNORE INTO host_delivery (link_id, issue_key, kind, dedupe, state, created_at, updated_at) VALUES (?1, ?2, 'stopped', ?3, 'waiting', ?4, ?4)",
            params![link, key, format!("stopped:{link}:{}", seen.run.as_deref().unwrap_or("none")), now],
        )?;
        if ended {
            db.end_session(&holder, last_seen, "Ended: its T3 thread stopped")?;
        }
    }
    Ok(())
}

/// T3 Code on this machine, through its `t3` command, which talks to the running app on loopback.
pub struct T3 {
    cli: PathBuf,
    environment: String,
}

impl T3 {
    /// T3 Code as installed here, or None. Never under the test harness, which must not reach the
    /// person's threads.
    pub fn find() -> Option<T3> {
        if std::env::var_os("NITELY_HARNESS").is_some() {
            return None;
        }
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("T3CODE_HOME").unwrap_or_else(|| crate::connect::agent_home().join(".t3"));
        let cli = var("T3CODE_CLI_PATH").unwrap_or_else(|| home.join("bin").join(if cfg!(windows) { "t3.cmd" } else { "t3" }));
        T3::at(cli, &home)
    }

    fn at(cli: PathBuf, home: &Path) -> Option<T3> {
        let environment = std::fs::read_to_string(home.join("userdata").join("environment-id")).ok()?.trim().to_string();
        (cli.is_file() && check_id("environment", &environment).is_ok()).then_some(T3 { cli, environment })
    }

    fn run(&self, args: &[&str], input: &str) -> Result<Value> {
        let mut cmd = crate::playbook::shell_free_command(&self.cli.to_string_lossy());
        cmd.args(args);
        let out = crate::executor::process(cmd, input.as_bytes(), Duration::from_secs(60), 4 * 1024 * 1024).context("t3")?;
        serde_json::from_slice(&out).context("t3 did not answer in JSON")
    }
}

impl Host for T3 {
    fn environment(&self) -> &str {
        &self.environment
    }

    fn show(&self, thread: &str) -> Result<Seen> {
        check_id("thread", thread)?;
        match self.run(&["thread", "show", "--json", "--messages", "20", thread], "") {
            Ok(v) => read_t3(&v),
            Err(e) if format!("{e:#}").contains("is no longer available") => {
                Ok(Seen { missing: true, state: RunState::Busy, state_name: "missing".into(), run: None, archived: false, settled: false, snoozed: false, asking: false, url: None, messages: vec![] })
            }
            Err(e) => Err(e),
        }
    }

    fn send(&self, thread: &str, text: &str) -> Result<Option<String>> {
        check_id("thread", thread)?;
        let v = self.run(&["thread", "send", "--json", thread, "-"], text)?;
        Ok(v.get("runId").and_then(Value::as_str).map(str::to_string))
    }
}

/// `t3 thread show --json`. A field that is missing or unknown reads as busy: never written to.
fn read_t3(v: &Value) -> Result<Seen> {
    let t = v.get("thread").context("t3 named no thread")?;
    let name = t.get("status").and_then(Value::as_str).unwrap_or("unknown");
    let flag = |k: &str| t.get(k).and_then(Value::as_bool).unwrap_or(false);
    let text = |k: &str| t.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let pending = t.get("pendingRequestCount").and_then(Value::as_i64);
    let state = match name {
        "completed" => RunState::Completed,
        "failed" => RunState::Failed,
        "interrupted" => RunState::Interrupted,
        "cancelled" | "canceled" => RunState::Cancelled,
        _ => RunState::Busy,
    };
    let state = if text("activeRunId").is_some() || pending.is_none() { RunState::Busy } else { state };
    Ok(Seen {
        missing: false,
        state,
        state_name: name.to_string(),
        run: text("latestRunId"),
        archived: flag("archived"),
        settled: flag("settled"),
        snoozed: flag("snoozed"),
        asking: pending.unwrap_or(0) > 0 || flag("waitingForInput"),
        url: text("link"),
        messages: v.get("messages").and_then(Value::as_array).into_iter().flatten().filter_map(|m| m.get("text").and_then(Value::as_str)).map(str::to_string).collect(),
    })
}

/// The T3 thread this process runs in, from what T3 Code sets for its agents.
pub fn here() -> Option<Place> {
    let thread = std::env::var("T3CODE_THREAD_ID").ok().filter(|t| check_id("thread", t).is_ok())?;
    Some(Place { environment: T3::find()?.environment, thread })
}

/// `here`, for a call of `vendor`'s agent: a Claude Code started inside a thread's terminal (a
/// reviewer, a nested agent) inherits the thread's variables but is not its agent.
pub fn agent_here(vendor: &str) -> Option<Place> {
    if std::env::var_os("NITELY_CREW").is_some() || (vendor == "claude" && !std::env::var("CLAUDE_CODE_ENTRYPOINT").is_ok_and(|e| e.starts_with("t3"))) {
        return None;
    }
    here()
}

/// `Db::retry_delivery`, where the person allowed messages to threads; nothing else does.
pub fn retry(config: &crate::Config, db: &Db, id: i64) -> Result<()> {
    if config.thread_delivery != Some(Mode::Send) {
        bail!("Nitely may not message threads on this machine (\"thread_delivery\": \"send\" in config.json allows it, the person's choice). Open the thread instead: `nitely threads list` has its link");
    }
    db.retry_delivery(id)
}

/// The app's round, every minute: nothing unless the person turned `thread_delivery` on.
pub fn tick_app(config: &crate::Config) -> Result<Option<Round>> {
    let (Some(mode), Some(host)) = (config.thread_delivery, T3::find()) else { return Ok(None) };
    Ok(Some(tick(&Db::open_default()?, &host, mode == Mode::Send, crate::db::now())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::NewIssue;
    use std::cell::{Cell, RefCell};

    fn seen(state: RunState) -> Seen {
        Seen { missing: false, state, state_name: format!("{state:?}").to_lowercase(), run: Some("run:1".into()), archived: false, settled: false, snoozed: false, asking: false, url: None, messages: vec![] }
    }

    fn facts() -> Facts {
        Facts { issue_state: "In Progress".into(), own: true, may_send: true, ..Default::default() }
    }

    #[test]
    fn a_message_goes_only_to_a_thread_that_finished_its_turn() {
        let judge = |kind, f: &Facts, s: &Seen| judge(kind, f, s, "[m]");
        assert_eq!(judge(Kind::Answer, &facts(), &seen(RunState::Completed)), Step::Send);
        // A message to a thread that waits on a question would be taken as the answer to it.
        assert!(matches!(judge(Kind::Answer, &facts(), &Seen { asking: true, ..seen(RunState::Completed) }), Step::Wait(_)));
        assert!(matches!(judge(Kind::Answer, &facts(), &seen(RunState::Busy)), Step::Wait(_)));
        assert!(matches!(judge(Kind::Answer, &facts(), &Seen { snoozed: true, ..seen(RunState::Completed) }), Step::Wait(_)));
        let asked = Facts { requested: true, ..facts() };
        for stopped in [
            seen(RunState::Cancelled),
            Seen { archived: true, ..seen(RunState::Completed) },
            Seen { settled: true, ..seen(RunState::Completed) },
            Seen { missing: true, ..seen(RunState::Busy) },
        ] {
            for kind in [Kind::Answer, Kind::Stopped] {
                assert!(matches!(judge(kind, &asked, &stopped), Step::HandOff(_)), "not even when asked to: {stopped:?}");
            }
        }
        // A failed or interrupted run is retried only when someone asks.
        for state in [RunState::Failed, RunState::Interrupted] {
            assert!(matches!(judge(Kind::Stopped, &facts(), &seen(state)), Step::HandOff(_)));
            assert_eq!(judge(Kind::Stopped, &asked, &seen(state)), Step::Send);
        }
        assert!(matches!(judge(Kind::Answer, &Facts { may_send: false, ..facts() }, &seen(RunState::Completed)), Step::HandOff(_)));
        // After a send in doubt: there, it arrived; nothing ran since, it did not; else nobody knows.
        let tried = Facts { attempts: 1, run_before: Some("run:1".into()), ..facts() };
        assert_eq!(judge(Kind::Answer, &tried, &Seen { messages: vec!["x [m]".into()], ..seen(RunState::Busy) }), Step::Arrived);
        assert_eq!(judge(Kind::Answer, &tried, &seen(RunState::Completed)), Step::Send);
        assert!(matches!(judge(Kind::Answer, &tried, &Seen { run: Some("run:2".into()), ..seen(RunState::Completed) }), Step::HandOff(_)));
        assert!(matches!(judge(Kind::Answer, &Facts { attempts: MAX_ATTEMPTS, ..tried }, &seen(RunState::Completed)), Step::HandOff(_)));
    }

    #[test]
    fn the_board_holds_a_message_back_before_the_host_is_asked() {
        let b = |kind, f: Facts| before_look(kind, &f);
        assert_eq!(b(Kind::Answer, facts()), None);
        assert!(matches!(b(Kind::Answer, Facts { issue_closed: true, ..facts() }), Some(Step::Close(_))));
        assert!(matches!(b(Kind::Answer, Facts { held_by: Some("codex:other".into()), ..facts() }), Some(Step::Close(_))));
        assert!(matches!(b(Kind::Stopped, Facts { own: false, requested: true, ..facts() }), Some(Step::Close(_))), "only its owner's thread is retried");
        assert!(matches!(b(Kind::Answer, Facts { paused: Some("paused"), ..facts() }), Some(Step::Wait(_))));
        assert!(matches!(b(Kind::Stopped, Facts { job: true, ..facts() }), Some(Step::Wait(_))));
        assert!(matches!(b(Kind::Answer, Facts { issue_state: "Needs You".into(), ..facts() }), Some(Step::Wait(_))), "an approval still waits there");
    }

    #[test]
    fn reads_what_t3_prints_and_takes_the_unknown_for_busy() {
        let v = |status: &str, more: Value| {
            let mut t = serde_json::json!({ "status": status, "latestRunId": "run:9", "activeRunId": null, "pendingRequestCount": 0, "archived": false, "link": "https://app.t3.codes/threads/e/t" });
            t.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            read_t3(&serde_json::json!({ "thread": t, "messages": [{ "role": "user", "text": "hello" }] })).unwrap()
        };
        let done = v("completed", serde_json::json!({}));
        assert_eq!((done.state, done.run.as_deref(), done.messages.len()), (RunState::Completed, Some("run:9"), 1));
        assert_eq!(v("reticulating", serde_json::json!({})).state, RunState::Busy);
        assert_eq!(v("completed", serde_json::json!({ "activeRunId": "run:10" })).state, RunState::Busy);
        assert_eq!(v("completed", serde_json::json!({ "pendingRequestCount": null })).state, RunState::Busy, "cannot tell whether it asks something");
        assert!(v("completed", serde_json::json!({ "pendingRequestCount": 1 })).asking);
        assert!(read_t3(&serde_json::json!({ "error": "x" })).is_err());
    }

    struct Fake {
        thread: RefCell<Seen>,
        up: Cell<bool>,
        /// The send reaches the thread, but its process dies before it says so.
        dies: Cell<bool>,
        sent: RefCell<Vec<String>>,
    }

    impl Host for Fake {
        fn environment(&self) -> &str {
            "env-1"
        }
        fn show(&self, _: &str) -> Result<Seen> {
            if !self.up.get() {
                bail!("not running");
            }
            Ok(self.thread.borrow().clone())
        }
        fn send(&self, _: &str, text: &str) -> Result<Option<String>> {
            self.sent.borrow_mut().push(text.into());
            let mut t = self.thread.borrow_mut();
            t.messages.push(text.into());
            t.run = Some("run:2".into());
            if self.dies.get() {
                bail!("killed");
            }
            Ok(t.run.clone())
        }
    }

    struct Board {
        db: Db,
        dir: PathBuf,
        host: Fake,
        key: String,
        place: Place,
    }

    impl Drop for Board {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    /// An issue In Progress, held by session `codex:s1` and linked to its idle thread.
    fn board() -> Board {
        let dir = crate::paths::unique_temp("nitely-threads", "");
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Db::open(&dir.join("t.db")).unwrap();
        db.create_project("APP", "App").unwrap();
        let me = Actor::Agent("codex:s1".into());
        let key = db
            .create_issue(&NewIssue { project: "APP".into(), title: "Rows".into(), kind: "bug".into(), body: "b".into(), evidence: "e".into(), source: "codex".into(), ..Default::default() }, &me)
            .unwrap()
            .key;
        db.record(&crate::db::NewEvent { session_id: "codex:s1".into(), vendor: "codex".into(), cwd: "C:/code/app".into(), kind: "status".into(), summary: None, state: "idle".into() }).unwrap();
        db.claim_for_start(&key, "codex:s1", &[], false).unwrap();
        let place = Place { environment: "env-1".into(), thread: "thread:one%3A1".into() };
        db.link_thread(&key, &place, "codex:s1", None, false).unwrap();
        let host = Fake { thread: RefCell::new(seen(RunState::Completed)), up: Cell::new(true), dies: Cell::new(false), sent: RefCell::default() };
        Board { db, dir, host, key, place }
    }

    impl Board {
        fn answered(&mut self) -> i64 {
            let me = Actor::Agent("codex:s1".into());
            let ask = self.db.create_ask("Blue or red?", &[], Some(&self.key), None, &me).unwrap();
            self.db.wait_on_ask(&ask, &me).unwrap();
            self.db.answer_ask(ask.id, "blue, and a private detail", &Actor::Human).unwrap();
            ask.id
        }
        fn tick(&self, later: i64) -> Round {
            tick(&self.db, &self.host, true, crate::db::now() + later).unwrap()
        }
        fn only(&self, kind: &str) -> Delivery {
            let mut d: Vec<Delivery> = self.db.thread_deliveries(None, true).unwrap().into_iter().filter(|d| d.kind == kind).collect();
            assert_eq!(d.len(), 1, "{d:?}");
            d.pop().unwrap()
        }
    }

    #[test]
    fn an_answer_waits_out_a_closed_host_then_is_told_once_and_picked_up() {
        let mut b = board();
        let ask = b.answered();
        b.host.up.set(false);
        assert_eq!(b.tick(0).errors.len(), 1);
        assert_eq!(b.only("answer").state, "waiting");
        b.host.up.set(true);
        assert_eq!(b.tick(3600).sent.len(), 1, "caught up once the host answers");
        assert!(b.tick(3600).sent.is_empty() && b.tick(3700).sent.is_empty());
        let text = b.host.sent.borrow().join("");
        assert!(text.contains(&crate::links::ask_url(ask)) && !text.contains("private detail"), "a link, not the person's words: {text}");
        let told = b.only("answer");
        assert_eq!((told.state.as_str(), told.acknowledged_at, told.run_id.as_deref()), ("sent", None, Some("run:2")), "told is not picked up");
        b.db.mark_answers_delivered(&[ask], "codex:s1").unwrap();
        let read = b.only("answer");
        assert!(read.state == "done" && read.acknowledged_at.is_some());
        assert!(b.db.notices().unwrap().is_empty());
        assert!(b.db.retry_delivery(read.id).is_err());
    }

    #[test]
    fn a_send_whose_process_died_is_looked_for_and_never_repeated() {
        let mut b = board();
        b.answered();
        b.host.dies.set(true);
        assert_eq!(b.tick(0).errors.len(), 1);
        assert_eq!(b.only("answer").state, "sending");
        assert!(b.tick(60).sent.is_empty(), "its lease still runs");
        b.host.dies.set(false);
        b.tick(SEND_LEASE + 60);
        assert_eq!((b.only("answer").state.as_str(), b.host.sent.borrow().len()), ("sent", 1));
    }

    #[test]
    fn a_canceled_thread_is_handed_over_once_and_its_issue_is_free_to_take() {
        let b = board();
        *b.host.thread.borrow_mut() = seen(RunState::Cancelled);
        assert!(b.tick(0).handed_off.is_empty(), "its agent was seen just now");
        assert_eq!(b.tick(QUIET + 5).handed_off.len(), 1);
        b.tick(3 * QUIET);
        let notices = b.db.notices().unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].summary.contains("https://app.t3.codes/threads/env-1/thread%3Aone%253A1"), "{}", notices[0].summary);
        let stopped = b.only("stopped");
        b.db.retry_delivery(stopped.id).unwrap();
        b.tick(4 * QUIET);
        assert!(b.host.sent.borrow().is_empty() && b.only("stopped").state == "handed_off", "a retry does not wake a canceled run");
        assert!(b.db.claim_for_start(&b.key, "codex:next", &[], false).unwrap().unwrap().contains("its session ended"));
    }

    #[test]
    fn an_interrupted_owner_is_retried_once_when_asked_and_not_after_another_took_over() {
        let b = board();
        *b.host.thread.borrow_mut() = seen(RunState::Interrupted);
        b.tick(QUIET + 5);
        assert!(b.host.sent.borrow().is_empty(), "advice first");
        b.db.retry_delivery(b.only("stopped").id).unwrap();
        assert_eq!(b.tick(QUIET + 6).sent.len(), 1);
        assert!(b.host.sent.borrow()[0].contains("do not repeat"));
        assert!(b.db.retry_delivery(b.only("stopped").id).is_err());

        let b = board();
        *b.host.thread.borrow_mut() = seen(RunState::Interrupted);
        b.tick(QUIET + 5);
        b.db.claim_for_start(&b.key, "codex:next", &[], true).unwrap();
        b.db.retry_delivery(b.only("stopped").id).unwrap();
        b.tick(QUIET + 6);
        assert!(b.host.sent.borrow().is_empty() && b.only("stopped").state == "done");
    }

    #[test]
    fn a_reconnect_hears_its_open_decision_until_it_is_snoozed_or_dismissed() {
        let b = board();
        let ask = b.db.create_ask("Blue or red?", &[], Some(&b.key), None, &Actor::Agent("codex:s1".into())).unwrap();
        let catch_up = |s: &str| b.db.thread_catch_up(&b.place, s).unwrap();
        // The thread's next session, under another id, is still the asker.
        assert!(catch_up("codex:s2").unwrap().contains(&crate::links::ask_url(ask.id)));
        assert_eq!(b.db.thread_links(Some(&b.key), false).unwrap()[0].session_id, "codex:s2");
        let d = b.only("decision");
        b.db.snooze_delivery(d.id, 30).unwrap();
        assert_eq!(catch_up("codex:s2"), None);
        b.db.dismiss_delivery(d.id).unwrap();
        assert_eq!(catch_up("codex:s3"), None);
        assert!(b.db.ask(ask.id).unwrap().unwrap().answer.is_none(), "dismissing the telling decides nothing");
        // A link that was removed stays removed until someone links it by hand.
        assert!(b.db.unlink_thread(&b.key, &b.place).unwrap());
        assert!(b.db.link_thread(&b.key, &b.place, "codex:s3", None, false).is_err());
        b.db.link_thread(&b.key, &b.place, "codex:s3", None, true).unwrap();
    }
}
