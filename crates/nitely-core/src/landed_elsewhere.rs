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

/// Of `commits` (newest first, as `<sha>\t<subject>\t<body>` records), the ones still in effect:
/// a commit a later one reverts (`This reverts commit <sha>`) and that revert cancel each other.
pub(crate) fn not_reverted(commits: Vec<(String, String)>) -> Vec<String> {
    let reverted: Vec<String> = commits.iter().filter_map(|(_, body)| body.split("This reverts commit ").nth(1).map(|r| r.chars().take_while(|c| c.is_ascii_hexdigit()).collect::<String>())).filter(|r| r.len() >= 7).collect();
    commits
        .into_iter()
        .filter(|(sha, body)| !reverted.iter().any(|r| sha.starts_with(r.as_str())) && !body.contains("This reverts commit "))
        .map(|(sha, _)| sha)
        .collect()
}

/// The files `shas` change, both sides of a rename (as the approval check of a submit reads them).
pub(crate) fn files_of(root: &Path, shas: &[String]) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for sha in shas {
        files.extend(playbook::git(root, &["show", "--name-only", "--no-renames", "--format=", sha])?.lines().filter(|l| !l.is_empty()).map(str::to_string));
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// What a person must still approve, or what is blocked, among `files` on `pb`'s rules: the reason
/// a commit in place cannot stand without them.
pub(crate) fn needs_the_person(pb: &Playbook, files: &[String]) -> Result<Vec<String>> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    let mut needs = pb.human_reasons(files)?;
    if let Err(e) = pb.approval.check_blocked(files) {
        needs.push(format!("{e:#}"));
    }
    Ok(needs)
}

/// A Tracking project's issue closed after its agent committed it in place, on the integration
/// branch, with the key in the subject (NIT-789): records the newest such commit since the issue's
/// last recorded landing as where it landed. A commit in place cannot wait for the person's
/// approval, so one still in effect that touches a path they approve, or a blocked one, refuses
/// Done, saying what to do; one a later commit reverted does not. None when no new commit names
/// the key: Done goes on, as for an issue that changed no files.
fn in_place(db: &mut Db, root: &Path, key: &str, actor: &Actor) -> Result<Option<String>> {
    let mut pb = Playbook::load(root)?;
    crate::project_modes::apply_issue(db, key, &mut pb)?;
    let base = playbook::diff_base(root, pb.integration_branch());
    // Since the last recorded landing, when it names a commit on the branch.
    let last: Option<String> = db.conn.query_row("SELECT summary FROM event WHERE issue_key = ?1 COLLATE NOCASE AND type = 'landed' ORDER BY id DESC LIMIT 1", [key], |r| r.get(0)).optional()?;
    let since = last.and_then(|s| s.rsplit(' ').next().map(str::to_string)).filter(|c| playbook::git(root, &["merge-base", "--is-ancestor", c, &base]).is_ok());
    let mut args = vec!["log".to_string(), base.clone(), "-i".into(), "-F".into(), format!("--grep={key}"), "--format=%H%x09%s%x09%b%x1e".into(), "-n".into(), "200".into()];
    if let Some(c) = &since {
        args.extend(["--not".to_string(), c.clone()]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let log = playbook::git(root, &args).unwrap_or_default();
    let keyed: Vec<(String, String)> = log
        .split('\u{1e}')
        .filter_map(|r| {
            let mut parts = r.trim_start_matches('\n').splitn(3, '\t');
            let (sha, subject, body) = (parts.next()?, parts.next()?, parts.next().unwrap_or(""));
            (!sha.is_empty() && names_key(subject, key)).then(|| (sha.to_string(), format!("{subject}\n{body}")))
        })
        .collect();
    let Some(newest) = keyed.first().map(|(sha, _)| sha.clone()) else { return Ok(None) };
    let n = keyed.len();
    let in_effect = not_reverted(keyed);
    let needs = needs_the_person(&pb, &files_of(root, &in_effect)?)?;
    if !needs.is_empty() {
        anyhow::bail!(
            "{key}'s commits on {base} touch what the person approves ({}), and a commit in place cannot wait for their approval. It is on {base} already: `ask` the person whether to keep it, or revert it (`git revert`, keeping the key in the subject). Next time, a change there goes through `start_task` and `submit`, which waits for their approval",
            needs.join("; ")
        );
    }
    let said = format!("Landed in place, {n} commit{} naming {key}, on {base} at {newest}", if n == 1 { "" } else { "s" });
    db.log_event(actor, Some(key), None, "landed", &said)?;
    Ok(Some(said))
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
