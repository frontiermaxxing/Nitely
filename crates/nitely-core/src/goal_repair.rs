//! The life of the repair cards Nitely files when a goal branch cannot take main (NIT-810).
//!
//! `goal_branch::merge_main` files a card when main conflicts with a goal branch or its checks fail
//! after the merge. Main often moves on and merges cleanly later, so the branch turns green with the
//! card still open. Each card is linked to the failures it stands for (`goal_repair`: the goal
//! branch's head, the main commit, what failed). When the branch recovers, a card is closed as Done
//! only when the recovered head holds, by ancestry, both heads of every one of them, and nobody has
//! touched the card or started on it. Any other card stays open with why on its timeline, and takes
//! the same failure if it comes back rather than a second card being filed.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::path::Path;

use crate::db::{now, Db};
use crate::goal_branch::{is_ancestor, short, GoalBranch};
use crate::issues::{Actor, IssueRecord, NewIssue};
use crate::playbook::{self, git, GateResult};

/// A merge of main into a goal branch that failed.
pub(crate) struct Failure<'a> {
    pub goal_head: &'a str,
    pub main: &'a str,
    pub why: &'a str,
    /// `conflict_signature` or `checks_signature`.
    pub signature: Option<String>,
}

/// The same conflict again: the same files.
pub(crate) fn conflict_signature(files: &[String]) -> Option<String> {
    let mut files = files.to_vec();
    files.sort();
    files.dedup();
    (!files.is_empty()).then(|| format!("conflict: {}", files.join(", ")))
}

/// The same failed checks again: the same steps with the same tests. None when a failed step names
/// no test, since the same command can fail for another reason.
pub(crate) fn checks_signature(gate: &GateResult) -> Option<String> {
    let mut failed = Vec::new();
    for r in gate.results.iter().filter(|r| !r.ok && !r.skipped) {
        let mut tests = playbook::failed_tests(&r.output);
        if r.timed_out || tests.is_empty() {
            return None;
        }
        tests.sort();
        failed.push(format!("{} [{}]", r.step.as_deref().unwrap_or(&r.command), tests.join(", ")));
    }
    (!failed.is_empty()).then(|| format!("checks: {}", failed.join("; ")))
}

/// Turns the goal branch red over `failure` and links it to its card, in one transaction: the card
/// the branch is already red on, an open one kept from the same failure before, or a new one
/// (`filed`). Returns the card.
pub(crate) fn turn_red(db: &mut Db, gb: &GoalBranch, failure: &Failure, filed: &NewIssue, actor: &Actor) -> Result<String> {
    let current = gb.red_issue.as_deref().map(|k| db.issue(k)).transpose()?.flatten().filter(|i| i.is_open()).map(|i| i.key);
    let card = match current {
        Some(key) => Some(key),
        None => kept_for(db, gb, failure)?,
    };
    let Some(key) = card else {
        return Ok(db.create_issue_with(filed, actor, |tx, key| link(tx, gb, failure, key, true))?.key);
    };
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    link(&tx, gb, failure, &key, false)?;
    tx.commit()?;
    Ok(key)
}

/// The open card of this goal branch that was kept when an earlier failure like this one recovered.
fn kept_for(db: &Db, gb: &GoalBranch, failure: &Failure) -> Result<Option<String>> {
    let Some(signature) = &failure.signature else { return Ok(None) };
    Ok(db
        .conn
        .query_row(
            "SELECT r.issue_key FROM goal_repair r JOIN issue i ON i.key = r.issue_key
              WHERE r.goal_id = ?1 AND r.branch = ?2 AND r.signature = ?3 AND r.state = 'kept'
                AND i.goal = ?1 AND i.state_type NOT IN ('completed', 'canceled')
              ORDER BY r.id DESC LIMIT 1",
            params![gb.goal, gb.branch, signature],
            |r| r.get(0),
        )
        .optional()?)
}

fn link(conn: &Connection, gb: &GoalBranch, failure: &Failure, key: &str, new: bool) -> Result<()> {
    // A card's own baseline stands for every failure after its first. One filed before this table
    // has none, so it is never taken for untouched.
    let filed: i64 = if new {
        conn.query_row("SELECT COALESCE(MAX(id), 0) FROM event WHERE issue_key = ?1", [key], |r| r.get(0))?
    } else {
        conn.query_row("SELECT COALESCE(MIN(filed_event), 0) FROM goal_repair WHERE issue_key = ?1", [key], |r| r.get(0))?
    };
    conn.execute(
        "INSERT INTO goal_repair (goal_id, branch, issue_key, goal_head, main_head, reason, signature, filed_event, failed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (issue_key, goal_head, main_head) DO UPDATE SET reason = excluded.reason, signature = excluded.signature,
           failed_at = excluded.failed_at, state = 'open', passed_head = NULL, recovered_head = NULL, note = NULL, ended_at = NULL",
        params![gb.goal, gb.branch, key, failure.goal_head, failure.main, failure.why, failure.signature, filed, now()],
    )?;
    conn.execute(
        "UPDATE goal_branch SET state = 'red', red_reason = ?2, red_main = ?3, red_issue = ?4 WHERE goal_id = ?1",
        params![gb.goal, failure.why, failure.main, key],
    )?;
    Ok(())
}

/// Before a red goal branch moves to `head`, whose merge passed: recorded, so `interrupted` can
/// finish a recovery that stopped after the branch moved.
pub(crate) fn passed(db: &Db, gb: &GoalBranch, head: &str) -> Result<()> {
    db.conn.execute("UPDATE goal_repair SET passed_head = ?3 WHERE goal_id = ?1 AND branch = ?2 AND state = 'open'", params![gb.goal, gb.branch, head])?;
    Ok(())
}

/// The head that passed and that the goal branch, still red, already holds at `head`.
pub(crate) fn interrupted(db: &Db, root: &Path, gb: &GoalBranch, head: &str) -> Result<Option<String>> {
    if gb.state != "red" {
        return Ok(None);
    }
    let passed: Option<String> = db
        .conn
        .query_row(
            "SELECT passed_head FROM goal_repair WHERE goal_id = ?1 AND branch = ?2 AND state = 'open' AND main_head = ?3 AND passed_head IS NOT NULL ORDER BY id DESC LIMIT 1",
            params![gb.goal, gb.branch, gb.red_main],
            |r| r.get(0),
        )
        .optional()?;
    Ok(passed.filter(|p| is_ancestor(root, p, head)))
}

/// What git says about a card's failures and any work on it.
struct Seen {
    /// The recovered head holds the goal branch's head and the main commit of every failure.
    contained: bool,
    /// A branch names the card, or git could not say.
    branch: bool,
}

/// Why a card is not closed with the recovery, or None: it is closed. `touched`: an event on it
/// since it was filed that is not Nitely's own.
fn keep(seen: &Seen, card: &IssueRecord, tracked: bool, touched: bool, asks: bool) -> Option<&'static str> {
    if !tracked {
        return Some("it was filed before Nitely linked repair cards to their failure");
    }
    if !seen.contained {
        return Some("that head does not hold every commit this card's failures were about");
    }
    if card.claimed_by.is_some() || seen.branch {
        return Some("work on it has started");
    }
    if touched || asks || card.state != "Todo" || card.origin != "nitely" || card.owner != "agent" {
        return Some("it was changed after it was filed");
    }
    None
}

/// Whether a branch here or on origin names `key`, or git could not say.
fn has_branch(root: &Path, key: &str) -> bool {
    let named = |b: &str| crate::git::parse_branch(b).1.is_some_and(|k| k.eq_ignore_ascii_case(key));
    let list = |strip: &str, refs: &str| git(root, &["for-each-ref", &format!("--format=%(refname:lstrip={strip})"), refs]);
    match (list("2", "refs/heads"), list("3", "refs/remotes")) {
        (Ok(here), Ok(there)) => here.lines().chain(there.lines()).any(|b| named(b.trim())),
        _ => true,
    }
}

struct Card {
    key: String,
    filed_event: i64,
    heads: Vec<(String, String, String)>, // (goal head, main, reason)
}

fn open_cards(db: &Db, gb: &GoalBranch) -> Result<Vec<Card>> {
    let mut stmt = db.conn.prepare("SELECT issue_key, filed_event, goal_head, main_head, reason FROM goal_repair WHERE goal_id = ?1 AND branch = ?2 AND state = 'open' ORDER BY id")?;
    let rows = stmt.query_map(params![gb.goal, gb.branch], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, (r.get(2)?, r.get(3)?, r.get(4)?))))?;
    let mut cards: Vec<Card> = Vec::new();
    for row in rows {
        let (key, filed_event, heads) = row?;
        match cards.iter_mut().find(|c| c.key == key) {
            Some(card) => card.heads.push(heads),
            None => cards.push(Card { key, filed_event, heads: vec![heads] }),
        }
    }
    // A branch red since before the table: its card has no failure on record.
    if let Some(key) = gb.red_issue.as_ref().filter(|k| !cards.iter().any(|c| c.key == **k)) {
        cards.push(Card { key: key.clone(), filed_event: 0, heads: vec![] });
    }
    Ok(cards)
}

/// Turns the goal branch green at `head` and settles its open repair cards, in one transaction, so
/// a claim or an edit made meanwhile is seen. `how` says what brought main in; `landed` is the item
/// whose land did, which its land closes itself. Returns the cards it closed. The caller completes
/// the goal when that was its last open work.
pub(crate) fn recovered(db: &mut Db, root: &Path, gb: &GoalBranch, head: &str, how: &str, landed: Option<&str>, actor: &Actor) -> Result<Vec<String>> {
    // Git first: the write lock is not held while it runs.
    let mut cards = Vec::new();
    for card in open_cards(db, gb)? {
        let contained = !card.heads.is_empty() && card.heads.iter().all(|(goal, main, _)| is_ancestor(root, goal, head) && is_ancestor(root, main, head));
        let seen = Seen { contained, branch: has_branch(root, &card.key) };
        cards.push((card, seen));
    }
    let mut closed = Vec::new();
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    tx.execute("UPDATE goal_branch SET state = 'green', red_reason = NULL, red_main = NULL, red_issue = NULL WHERE goal_id = ?1", [gb.goal])?;
    for (card, seen) in &cards {
        let settle = |state: &str, note: &str| {
            tx.execute(
                "UPDATE goal_repair SET state = ?3, recovered_head = ?4, note = ?5, ended_at = ?6 WHERE goal_id = ?1 AND issue_key = ?2 AND state = 'open'",
                params![gb.goal, card.key, state, head, note, now()],
            )
        };
        // Its own land closes it, and a card closed already needs nothing.
        let issue = db.issue(&card.key)?.filter(|i| i.is_open());
        let Some(issue) = issue.filter(|_| !landed.is_some_and(|k| k.eq_ignore_ascii_case(&card.key))) else {
            settle("resolved", how)?;
            continue;
        };
        let (touched, asks): (bool, bool) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM event WHERE issue_key = ?1 COLLATE NOCASE AND id > ?2 AND type != 'goal_branch'),
                    EXISTS(SELECT 1 FROM ask WHERE issue_key = ?1 COLLATE NOCASE AND answer IS NULL AND closed IS NULL)",
            params![issue.key, card.filed_event],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if let Some(why) = keep(seen, &issue, card.filed_event > 0, touched, asks) {
            settle("kept", why)?;
            tx.execute(
                "INSERT INTO event (ts, actor, issue_key, type, summary) VALUES (?1, ?2, ?3, 'goal_branch', ?4)",
                params![now(), actor.id(), issue.key, format!("{} is green again at {}: {how}. This card stays open for review: {why}. Close it if nothing is left to do.", gb.branch, short(head))],
            )?;
            continue;
        }
        let failures: Vec<String> = card.heads.iter().map(|(goal, main, why)| format!("main at {main} into {} at {goal} ({why})", gb.branch)).collect();
        let evidence = format!(
            "{} recovered at {head}: {how}. By ancestry that head holds both sides of each merge that failed: {}. Nobody had started this repair or changed the card.",
            gb.branch,
            failures.join("; ")
        );
        crate::issues::write_move(&tx, &issue, "Done", "completed", Some(&evidence), None, actor)?;
        settle("resolved", &evidence)?;
        closed.push(issue.key);
    }
    tx.commit().context("recording that the goal branch recovered")?;
    Ok(closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_untouched_card_whose_failures_the_head_holds_is_closed() {
        let mut db = Db::open(&crate::paths::unique_temp("nitely-goal-repair", ".db")).unwrap();
        db.create_project("APP", "App").unwrap();
        let new = NewIssue { project: "APP".into(), title: "goal-1 cannot take main".into(), body: "b".into(), kind: "bug".into(), evidence: "e".into(), source: "claude".into(), ..Default::default() };
        let card = db.create_issue(&new, &Actor::Human).unwrap();
        let seen = |contained, branch| Seen { contained, branch };
        let ok = seen(true, false);
        assert_eq!(keep(&ok, &card, true, false, false), None);

        assert!(keep(&ok, &card, false, false, false).is_some(), "no failure on record");
        assert!(keep(&seen(false, false), &card, true, false, false).is_some(), "another failure than the one that recovered");
        assert!(keep(&seen(true, true), &card, true, false, false).is_some(), "a branch names it");
        assert!(keep(&ok, &card, true, true, false).is_some(), "someone edited or noted on it");
        assert!(keep(&ok, &card, true, false, true).is_some(), "a question is open on it");
        let changed = |f: &dyn Fn(&mut IssueRecord)| {
            let mut c = card.clone();
            f(&mut c);
            keep(&ok, &c, true, false, false).is_some()
        };
        assert!(changed(&|c| c.claimed_by = Some("codex:x".into())));
        assert!(changed(&|c| c.state = "Backlog".into()));
        assert!(changed(&|c| c.owner = "human".into()));
    }

    #[test]
    fn the_same_failure_is_the_same_files_or_the_same_tests() {
        let files = |f: &[&str]| conflict_signature(&f.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(files(&["b", "a"]), files(&["a", "b"]));
        assert_ne!(files(&["a"]), files(&["a", "b"]));
        assert_eq!(files(&[]), None);

        let gate = |output: &str| GateResult {
            mode_authority: None,
            plan: None,
            skipped: None,
            passed: false,
            commit: "c".into(),
            results: vec![playbook::CommandResult { step: None, command: "cargo test".into(), ok: false, seconds: 1, output: output.into(), skipped: false, timed_out: false }],
            warnings: vec![],
            flaked: vec![],
            lane_run: None,
        };
        let a = checks_signature(&gate("test x::a ... FAILED\n"));
        assert!(a.is_some());
        assert_eq!(a, checks_signature(&gate("noise\ntest x::a ... FAILED\n")));
        assert_ne!(a, checks_signature(&gate("test x::b ... FAILED\n")));
        assert_eq!(checks_signature(&gate("error: could not compile")), None, "no test named: it may be another failure");
    }
}
