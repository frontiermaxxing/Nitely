//! Whether what a project lands leaves this computer (NIT-806). Three outcomes are separate: a
//! change lands on the local integration branch (or goal branch), that branch is pushed to origin,
//! and a release is made. A local-only project does the first alone: Nitely pushes no branch and
//! no ref for it, opens or closes no pull request, and sends no snapshot to CI or another machine.
//! Checks, reviews and approvals are what they were.
//!
//! The policy is the person's, in the project's settings. A call can only narrow it (`--local`,
//! `--no-push`, `local_only`), never push for a local-only project. It is read again right before
//! each push, so work queued before it changed follows it as it is then.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::path::Path;

use crate::db::{now, Db};
use crate::issues::Actor;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Publication {
    pub project: String,
    pub local_only: bool,
    pub revision: i64,
}

/// Where a repo's landed changes go, for whoever is about to land one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Destination {
    pub repo: String,
    pub branch: String,
    /// Whether a land pushes the branch to origin.
    pub pushes: bool,
    pub says: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Overview {
    #[serde(flatten)]
    pub policy: Publication,
    pub destinations: Vec<Destination>,
}

/// Why something that would leave this computer did not happen.
pub const WHY: &str = "this project keeps its changes on this computer";

fn read(conn: &Connection, project: &str) -> Result<Publication> {
    conn.query_row(
        "SELECT p.key, COALESCE(l.local_only, 0), COALESCE(l.revision, 0) FROM project p LEFT JOIN project_publication l ON l.project = p.key WHERE p.key = ?1 COLLATE NOCASE",
        [project],
        |r| Ok(Publication { project: r.get(0)?, local_only: r.get(1)?, revision: r.get(2)? }),
    )
    .optional()?
    .with_context(|| format!("no project {project}"))
}

impl Db {
    pub fn project_publication(&self, project: &str) -> Result<Publication> {
        read(&self.conn, project)
    }

    /// Only the person changes it: turning it off lets the next land push what landed here.
    pub fn set_project_publication(&mut self, project: &str, local_only: bool, expected_revision: i64, actor: &Actor) -> Result<Publication> {
        if *actor != Actor::Human {
            bail!("only the person changes where a project's changes go, in project settings");
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = read(&tx, project)?;
        if before.revision != expected_revision {
            bail!("the setting changed meanwhile; reload before saving");
        }
        if before.local_only != local_only {
            tx.execute(
                "INSERT INTO project_publication (project, local_only, revision, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(project) DO UPDATE SET local_only = excluded.local_only, revision = excluded.revision, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
                params![before.project, local_only, before.revision + 1, now(), actor.id()],
            )?;
            let said = if local_only { "changes stay on this computer; nothing is pushed" } else { "landed changes are pushed to origin" };
            tx.execute(
                "INSERT INTO event (ts, actor, type, summary, payload) VALUES (?1, ?2, 'project_publication_changed', ?3, ?4)",
                params![now(), actor.id(), format!("{}: {said}", before.project), serde_json::json!({ "project": before.project, "local_only": local_only }).to_string()],
            )?;
        }
        let after = read(&tx, project)?;
        tx.commit()?;
        Ok(after)
    }
}

/// Whether `project`'s work in `root` stays on this computer: the project is local-only, or the
/// one `root` is connected to is (an issue of another project may land there too).
pub fn keeps_local(db: &Db, root: &Path, project: Option<&str>) -> Result<bool> {
    let local = |key: &str| -> Result<bool> {
        let set: Option<bool> = db.conn.query_row("SELECT local_only FROM project_publication WHERE project = ?1 COLLATE NOCASE", [key], |r| r.get(0)).optional()?;
        Ok(set.unwrap_or(false))
    };
    if project.map(local).transpose()?.unwrap_or(false) {
        return Ok(true);
    }
    let config = crate::Config::load_read_only()?;
    Ok(config.repo_for_main(&root.to_string_lossy()).and_then(|r| r.project.as_deref()).map(local).transpose()?.unwrap_or(false))
}

/// `keeps_local` for an issue's work.
pub fn keeps_issue_local(db: &Db, root: &Path, key: &str) -> Result<bool> {
    let project = db.issue(key)?.with_context(|| format!("no issue {key}"))?.project;
    keeps_local(db, root, project.as_deref())
}

/// `keeps_local` for a run that may leave this computer: by its project, or by its issue's when
/// that is another one landing in the same repo.
pub(crate) fn keeps_run_local(db: &Db, root: &Path, project: &str, issue: Option<&str>) -> Result<bool> {
    let of_issue = issue.map(|k| db.issue(k)).transpose()?.flatten().and_then(|i| i.project);
    Ok(keeps_local(db, root, Some(project))? || keeps_local(db, root, of_issue.as_deref())?)
}

/// Whether a push asked for still may happen, read right before it. A policy that cannot be read
/// keeps the change here: a push cannot be taken back.
pub(crate) fn may_push(db: &Db, root: &Path, key: &str) -> bool {
    keeps_issue_local(db, root, key).is_ok_and(|local| !local)
}

/// Remembers on the issue whether its latest submit is to stay here, for the land an approval sets
/// off later.
pub(crate) fn note_submitted(db: &Db, key: &str, local: bool) -> Result<()> {
    db.conn.execute("UPDATE issue SET submitted_local = ?2 WHERE key = ?1 COLLATE NOCASE AND submitted_local != ?2", params![key, local])?;
    Ok(())
}

pub(crate) fn submitted_local(db: &Db, key: &str) -> Result<bool> {
    Ok(db.conn.query_row("SELECT submitted_local FROM issue WHERE key = ?1 COLLATE NOCASE", [key], |r| r.get(0)).optional()?.unwrap_or(false))
}

/// Where a land into `branch` goes, said before it runs and with its result.
pub fn destination(branch: &str, has_origin: bool, push: bool) -> String {
    match (has_origin, push) {
        (true, true) => format!("{branch} on this computer, then pushed to origin"),
        (true, false) => format!("{branch} on this computer only; nothing is pushed to origin"),
        (false, _) => format!("{branch} on this computer; the repo has no origin"),
    }
}

/// Where a land of `key` from `root` would go now. `local_only` is what the caller asked for.
pub fn destination_of(db: &Db, root: &Path, key: &str, local_only: bool) -> Result<String> {
    let pb = crate::playbook::Playbook::load(root)?;
    let push = !local_only && !keeps_issue_local(db, root, key)?;
    Ok(destination(&crate::goal_branch::lands_into(db, root, &pb, key)?, crate::playbook::has_origin(root), push))
}

/// `destination_of` for a submit about to run; None when its issue or repo cannot be told, which
/// the submit itself then says.
pub fn submit_destination(db: &Db, opts: &crate::submit::SubmitOptions) -> Option<String> {
    let (_, branch_key) = crate::playbook::current_worktree(opts.dir).ok()?;
    let key = opts.issue_key.map(str::to_string).or(branch_key)?;
    let root = crate::git::main_root(opts.dir)?;
    destination_of(db, Path::new(&root), &key, opts.local_only).ok()
}

/// The project's policy, and what it means in each of its repos.
pub fn overview(db: &Db, config: &crate::Config, project: &str) -> Result<Overview> {
    let policy = db.project_publication(project)?;
    let destinations = config
        .repos
        .iter()
        .filter(|r| r.project.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&policy.project)))
        .map(|r| {
            let origin = crate::playbook::has_origin(Path::new(&r.root));
            let pushes = origin && !policy.local_only;
            Destination { repo: r.name.clone(), branch: r.integration_branch.clone(), pushes, says: destination(&r.integration_branch, origin, !policy.local_only) }
        })
        .collect();
    Ok(Overview { policy, destinations })
}

/// For tests: the person sets the policy at whatever revision it is at now.
#[cfg(test)]
pub(crate) fn set_for_test(db: &mut Db, project: &str, local_only: bool) {
    let rev = db.project_publication(project).unwrap().revision;
    db.set_project_publication(project, local_only, rev, &Actor::Human).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_person_changes_it_and_a_project_pushes_until_they_do() {
        let dir = crate::paths::unique_temp("nitely-publication", "");
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Db::open(&dir.join("t.db")).unwrap();
        db.create_project("APP", "Example").unwrap();
        assert_eq!(db.project_publication("app").unwrap(), Publication { project: "APP".into(), local_only: false, revision: 0 });
        assert!(!keeps_local(&db, &dir, Some("APP")).unwrap());
        assert!(db.set_project_publication("APP", true, 0, &Actor::Agent("claude:test".into())).is_err(), "an agent cannot");
        assert_eq!(db.set_project_publication("APP", true, 0, &Actor::Human).unwrap().revision, 1);
        assert!(keeps_local(&db, &dir, Some("app")).unwrap());
        assert!(db.set_project_publication("APP", false, 0, &Actor::Human).is_err(), "a stale page cannot turn pushing back on");
        // It follows the project to a new key, and a project made again under an old key starts fresh.
        db.rekey_project("APP", "WEB").unwrap();
        assert!(db.project_publication("WEB").unwrap().local_only);
        db.remove_project("WEB", false).unwrap();
        db.create_project("WEB", "Again").unwrap();
        assert!(!db.project_publication("WEB").unwrap().local_only);
        std::fs::remove_dir_all(&dir).ok();
    }
}
