//! Reconciling a question with a decision already given in chat (NIT-802). In a Tracking project an
//! agent records that the person decided it elsewhere, or withdraws it as obsolete, and the question
//! stops holding its issue. The record is the agent's claim, with where it comes from. It is never
//! the person's answer: `ask.answer` stays empty, nothing that reads answers sees it, and it
//! authorizes nothing. A question that asks for authority is refused, so only the person settles it.
//!
//! `needs_person` decides what is refused, over plain text; the `Db` methods read and write.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::Serialize;

use crate::db::{now, Db};
use crate::issues::{Actor, Ask};

/// What an agent submits about one question.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reconcile {
    pub ask: i64,
    /// The issue the question is about: a wrong id is refused, not recorded on another question.
    pub key: String,
    /// `decision` or `withdrawn`.
    pub outcome: String,
    pub decision: String,
    pub scope: String,
    pub source_thread: String,
    pub said_at: Option<i64>,
    pub original_wording: Option<String>,
    pub evidence: String,
    /// The latest record on this question, named to change it or to record again after a reopen.
    pub replaces: Option<i64>,
}

/// One record, as kept.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reconciliation {
    pub id: i64,
    pub ask: i64,
    pub outcome: String,
    pub decision: String,
    pub scope: String,
    pub source_thread: String,
    pub said_at: Option<i64>,
    pub original_wording: Option<String>,
    pub evidence: String,
    pub recorded_by: String,
    pub recorded_at: i64,
    pub replaces: Option<i64>,
    /// `active`, `replaced` (a later record), `reopened`, or `answered` (by the person).
    pub state: String,
    pub ended_by: Option<String>,
    pub ended_at: Option<i64>,
    pub ended_reason: Option<String>,
}

/// A question that still blocks Done on the issue.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenQuestion {
    pub ask: i64,
    pub url: String,
    pub question: String,
    /// Why only the person can settle it, when that is so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_person: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Reconciled {
    pub record: Reconciliation,
    /// The same call had already been recorded: nothing was written.
    pub duplicate: bool,
    pub issue: String,
    pub issue_state: String,
    /// The questions still blocking Done, this one among them after a reopen.
    pub still_open: Vec<OpenQuestion>,
}

/// Words that make a question one of authority, by what they ask for. `x*` matches the words that
/// start with x. Wide on purpose: a harmless question refused costs the person one answer in the
/// Inbox, and one let through would let a quoted chat line stand in for them.
const AUTHORITY: &[(&str, &[&str])] = &[
    ("spending", &["pay", "pays", "paid", "paying", "payment*", "purchase*", "buy", "buys", "buying", "spend*", "spent", "cost*", "budget*", "price*", "pricing", "charge*", "refund*", "invoice*", "billing", "bill", "bills", "subscri*", "money", "fund", "funds", "funding", "usd", "eur", "gbp"]),
    ("publishing or sending", &["publis*", "republish*", "unpublish*", "release*", "deploy*", "launch*", "ship", "ships", "shipping", "shipped", "announce*", "post", "posts", "posting", "tweet*", "send", "sends", "sending", "email*", "upload*", "production", "prod", "go live", "goes live", "going live"]),
    ("access", &["access", "permission*", "permit*", "credential*", "password*", "passphrase*", "secret*", "token*", "api key*", "private key*", "ssh key*", "account*", "login*", "log in", "sign in", "oauth", "auth", "authoriz*", "authoris*", "authenticat*", "admin*", "grant*", "revoke*", "invite*", "role", "roles", "public", "private", "visibility", "share", "sharing"]),
    ("approval or protected review", &["approv*", "go ahead", "green light", "ok to", "okay to", "proceed*", "sign off", "signoff", "review*", "merge*", "land", "lands", "accept*", "waive*", "override*", "bypass*", "protected", "gate", "gates"]),
    ("signing or legal terms", &["sign", "signs", "signed", "signing", "signature*", "certif*", "notari*", "contract*", "agreement*", "licen*", "legal*", "terms", "trademark*"]),
    ("something irreversible", &["delete*", "deleting", "deletion", "erase*", "wipe*", "purge*", "destroy*", "irreversibl*", "force push*"]),
];

/// The kind of authority `texts` ask for or claim, if any: such a question is the person's to answer.
pub fn needs_person(texts: &[&str]) -> Option<&'static str> {
    texts.iter().find_map(|text| {
        if text.contains(['$', '€', '£', '¥']) {
            return Some("spending");
        }
        let lower = text.to_lowercase();
        let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let padded = format!(" {} ", words.join(" "));
        let has = |p: &&str| match p.strip_suffix('*') {
            Some(stem) => padded.contains(&format!(" {stem}")),
            None => padded.contains(&format!(" {p} ")),
        };
        AUTHORITY.iter().find(|(_, patterns)| patterns.iter().any(&has)).map(|(area, _)| *area)
    })
}

/// Why an open question is the person's alone, or None when an agent may reconcile it.
fn persons_alone(ask: &Ask, titles: &[String]) -> Option<String> {
    if ask.finding.is_some() {
        return Some("it asks to accept a review finding, which only the person's signed Accept does".into());
    }
    if ask.asked_by.starts_with("crew:") {
        return Some("the crew asked it and goes on only with the person's own answer".into());
    }
    let mut texts: Vec<&str> = std::iter::once(&ask.question).chain(&ask.options).chain(titles).map(String::as_str).collect();
    if let Some(brief) = &ask.brief {
        use crate::ask_brief::AskKind;
        if matches!(brief.kind, Some(AskKind::Permission | AskKind::Task)) {
            return Some("this request explicitly requires the person's permission or action".into());
        }
        // The consequence can be in an option's effect instead of its short label.
        texts.extend(brief.stake.iter().chain(&brief.effects).map(String::as_str));
    }
    needs_person(&texts).map(|area| format!("it reads as a question of {area}"))
}

const COLUMNS: &str = "id, ask_id, outcome, decision, scope, source_thread, said_at, original_wording, evidence, recorded_by, recorded_at, replaces, state, ended_by, ended_at, ended_reason";

fn from_row(r: &Row) -> rusqlite::Result<Reconciliation> {
    Ok(Reconciliation {
        id: r.get(0)?,
        ask: r.get(1)?,
        outcome: r.get(2)?,
        decision: r.get(3)?,
        scope: r.get(4)?,
        source_thread: r.get(5)?,
        said_at: r.get(6)?,
        original_wording: r.get(7)?,
        evidence: r.get(8)?,
        recorded_by: r.get(9)?,
        recorded_at: r.get(10)?,
        replaces: r.get(11)?,
        state: r.get(12)?,
        ended_by: r.get(13)?,
        ended_at: r.get(14)?,
        ended_reason: r.get(15)?,
    })
}

/// The record that closes ask `id` now, if one does.
pub(crate) fn active(conn: &Connection, id: i64) -> Result<Option<Reconciliation>> {
    Ok(conn.query_row(&format!("SELECT {COLUMNS} FROM ask_reconciliation WHERE ask_id = ?1 AND state = 'active'"), [id], from_row).optional()?)
}

fn end(tx: &Transaction, record: i64, state: &str, by: &str, why: &str, ts: i64) -> Result<()> {
    tx.execute(
        "UPDATE ask_reconciliation SET state = ?2, ended_by = ?3, ended_at = ?4, ended_reason = ?5 WHERE id = ?1 AND state = 'active'",
        params![record, state, by, ts, why],
    )?;
    Ok(())
}

fn event(tx: &Transaction, ts: i64, actor: &str, key: &str, kind: &str, summary: &str, record: &Reconciliation) -> Result<()> {
    tx.execute(
        "INSERT INTO event (ts, actor, issue_key, type, summary, payload) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![ts, actor, key, kind, summary, serde_json::json!({ "ask": record.ask, "reconciliation": record }).to_string()],
    )?;
    Ok(())
}

/// The person answers a question an agent had reconciled: their answer stands, and the record ends.
/// Called inside `answer_ask`'s transaction. False when no record closed it.
pub(crate) fn yield_to_answer(tx: &Transaction, ask: &Ask, ts: i64) -> Result<bool> {
    let Some(record) = active(tx, ask.id)? else { return Ok(false) };
    end(tx, record.id, "answered", Actor::Human.id(), "the person answered it", ts)?;
    tx.execute("UPDATE ask SET closed = NULL WHERE id = ?1", [ask.id])?;
    if let Some(key) = &ask.issue_key {
        // Open again for the moment before the answer, so the timeline counts one of each.
        event(tx, ts, Actor::Human.id(), key, REOPENED, &format!("Ask {} answered by the person: record {} no longer stands", ask.id, record.id), &record)?;
    }
    Ok(true)
}

pub const RECONCILED: &str = "ask_reconciled";
pub const REPLACED: &str = "ask_reconciliation_replaced";
pub const REOPENED: &str = "ask_reopened";

fn said(r: &Reconcile, ts: i64) -> Result<Reconcile> {
    let need = |name: &str, v: &str| {
        let v = v.trim();
        if v.is_empty() {
            bail!("reconciling an ask needs {name}");
        }
        Ok(v.to_string())
    };
    let r = Reconcile {
        ask: r.ask,
        key: r.key.trim().to_string(),
        outcome: r.outcome.trim().to_lowercase(),
        decision: need("decision: what was decided, or why the question is obsolete", &r.decision)?,
        scope: need("scope: what it covers and what it does not", &r.scope)?,
        source_thread: need("source_thread: the chat it comes from", &r.source_thread)?,
        said_at: r.said_at,
        original_wording: r.original_wording.as_deref().map(str::trim).filter(|w| !w.is_empty()).map(str::to_string),
        evidence: need("evidence", &r.evidence)?,
        replaces: r.replaces,
    };
    match r.outcome.as_str() {
        "decision" if r.original_wording.is_none() || r.said_at.is_none() => {
            bail!("a decision needs original_wording (the person's own words) and said_at (when they said it)")
        }
        "decision" | "withdrawn" => {}
        other => bail!("outcome is decision or withdrawn, not {other:?}"),
    }
    if r.said_at.is_some_and(|t| t > ts + 300) {
        bail!("said_at is in the future");
    }
    Ok(r)
}

/// Whether `r` submits again what `kept` records.
fn same(r: &Reconcile, kept: &Reconciliation) -> bool {
    (&r.outcome, &r.decision, &r.scope, &r.source_thread, r.said_at, &r.original_wording, &r.evidence)
        == (&kept.outcome, &kept.decision, &kept.scope, &kept.source_thread, kept.said_at, &kept.original_wording, &kept.evidence)
}

impl Db {
    /// Every record on ask `id`, oldest first, with those that no longer stand.
    pub fn reconciliations(&self, id: i64) -> Result<Vec<Reconciliation>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {COLUMNS} FROM ask_reconciliation WHERE ask_id = ?1 ORDER BY id"))?;
        let rows = stmt.query_map([id], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The questions that block Done on `key`.
    pub fn open_questions(&self, key: &str) -> Result<Vec<OpenQuestion>> {
        let titles = self.titles(key)?;
        Ok(self
            .asks_about(key)?
            .into_iter()
            .filter(|a| a.answer.is_none() && a.closed.is_none())
            .map(|a| OpenQuestion { ask: a.id, url: crate::links::ask_url(a.id), needs_person: persons_alone(&a, &titles), question: a.question })
            .collect())
    }

    /// The issue's title and those it had: a short question ("Go?") takes its meaning from the title,
    /// and rewording the title must not change what an agent may settle.
    fn titles(&self, key: &str) -> Result<Vec<String>> {
        let mut titles: Vec<String> = self.issue(key)?.map(|i| i.title).into_iter().collect();
        let mut stmt = self.conn.prepare("SELECT summary FROM event WHERE issue_key = ?1 COLLATE NOCASE AND type = 'issue_edited' AND summary LIKE 'Title was: %'")?;
        for was in stmt.query_map([key], |r| r.get::<_, String>(0))? {
            titles.extend(was?.lines().next().and_then(|l| l.strip_prefix("Title was: ")).map(str::to_string));
        }
        Ok(titles)
    }

    /// The question and its Tracking issue, or why an agent may not touch it here.
    fn reconcilable(&self, id: i64, key: &str, actor: &Actor) -> Result<(Ask, crate::IssueRecord)> {
        if *actor == Actor::Human {
            bail!("the person answers ask {id} itself; reconciling is an agent's record");
        }
        let ask = self.ask(id)?.with_context(|| format!("no ask {id}"))?;
        let Some(about) = ask.issue_key.clone() else { bail!("ask {id} is about no issue, so no project says how it may be settled: the person answers it") };
        let issue = self.issue(&about)?.with_context(|| format!("no issue {about}"))?;
        // A renamed project's old key still names its issue.
        if self.issue(key)?.is_none_or(|i| i.key != issue.key) {
            bail!("ask {id} is about {}, not {key}: \"{}\"", issue.key, ask.question);
        }
        if !crate::project_modes::tracking_issue(self, &issue.key)? {
            bail!("{} is not in a Tracking project: the person answers ask {id} in their Inbox", issue.key);
        }
        if ask.answer.is_some() {
            bail!("ask {id} has the person's own answer, which no record changes: read it with get_answer");
        }
        Ok((ask, issue))
    }

    fn reconciled(&self, record: i64, duplicate: bool, key: &str) -> Result<Reconciled> {
        let record = self.conn.query_row(&format!("SELECT {COLUMNS} FROM ask_reconciliation WHERE id = ?1"), [record], from_row)?;
        let issue = self.issue(key)?.context("issue vanished")?;
        Ok(Reconciled { record, duplicate, still_open: self.open_questions(key)?, issue: issue.key, issue_state: issue.state })
    }

    /// An agent records that ask `r.ask` was decided in chat, or withdraws it. Only that question
    /// closes, and its issue leaves the wait it began once no other holds it. The same call again
    /// writes nothing; a different one is refused until it names the record it replaces, so a retry
    /// undoes neither a later decision nor a reopen.
    pub fn reconcile_ask(&self, r: &Reconcile, actor: &Actor) -> Result<Reconciled> {
        let ts = now();
        let r = said(r, ts)?;
        // Read and written under one write lock: an answer the person gives meanwhile wins.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let (ask, issue) = self.reconcilable(r.ask, &r.key, actor)?;
        let last = self.reconciliations(ask.id)?.pop();
        let standing = last.as_ref().filter(|l| l.state == "active");
        if let Some(kept) = standing.filter(|l| same(&r, l)) {
            let id = kept.id;
            drop(tx);
            return self.reconciled(id, true, &issue.key);
        }
        if standing.is_none() {
            if let Some(why) = &ask.closed {
                bail!("ask {} needs no reconciling: it {why}", ask.id);
            }
        }
        if let Some(why) = persons_alone(&ask, &self.titles(&issue.key)?) {
            bail!("ask {} is the person's to answer directly: {why}. A chat reply reported by an agent never gives that authority", ask.id);
        }
        // What is recorded must not claim more than the question asked.
        if let Some(area) = needs_person(&[&r.decision, &r.scope, r.original_wording.as_deref().unwrap_or("")]) {
            bail!("the decision, scope or wording speaks of {area}, which only the person settles, in their Inbox (ask {}). Nothing was recorded", ask.id);
        }
        match &last {
            Some(l) if r.replaces != Some(l.id) => bail!(
                "ask {} already has record {} ({}): \"{}\". If the person changed the decision since, or it must be recorded again, pass replaces: {}. Nothing was recorded",
                ask.id, l.id, l.state, l.decision, l.id
            ),
            None if r.replaces.is_some() => bail!("ask {} has no record to replace", ask.id),
            _ => {}
        }
        if let Some(old) = standing {
            end(&tx, old.id, "replaced", actor.id(), "a later decision replaced it", ts)?;
        }
        tx.execute(
            "INSERT INTO ask_reconciliation (ask_id, outcome, decision, scope, source_thread, said_at, original_wording, evidence, recorded_by, recorded_at, replaces)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![ask.id, r.outcome, r.decision, r.scope, r.source_thread, r.said_at, r.original_wording, r.evidence, actor.id(), ts, r.replaces],
        )?;
        let record = active(&tx, ask.id)?.context("the record vanished")?;
        tx.execute("UPDATE ask SET closed = ?2 WHERE id = ?1", params![ask.id, format!("was reconciled by {}, record {}; the person did not answer it here", actor.id(), record.id)])?;
        let what = if r.outcome == "decision" { "reported as decided in chat" } else { "withdrawn as obsolete" };
        let quote = r.original_wording.as_deref().map(|w| format!(" Quoted: \"{w}\"")).unwrap_or_default();
        let when = r.said_at.map(|t| format!(", said {}", crate::issues::iso(t))).unwrap_or_default();
        let summary = format!(
            "Ask {} {what} by the agent, not answered by the person (record {}): {}.{quote} Scope: {}. Source: {}{when}. Evidence: {}",
            ask.id, record.id, r.decision, r.scope, r.source_thread, r.evidence
        );
        event(&tx, ts, actor.id(), &issue.key, if standing.is_some() { REPLACED } else { RECONCILED }, &summary, &record)?;
        if standing.is_none() {
            crate::issues::end_ask_wait(&tx, &issue.key, ts, actor.id(), "reconciled")?;
        }
        tx.commit()?;
        self.reconciled(record.id, false, &issue.key)
    }

    /// Undoes record `record`: the question waits for the person again and blocks Done. The record
    /// stays, marked reopened. Reopening it twice writes nothing.
    pub fn reopen_ask(&mut self, record: i64, key: &str, reason: &str, actor: &Actor) -> Result<Reconciled> {
        let reason = reason.trim();
        if reason.is_empty() {
            bail!("reopening an ask needs a reason");
        }
        let ts = now();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let old = self
            .conn
            .query_row(&format!("SELECT {COLUMNS} FROM ask_reconciliation WHERE id = ?1"), [record], from_row)
            .optional()?
            .with_context(|| format!("no reconciliation record {record}"))?;
        let (ask, issue) = self.reconcilable(old.ask, key, actor)?;
        match old.state.as_str() {
            "active" => {}
            "reopened" => {
                drop(tx);
                return self.reconciled(record, true, &issue.key);
            }
            other => bail!("record {record} no longer stands ({other}); get_answer {} shows the one that does", ask.id),
        }
        if !issue.is_open() {
            bail!("{} is closed ({}): move it back to Todo first, then reopen the question", issue.key, issue.state);
        }
        end(&tx, record, "reopened", actor.id(), reason, ts)?;
        tx.execute("UPDATE ask SET closed = NULL WHERE id = ?1", [ask.id])?;
        event(&tx, ts, actor.id(), &issue.key, REOPENED, &format!("Ask {} waits for the person again (record {record} undone): {reason}", ask.id), &old)?;
        tx.commit()?;
        // As `ask` does: an issue In Progress waits in Needs You for it.
        let ask = self.ask(ask.id)?.context("ask vanished")?;
        self.wait_on_ask(&ask, actor)?;
        self.reconciled(record, false, &issue.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::NewIssue;
    use crate::project_modes::{Mode, Options};

    fn agent() -> Actor {
        Actor::Agent("codex:b".into())
    }

    /// A Tracking project with one issue In Progress, held by an agent whose session is live.
    fn board(name: &str, title: &str) -> (Db, std::path::PathBuf, String) {
        let dir = crate::paths::unique_temp(name, "");
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Db::open(&dir.join("t.db")).unwrap();
        db.create_project("APP", "App").unwrap();
        db.set_project_review_mode("APP", Mode::Tracking, Options::default(), 0, &Actor::Human).unwrap();
        db.conn.execute("INSERT INTO session (id, vendor, cwd, started_at, last_seen_at, state) VALUES ('claude:a', 'claude', 'C:/code/app', ?1, ?1, 'working')", [now()]).unwrap();
        let new = NewIssue { project: "APP".into(), title: title.into(), body: "b".into(), evidence: "e".into(), source: "claude".into(), kind: "feature".into(), allow_similar: true, ..Default::default() };
        let key = db.create_issue(&new, &Actor::Human).unwrap().key;
        db.move_issue(&key, "In Progress", None, None, &Actor::Agent("claude:a".into())).unwrap();
        (db, dir, key)
    }

    fn asked(db: &mut Db, key: &str, question: &str) -> i64 {
        let asker = Actor::Agent("claude:a".into());
        let ask = db.create_ask(question, &[], Some(key), Some("C:/code/app"), &asker).unwrap();
        db.wait_on_ask(&ask, &asker).unwrap();
        ask.id
    }

    fn decided(ask: i64, key: &str, decision: &str) -> Reconcile {
        Reconcile {
            ask,
            key: key.into(),
            outcome: "decision".into(),
            decision: decision.into(),
            scope: "The chart only".into(),
            source_thread: "thread-7".into(),
            said_at: Some(1_700_000_000),
            original_wording: Some("Blue, please".into()),
            evidence: "Message 12 of the thread".into(),
            replaces: None,
        }
    }

    fn refused<T: std::fmt::Debug>(r: Result<T>, says: &str) {
        let e = r.unwrap_err().to_string();
        assert!(e.contains(says), "{e}");
    }

    #[test]
    fn questions_of_authority_are_the_persons() {
        for text in [
            "May I spend 20 on ads?", "Is $5 fine?", "Publish the notes?", "Send it to the list?", "Give the bot access?", "Rotate the API key?", "Go ahead?",
            "Merge without review?", "Sign the installer?", "Accept the new terms?", "Delete the old branch?", "Shall we go-live today?", "APPROVED?",
        ] {
            assert!(needs_person(&[text]).is_some(), "{text}");
        }
        for text in ["Which color for the chart?", "A designer or an author page first?", "Is the payload column a landing spot?", "How significant is accessibility here?"] {
            assert_eq!(needs_person(&[text]), None, "{text}");
        }
    }

    #[test]
    fn the_brief_can_reserve_an_ordinary_sounding_question_for_the_person() {
        use crate::ask_brief::{AskBrief, AskKind};
        let (mut db, dir, key) = board("brief-authority", "Chart for the report");
        let asker = Actor::Agent("claude:a".into());
        for kind in [AskKind::Permission, AskKind::Task, AskKind::Choice] {
            let mut brief = AskBrief { kind: Some(kind), why_you: Some("Your call".into()), stake: Some("The chart".into()), ..Default::default() };
            if kind == AskKind::Choice {
                brief.effects = vec!["Publish the chart".into(), "Keep it here".into()];
            }
            let ask = db.create_ask_with("Which version?", &["Blue".into(), "Green".into()], Some(&brief), Some(&key), None, &asker).unwrap();
            db.wait_on_ask(&ask, &asker).unwrap();
            refused(db.reconcile_ask(&decided(ask.id, &key, "Blue"), &agent()), "person's to answer");
            assert!(db.ask(ask.id).unwrap().unwrap().closed.is_none());
            db.answer_ask(ask.id, "Green", &Actor::Human).unwrap();
        }
        drop(db);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_decision_from_chat_settles_one_question_and_done_follows_the_last() {
        let (mut db, dir, key) = board("reconcile-one", "Chart for the report");
        let (color, size) = (asked(&mut db, &key, "Which color?"), asked(&mut db, &key, "Which size?"));
        let first = db.reconcile_ask(&decided(color, &key, "Blue"), &agent()).unwrap();
        assert_eq!((first.duplicate, first.issue_state.as_str()), (false, "Needs You"), "the other question still waits");
        assert_eq!(first.still_open.iter().map(|q| q.ask).collect::<Vec<_>>(), [size]);
        refused(db.check_open_asks(&key, "Done"), &format!("ask {size}"));

        // It is the agent's record, never the person's answer.
        let ask = db.ask(color).unwrap().unwrap();
        assert_eq!((ask.answer, ask.answered_at), (None, None));
        assert_eq!(ask.reconciliation.as_ref().unwrap(), &first.record);
        assert_eq!((first.record.recorded_by.as_str(), first.record.original_wording.as_deref()), ("codex:b", Some("Blue, please")));
        let logged = db.timeline(&key).unwrap().into_iter().find(|t| t.kind == RECONCILED).unwrap();
        assert_eq!(logged.actor, "codex:b");
        assert!(!db.timeline(&key).unwrap().iter().any(|t| t.kind == "answer"));

        // The same call again writes nothing.
        let events = db.timeline(&key).unwrap().len();
        let again = db.reconcile_ask(&decided(color, &key, "Blue"), &agent()).unwrap();
        assert!(again.duplicate && again.record == first.record);
        assert_eq!(db.timeline(&key).unwrap().len(), events);

        // An obsolete question needs no quote; the last one gives the issue back to its asker.
        let gone = Reconcile { outcome: "withdrawn".into(), said_at: None, original_wording: None, ..decided(size, &key, "The chart was dropped") };
        let last = db.reconcile_ask(&gone, &agent()).unwrap();
        assert!(last.still_open.is_empty());
        let issue = db.issue(&key).unwrap().unwrap();
        assert_eq!((issue.state.as_str(), issue.claimed_by.as_deref(), issue.track.asking), ("In Progress", Some("claude:a"), false));
        db.check_open_asks(&key, "Done").unwrap();
        db.move_issue(&key, "Done", Some("drawn"), None, &agent()).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_changed_decision_a_reopen_and_the_persons_answer_are_explicit() {
        let (mut db, dir, key) = board("reconcile-changed", "Chart for the report");
        let ask = asked(&mut db, &key, "Which color?");
        let blue = db.reconcile_ask(&decided(ask, &key, "Blue"), &agent()).unwrap().record.id;
        refused(db.reconcile_ask(&decided(ask, &key, "Green"), &agent()), &format!("replaces: {blue}"));
        let green = db.reconcile_ask(&Reconcile { replaces: Some(blue), ..decided(ask, &key, "Green") }, &agent()).unwrap().record.id;
        refused(db.reconcile_ask(&decided(ask, &key, "Blue"), &agent()), "already has record");
        refused(db.reopen_ask(blue, &key, "wrong", &agent()), "no longer stands");

        // Reopened, it waits as before, and a late retry does not close it again.
        let back = db.reopen_ask(green, &key, "The quote was about another chart", &agent()).unwrap();
        assert_eq!((back.still_open.len(), back.issue_state.as_str()), (1, "Needs You"));
        assert!(db.reopen_ask(green, &key, "again", &agent()).unwrap().duplicate);
        assert_eq!(db.open_asks().unwrap().len(), 1);
        assert!(db.issue(&key).unwrap().unwrap().track.asking);
        refused(db.reconcile_ask(&Reconcile { replaces: Some(blue), ..decided(ask, &key, "Green") }, &agent()), "reopened");

        // The person's answer ends a standing record, and nothing changes it afterwards.
        let red = db.reconcile_ask(&Reconcile { replaces: Some(green), ..decided(ask, &key, "Red") }, &agent()).unwrap().record.id;
        let answered = db.answer_ask(ask, "Yellow", &Actor::Human).unwrap();
        assert_eq!((answered.answer.as_deref(), answered.closed, answered.reconciliation), (Some("Yellow"), None, None));
        refused(db.reconcile_ask(&Reconcile { replaces: Some(red), ..decided(ask, &key, "Red") }, &agent()), "own answer");
        refused(db.reopen_ask(red, &key, "wrong", &agent()), "own answer");
        let states: Vec<String> = db.reconciliations(ask).unwrap().into_iter().map(|r| r.state).collect();
        assert_eq!(states, ["replaced", "reopened", "answered"]);
        assert!(!db.issue(&key).unwrap().unwrap().track.asking);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn what_only_the_person_settles_is_refused_and_writes_nothing() {
        let (mut db, dir, key) = board("reconcile-refused", "Chart for the report");
        let (plain, money, finding) = (asked(&mut db, &key, "Which color?"), asked(&mut db, &key, "Buy the font?"), asked(&mut db, &key, "It is on purpose."));
        db.conn.execute("UPDATE ask SET finding = ?2 WHERE id = ?1", params![finding, r#"{"priority":1,"text":"No test"}"#]).unwrap();
        let crew = db.create_ask("The worker stopped. What now?", &[], Some(&key), None, &Actor::Agent("crew:APP".into())).unwrap().id;
        let loose = db.create_ask("Which color?", &[], None, None, &agent()).unwrap().id;
        refused(db.reconcile_ask(&decided(money, &key, "Yes"), &agent()), "spending");
        refused(db.reconcile_ask(&Reconcile { outcome: "withdrawn".into(), ..decided(money, &key, "Obsolete") }, &agent()), "spending");
        refused(db.reconcile_ask(&decided(finding, &key, "Fine"), &agent()), "signed Accept");
        refused(db.reconcile_ask(&decided(crew, &key, "Try again"), &agent()), "crew");
        refused(db.reconcile_ask(&decided(loose, &key, "Blue"), &agent()), "no issue");
        refused(db.reconcile_ask(&decided(plain, &key, "Blue, and publish it"), &agent()), "publishing");
        refused(db.reconcile_ask(&decided(plain, &key, "Blue"), &Actor::Human), "agent's record");
        refused(db.reconcile_ask(&decided(plain, "APP-9", "Blue"), &agent()), "not APP-9");
        refused(db.reconcile_ask(&Reconcile { original_wording: None, ..decided(plain, &key, "Blue") }, &agent()), "original_wording");
        assert_eq!(db.open_questions(&key).unwrap().iter().map(|q| q.needs_person.is_some()).collect::<Vec<_>>(), [false, true, true, true]);

        // Rewording the title does not free a question that took its meaning from it.
        db.edit_issue(&key, Some("Publish the report"), None, &agent()).unwrap();
        db.edit_issue(&key, Some("The report"), None, &agent()).unwrap();
        refused(db.reconcile_ask(&decided(plain, &key, "Blue"), &agent()), "publishing");
        assert!([plain, money, finding, crew, loose].iter().all(|a| db.reconciliations(*a).unwrap().is_empty()));

        // Outside Tracking the person answers.
        let (mut db2, dir2, key2) = board("reconcile-mode", "Chart for the report");
        let ask = asked(&mut db2, &key2, "Which color?");
        crate::project_modes::set_for_test(&mut db2, "APP", Mode::Fast, Options::default());
        refused(db2.reconcile_ask(&decided(ask, &key2, "Blue"), &agent()), "not in a Tracking project");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(dir2).ok();
    }

    /// A change waiting for the person's approval keeps waiting when a question beside it closes.
    #[test]
    fn a_reconciled_question_leaves_an_approval_waiting() {
        let (mut db, dir, key) = board("reconcile-approval", "Chart for the report");
        let ask = asked(&mut db, &key, "Which color?");
        db.conn.execute("INSERT INTO review (issue_key, patch_id, commit_sha, reviewer, verdict, approver, ts) VALUES (?1, 'p', 'c', 'codex', 'pass', 'human', ?2)", params![key, now()]).unwrap();
        assert_eq!(db.reconcile_ask(&decided(ask, &key, "Blue"), &agent()).unwrap().issue_state, "Needs You");
        std::fs::remove_dir_all(dir).ok();
    }
}
