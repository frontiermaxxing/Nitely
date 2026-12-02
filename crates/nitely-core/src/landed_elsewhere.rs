//! Done for an issue whose change reached the integration branch without landing by itself
//! (NIT-361): merged by hand, or rebased into another issue's change that landed. Done is refused
//! while a submitted change has not landed since (`Db::check_move`); this records the landing the
//! integration branch shows, so Done goes through and the goal counts the work as shipped.

use anyhow::Result;
use rusqlite::OptionalExtension;
use std::path::Path;

use crate::db::Db;
use crate::issues::Actor;
use crate::playbook::{self, Playbook};

/// Whether the work is on the integration branch: `git cherry <base> <tip>` says every commit is
/// there, the tip itself (no lines) or each one as an equivalent patch (`-`, as a rebase or a fold
/// into another change keeps them), and `merges`, `git rev-list --merges <base>..<tip>`, is empty:
/// cherry passes over merge commits, whose own resolution changes it cannot see.
pub fn all_on_base(cherry: &str, merges: &str) -> bool {
    merges.trim().is_empty() && cherry.lines().filter(|l| !l.trim().is_empty()).all(|l| l.starts_with('-'))
}

/// The commits that must be on the integration branch for an issue to count as landed: the head
/// it was last submitted at, so a branch reset after its submit cannot hide unshipped commits, and
/// its branch's tip as it is now, which holds anything committed since.
pub fn must_be_on_base(submitted: (&str, &str), tips: &[(String, String)]) -> Vec<String> {
    let (branch, head) = submitted;
    let mut revs = vec![head.to_string()];
    revs.extend(tips.iter().filter(|(b, _)| b == branch).map(|(_, t)| t.clone()));
    revs.dedup();
    revs
}

/// The newer of the issue's last submit job and its last review (`submit --wait` before jobs ran
/// it left only the review), as (branch, submitted head).
fn last_submitted(db: &Db, key: &str) -> Result<Option<(String, String)>> {
    let job: Option<(String, String, i64)> = db
        .conn
        .query_row("SELECT branch, head, queued_at FROM submit_job WHERE issue_key = ?1 COLLATE NOCASE ORDER BY id DESC LIMIT 1", [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let review: Option<(Option<String>, String, i64)> = db
        .conn
        .query_row("SELECT branch, commit_sha, ts FROM review WHERE issue_key = ?1 COLLATE NOCASE ORDER BY id DESC LIMIT 1", [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(match (job, review) {
        (Some((_, _, jt)), Some((Some(rb), rh, rt))) if rt > jt => Some((rb, rh)),
        (Some((jb, jh, _)), _) => Some((jb, jh)),
        (None, Some((Some(rb), rh, _))) => Some((rb, rh)),
        _ => None,
    })
}

/// Before Done: when `key`'s last submitted change has not landed by itself, but the integration
/// branch of the repo at `root` (or its remote-tracking ref when local is behind) holds every
/// commit of it (`must_be_on_base`, `all_on_base`), records the landing as a `landed` event, which
/// like a land's ends with the commit it landed at; retires the issue's queued submit and its pull
/// request (GitHub or Bitbucket), saying on the issue when the pull request could not be closed;
/// and says what it recorded. None: nothing to record, and Done stays refused. It records nothing
/// for a Done that would be refused anyway (no `evidence`, an open question), and refuses while a
/// submit of the issue runs: it could reopen it.
pub fn record(db: &mut Db, root: &Path, key: &str, evidence: Option<&str>, actor: &Actor) -> Result<Option<String>> {
    let Some(issue) = db.issue(key)? else { return Ok(None) };
    if issue.origin != "nitely" || evidence.is_none_or(|e| e.trim().is_empty()) {
        return Ok(None);
    }
    db.check_open_asks(&issue.key, "Done")?;
    let (submitted, landed): (Option<i64>, Option<i64>) = db.conn.query_row(
        "SELECT (SELECT MAX(id) FROM event WHERE issue_key = ?1 COLLATE NOCASE AND type = 'submit'),
                (SELECT MAX(id) FROM event WHERE issue_key = ?1 COLLATE NOCASE AND type = 'landed')",
        [&issue.key],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // In a Tracking project, with no handed-in change left to land: what was committed in place
    // since the last recorded landing (NIT-789), also after the issue was reopened.
    if submitted.is_none_or(|s| landed.is_some_and(|l| l >= s)) && crate::project_modes::tracking_issue(db, &issue.key)? {
        return in_place(db, root, &issue.key, actor);
    }
    // Nothing submitted, or landed since it was: not the case Done refuses.
    if submitted.is_none_or(|s| landed.is_some_and(|l| l >= s)) {
        return Ok(None);
    }
    let running: bool = db.conn.query_row("SELECT EXISTS(SELECT 1 FROM submit_job WHERE issue_key = ?1 COLLATE NOCASE AND state = 'running')", [&issue.key], |r| r.get(0))?;
    if running {
        anyhow::bail!("a submit of {} is running; wait for it to finish (submit_status) before closing the issue", issue.key);
    }
    // No submitted head known: nothing shows what was handed in, so Done stays refused.
    let Some((branch, head)) = last_submitted(db, &issue.key)? else { return Ok(None) };
    let refs = playbook::git(root, &["for-each-ref", "--format=%(refname:short) %(objectname)", "refs/heads/"]).unwrap_or_default();
    let tips: Vec<(String, String)> = refs.lines().filter_map(|l| l.split_once(' ')).map(|(b, t)| (b.to_string(), t.trim().to_string())).collect();
    let base = playbook::diff_base(root, Playbook::load(root)?.integration_branch());
    for rev in must_be_on_base((&branch, &head), &tips) {
        let (Ok(cherry), Ok(merges)) = (playbook::git(root, &["cherry", &base, &rev]), playbook::git(root, &["rev-list", "--merges", &format!("{base}..{rev}")])) else { return Ok(None) };
        if !all_on_base(&cherry, &merges) {
            return Ok(None);
        }
    }
    let at = playbook::git(root, &["rev-parse", &base])?.trim().to_string();
    let said = format!("Landed {branch} on {base} without a land of its own: its commits are there at {at}");
    db.log_event(actor, Some(&issue.key), None, "landed", &said)?;
    // Its own submit is superseded, and its pull request closed with why.
    db.conn.execute("UPDATE submit_job SET state = 'superseded', ended_at = ?2 WHERE issue_key = ?1 COLLATE NOCASE AND state = 'queued'", rusqlite::params![issue.key, crate::db::now()])?;
    let why = format!("{} reached {base} without a land of its own: its commits are there at {at}. Closed by Nitely.", issue.key);
    let mut told = said.clone();
    // A goal's checkpoint closes as its land would have closed it: one that reached main another
    // way, or whose land died after pushing main (NIT-600), would otherwise stay open for good.
    match crate::goal_branch::checkpoint_landed(db, root, &issue.key, actor) {
        Ok(Some(closed)) => told.push_str(&format!("; {closed}")),
        Ok(None) => {}
        Err(e) => {
            let left = format!("The goal's checkpoint record could not be closed: {e:#}");
            db.log_event(actor, Some(&issue.key), None, "note", &left)?;
            told.push_str(&format!("; {left}"));
        }
    }
    match crate::remote::close_pr(&root.to_string_lossy(), &branch, &why) {
        Ok(Some(url)) => told.push_str(&format!("; closed {url}")),
        Ok(None) => {}
        Err(e) => {
            let left = format!("Its pull request for {branch} could not be closed, so it is still open: {e:#}. Close it by hand.");
            db.log_event(actor, Some(&issue.key), None, "note", &left)?;
            told.push_str(&format!("; {left}"));
        }
    }
    Ok(Some(told))
}

/// Whether a commit subject names `key` as itself, not as the start of a longer key (APP-12 in
/// "Survey (APP-12)", not in "APP-120").
pub fn names_key(subject: &str, key: &str) -> bool {
    let (s, k) = (subject.to_uppercase(), key.to_uppercase());
    s.match_indices(&k).any(|(at, _)| {
        let before = s[..at].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric());
        let after = s[at + k.len()..].chars().next().is_none_or(|c| !c.is_ascii_digit());
        before && after
    })
}

/// The files that differ between `from` and `to`: their net change, so a change reverted since
/// is not there and one restored is. Read as the repository's paths (NUL-separated, never quoted),
/// both sides of a rename.
pub(crate) fn net_files(root: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let out = playbook::git(root, &["diff", "--name-only", "--no-renames", "-z", from, to])?;
    let mut files: Vec<String> = out.split('\0').filter(|f| !f.is_empty()).map(str::to_string).collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// What a person must still approve, or what is blocked, among `files`, on the rules of the
/// playbook `pb` and, when given, of the published one: a change that edits the rules themselves is
/// judged by the rules it would replace as well.
pub(crate) fn needs_the_person(pbs: &[&Playbook], files: &[String]) -> Result<Vec<String>> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    let mut needs = Vec::new();
    for pb in pbs {
        needs.extend(pb.human_reasons(files)?);
        if let Err(e) = pb.approval.check_blocked(files) {
            needs.push(format!("{e:#}"));
        }
    }
    needs.sort();
    needs.dedup();
    Ok(needs)
}

/// The playbook as published, at `trusted`, under `key`'s project mode, when it parses there.
fn published_playbook(db: &Db, root: &Path, trusted: &str, key: &str) -> Result<Option<Playbook>> {
    let Ok(text) = playbook::git(root, &["show", &format!("{trusted}:{}", playbook::PLAYBOOK_PATH)]) else { return Ok(None) };
    let Ok(mut pb) = Playbook::parse(&text) else { return Ok(None) };
    crate::project_modes::apply_issue(db, key, &mut pb)?;
    Ok(Some(pb))
}

/// What the commits on the integration branch `base` up to `tip` that are not yet published would
/// need the person for: their net change, against the rules as published and as they stand
/// (NIT-789). Nothing for a repo with no origin, where nothing is published. Refused when what is
/// published cannot be told.
pub(crate) fn unpublished_needs(db: &Db, root: &Path, base: &str, tip: &str, key: &str) -> Result<Vec<String>> {
    if !playbook::has_origin(root) {
        return Ok(vec![]);
    }
    let trusted = crate::land::trusted_refs(root, base)?;
    let mut args = vec!["rev-list", "--reverse", "--topo-order", tip, "--not"];
    args.extend(trusted.iter().map(String::as_str));
    let Some(oldest) = playbook::git(root, &args)?.lines().next().map(str::to_string) else { return Ok(vec![]) };
    let from = playbook::git(root, &["rev-parse", &format!("{oldest}^")])?.trim().to_string();
    let mut current = Playbook::load(root)?;
    crate::project_modes::apply_issue(db, key, &mut current)?;
    let published = published_playbook(db, root, &trusted[0], key)?;
    let pbs: Vec<&Playbook> = std::iter::once(&current).chain(published.as_ref()).collect();
    needs_the_person(&pbs, &net_files(root, &from, tip)?)
}

/// A Tracking project's issue closed after its agent committed it in place, on the integration
/// branch, with the key in the subject (NIT-789). Nitely publishes the integration branch for it:
/// first it checks what that would publish (every commit not yet published, by its net change) and
/// what the issue's own commits since its last landing still change; a path the person approves or
/// a blocked one refuses Done, saying what to do. Then it pushes the branch and records the newest
/// commit naming the key as where it landed. None when no new commit names the key: Done goes on,
/// as for an issue that changed no files.
fn in_place(db: &mut Db, root: &Path, key: &str, actor: &Actor) -> Result<Option<String>> {
    let mut pb = Playbook::load(root)?;
    crate::project_modes::apply_issue(db, key, &mut pb)?;
    let branch = pb.integration_branch().to_string();
    let base = playbook::diff_base(root, &branch);
    // Since the last recorded landing, when it names a commit on the branch.
    let last: Option<String> = db.conn.query_row("SELECT summary FROM event WHERE issue_key = ?1 COLLATE NOCASE AND type = 'landed' ORDER BY id DESC LIMIT 1", [key], |r| r.get(0)).optional()?;
    let since = last.and_then(|s| s.rsplit(' ').next().map(str::to_string)).filter(|c| playbook::git(root, &["merge-base", "--is-ancestor", c, &base]).is_ok());
    let mut args = vec!["log".to_string(), base.clone(), "-i".into(), "-F".into(), format!("--grep={key}"), "--format=%H%x09%s".into(), "-n".into(), "200".into()];
    if let Some(c) = &since {
        args.extend(["--not".to_string(), c.clone()]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let log = playbook::git(root, &args).unwrap_or_default();
    let keyed: Vec<String> = log.lines().filter_map(|l| l.split_once('\t')).filter(|(_, s)| names_key(s, key)).map(|(sha, _)| sha.to_string()).collect();
    let Some(newest) = keyed.first().cloned() else { return Ok(None) };
    let tip = playbook::git(root, &["rev-parse", &base])?.trim().to_string();
    // The issue's own commits: what they changed that still differs at the tip (a change reverted
    // since is gone, one restored by reverting the revert is not).
    let oldest = keyed.last().expect("one at least");
    let from = playbook::git(root, &["rev-parse", &format!("{oldest}^")])?.trim().to_string();
    let mut touched = Vec::new();
    for sha in &keyed {
        touched.extend(playbook::git(root, &["show", "--name-only", "--no-renames", "-z", "--format=", sha])?.split('\0').filter(|f| !f.is_empty()).map(str::to_string));
    }
    let in_effect: Vec<String> = net_files(root, &from, &tip)?.into_iter().filter(|f| touched.contains(f)).collect();
    let mut needs = needs_the_person(&[&pb], &in_effect)?;
    // And everything closing it would publish.
    needs.extend(unpublished_needs(db, root, &branch, &tip, key)?);
    needs.sort();
    needs.dedup();
    if !needs.is_empty() {
        anyhow::bail!(
            "{key}'s change, or another commit on {branch} not yet published, touches what the person approves ({}), and a commit in place cannot wait for their approval. It is on {branch} already: `ask` the person whether to keep it, or revert it (`git revert`, with the key in the subject). Next time, a change there goes through `start_task` and `submit`, which waits for their approval",
            needs.join("; ")
        );
    }
    // Published by Nitely, now that it is checked: agents in place do not push themselves.
    let pushed = if playbook::has_origin(root) {
        match playbook::git_remote(root, &["push", "--quiet", "origin", &format!("{tip}:refs/heads/{branch}")]) {
            Ok(_) => String::new(),
            Err(e) => format!(" It could not be pushed ({}): push {branch} yourself.", e.to_string().lines().next().unwrap_or_default()),
        }
    } else {
        String::new()
    };
    let n = keyed.len();
    let said = format!("Landed in place, {n} commit{} naming {key}, on {branch} at {newest}", if n == 1 { "" } else { "s" });
    db.log_event(actor, Some(key), None, "landed", &said)?;
    if !pushed.is_empty() {
        db.log_event(actor, Some(key), None, "note", pushed.trim())?;
    }
    Ok(Some(if pushed.is_empty() { said } else { format!("{said}.{pushed}") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_counts_as_landed_only_when_every_submitted_commit_is_on_the_branch() {
        assert!(all_on_base("", ""), "the branch is on the integration branch: merged by hand");
        assert!(all_on_base("- 1f3a9c\n- 7be210\n", ""), "rebased or folded into another change: equivalent patches");
        assert!(!all_on_base("- 1f3a9c\n+ 7be210\n", ""), "one commit is not there: Done stays refused");
        assert!(!all_on_base("+ 7be210", ""));
        assert!(!all_on_base("- 1f3a9c\n", "9c01de\n"), "a merge on the branch may hold changes cherry cannot see");

        let tips = [("claude/app-3-x".to_string(), "aaa".to_string()), ("codex/app-3-again".to_string(), "bbb".to_string())];
        // The submitted head and its branch's tip as it is now, whatever other branches there are.
        assert_eq!(must_be_on_base(("claude/app-3-x", "000"), &tips), ["000", "aaa"]);
        assert_eq!(must_be_on_base(("claude/app-3-gone", "000"), &tips), ["000"], "the branch is gone: its head alone");
        assert_eq!(must_be_on_base(("claude/app-3-x", "aaa"), &tips), ["aaa"]);
    }
}
