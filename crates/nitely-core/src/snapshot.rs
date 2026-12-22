//! The "Now" view's data: every worktree of every configured repo, joined with the latest agent
//! session working inside it, and every agent session on its own (`agents`), with the issue its own
//! work names. Several sessions often share a folder (every agent a coordinator starts runs from the
//! main checkout), so a folder is not an agent (NIT-273).

use anyhow::Result;
use rusqlite::OptionalExtension;
use serde::Serialize;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::{Config, RepoConfig};
use crate::db::{now, Db, IssueRecord, PrRecord, Session, SyncStatus};
use crate::issues::Ask;
use crate::git::{self, BranchState};

/// Sessions not seen for this long are left off the board.
const SESSION_WINDOW_SECS: i64 = 24 * 3600;

/// How long a session's report or note keeps naming the issue it works on, when it has claimed,
/// started or submitted nothing since.
const REPORT_NAMES_ISSUE_SECS: i64 = 30 * 60;

/// One agent session, wherever it runs: the Overview's "Right now", Now's agents and the counts of
/// what is moving are made of these, one per session.
#[derive(Debug, Clone, Serialize)]
pub struct AgentRow {
    pub session: Session,
    /// The repo it runs in, and that repo's project, when it is one of the configured repos.
    pub repo: Option<String>,
    pub project: Option<String>,
    /// The task worktree it runs in, when it runs in one rather than in a main checkout.
    pub worktree: Option<String>,
    /// The issue it works on: the one its latest claim, start_task or submit named, or its latest
    /// report or note while recent, else its worktree's issue.
    pub issue_key: Option<String>,
    pub issue: Option<IssueRecord>,
    /// Its latest report line, which says what it is doing better than its last tool call.
    pub report: Option<String>,
    /// It waits on the human, or its issue does.
    pub needs_me: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskRow {
    pub worktree: String,
    pub branch: Option<String>,
    pub is_main: bool,
    pub vendor: Option<String>,
    pub issue_key: Option<String>,
    pub state: Option<BranchState>,
    pub error: Option<String>,
    pub session: Option<Session>,
    pub issue: Option<IssueRecord>,
    /// The open PR for this branch, else its most recent merged or declined one.
    pub pr: Option<PrRecord>,
    /// A rebase is stopped, the agent is waiting on a human, or the issue waits on the human.
    pub needs_me: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Board {
    pub repos: Vec<RepoView>,
    /// Issues waiting on the human (Needs You), and the human's own open work outside Backlog, with
    /// no worktree on the board.
    pub needs_me_issues: Vec<IssueRecord>,
    /// Agents' questions still waiting for an answer.
    pub asks: Vec<Ask>,
    pub sync: Vec<SyncStatus>,
    /// Agents on other machines reaching this one through `nitely serve` (cwd `remote:<token>`),
    /// which no repo here can place.
    pub remote_sessions: Vec<Session>,
    /// Every agent session seen in the window on this machine, one row each, newest first.
    pub agents: Vec<AgentRow>,
    /// The latest land whose `[[land.after]]` steps failed, while no later land's ran clean: an
    /// install that failed leaves the installed nitely behind main and every submit refused (NIT-469).
    pub after_land_failed: Option<AfterLandFailed>,
    /// What the person is told and nothing waits on (NIT-570): newest first, until they dismiss it.
    pub notices: Vec<Notice>,
    /// Reviewers that cannot run (NIT-362), until they review again.
    pub reviewers_down: Vec<crate::reviewer_health::Down>,
    /// Open changes whose latest review was by their author's own vendor, to rerun.
    pub same_vendor_reviews: Vec<crate::reviewer_health::SameVendor>,
}

/// A notice for the person: the event that says it, its issue, when, and what it says.
#[derive(Debug, Clone, Serialize)]
pub struct Notice {
    pub id: i64,
    pub issue_key: Option<String>,
    pub ts: i64,
    pub summary: String,
}

/// How long a notice stays in the Inbox undismissed: it is news, not a decision.
const NOTICE_DAYS: i64 = 7;

/// A land whose after steps failed: the issue, when, and what its event said.
#[derive(Debug, Clone, Serialize)]
pub struct AfterLandFailed {
    pub issue: Option<String>,
    pub ts: i64,
    pub summary: String,
}

impl Db {
    /// `Board::after_land_failed`: the newest after-steps event, when it is a failure.
    /// The notices the person has not dismissed, from the last `NOTICE_DAYS`, the newest of each
    /// issue: an issue's review rounds that stalled under `stalled_reviews = "fix"` (NIT-570).
    pub fn notices(&self) -> Result<Vec<Notice>> {
        let start = format!("%{}%", crate::submit_rules::STALLED_NOTICE_START.replace('%', ""));
        let end = format!("%{}", crate::submit_rules::STALLED_NOTICE_END);
        // The few events of these types in the window come from the (type, ts) index; read by time
        // alone, every event of the week is read to find them (NIT-730). An issue's newest note is
        // found among that issue's events (`+x.type` keeps the type index out of it).
        let mut stmt = self.conn.prepare(
            "SELECT e.id, e.issue_key, e.ts, e.summary FROM active_event e
             WHERE e.id IN (SELECT id FROM event WHERE type IN ('note', ?4, ?5, ?6, ?7) AND ts >= ?3)
               AND NOT EXISTS (SELECT 1 FROM notice_dismissed d WHERE d.event_id = e.id)
               AND ((e.type = 'note' AND e.summary LIKE ?1 AND e.summary LIKE ?2
                     AND e.id = (SELECT MAX(x.id) FROM event x WHERE x.issue_key = e.issue_key AND +x.type = 'note' AND x.summary LIKE ?1 AND x.summary LIKE ?2))
                    OR e.type IN (?4, ?5, ?6, ?7))
             ORDER BY e.id DESC",
        )?;
        // And a goal that finished by itself, and the focus that went with it (NIT-611), and what a
        // quick change's review after landing found (NIT-625), and a thread that needs a look (NIT-804).
        let rows = stmt.query_map(rusqlite::params![start, end, crate::db::now() - NOTICE_DAYS * 86400, crate::goals::GOAL_COMPLETED, crate::goals::FOCUS_CLEARED, crate::quick_review::QUICK_FINDING, crate::host_threads::HANDOFF], |r| {
            Ok(Notice { id: r.get(0)?, issue_key: r.get(1)?, ts: r.get(2)?, summary: r.get::<_, Option<String>>(3)?.unwrap_or_default() })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The person dismisses notice `id`: it leaves the Inbox.
    pub fn dismiss_notice(&self, id: i64) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO notice_dismissed (event_id, dismissed_at) VALUES (?1, ?2)", rusqlite::params![id, crate::db::now()])?;
        Ok(())
    }

    pub fn after_land_failed(&self) -> Result<Option<AfterLandFailed>> {
        let latest: Option<(String, Option<String>, i64, Option<String>)> = self
            .conn
            .query_row(
                "SELECT type, issue_key, ts, summary FROM active_event WHERE type IN ('land_after', 'land_after_failed') ORDER BY ts DESC, id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        Ok(latest.filter(|(kind, ..)| kind == "land_after_failed").map(|(_, issue, ts, summary)| AfterLandFailed { issue, ts, summary: summary.unwrap_or_default() }))
    }
}

/// A local branch with no worktree: left over after a land, parked, or made by hand.
#[derive(Debug, Clone, Serialize)]
pub struct BranchRow {
    pub name: String,
    pub vendor: Option<String>,
    pub issue_key: Option<String>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub last_commit_subject: Option<String>,
    pub last_commit_at: Option<i64>,
    pub issue: Option<IssueRecord>,
    pub pr: Option<PrRecord>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoView {
    pub name: String,
    pub root: String,
    pub integration_branch: String,
    /// The project (issue prefix) this repo's work belongs to, when the config names one.
    pub project: Option<String>,
    pub rows: Vec<TaskRow>,
    /// Local branches checked out in no worktree (the integration branch aside), newest first.
    pub branches: Vec<BranchRow>,
    pub error: Option<String>,
    /// Sessions under this repo's root that match no worktree (e.g. a scratch folder).
    pub unmatched_sessions: Vec<Session>,
}

/// What git says about every configured repo, read once and shared by the board until the repos
/// change. Reading it is the slow part of a snapshot (each git process costs 0.1-0.8s on Windows),
/// so it starts as few processes as it can and runs them side by side.
pub struct GitState {
    repos: Vec<RepoGit>,
    /// `watch::repos_fingerprint` when it was read, and when.
    fingerprint: u64,
    read_at: Instant,
    /// What this read read again rather than reused (`read_git_from`): repos listed, worktrees
    /// counted.
    pub relisted: usize,
    pub recounted: usize,
}

struct RepoGit {
    root: String,
    /// What its branches were counted against.
    integration_branch: String,
    worktrees: Result<Vec<git::Worktree>, String>,
    /// Every local branch with its counts and last commit, from one `for-each-ref`.
    branches: Vec<git::BranchRef>,
    /// Per worktree, in the order of `worktrees`.
    states: Vec<Result<BranchState, String>>,
    slug: Option<String>,
    /// `watch::repo_fingerprint` when its worktrees and branches were read, and when.
    fingerprint: u64,
    listed_at: Instant,
    /// Per worktree, in the order of `worktrees`: when its uncommitted files were counted.
    counted: Vec<Counted>,
}

/// A worktree's count of uncommitted files, `git status`'s one git process, and what its HEAD and
/// index were (`git::worktree_fingerprint`) when it was counted.
#[derive(Clone)]
struct Counted {
    fingerprint: Option<u64>,
    /// The commit it was on.
    head: String,
    at: Instant,
    dirty: Option<u32>,
    /// The whole state, for a worktree whose branch the repo's one `for-each-ref` does not count
    /// (a detached HEAD: build lanes, a land stack): four git processes to read again. It stands
    /// while its own HEAD and index and the integration branch (`integration`) do not move.
    state: Option<BranchState>,
    integration: u64,
}

/// How long a repo's worktree list and branches stand while its refs and worktrees do not move.
const REPO_FRESH: Duration = Duration::from_secs(300);
/// How long a worktree's count of uncommitted files stands while its HEAD and index do not move:
/// edits move neither, so it is short where a session worked lately and long elsewhere.
const ACTIVE_FRESH: Duration = Duration::from_secs(20);
const IDLE_FRESH: Duration = Duration::from_secs(300);
/// A worktree is active when a session was seen in it this recently.
const ACTIVE_WINDOW_SECS: i64 = 600;

/// Git processes run side by side at most; more only queue up in the OS.
const GIT_LANES: usize = 8;

/// Runs `f` over `items` on up to `GIT_LANES` threads; results keep the order of `items`.
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let out: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..GIT_LANES.min(items.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                *out[i].lock().unwrap() = Some(f(item));
            });
        }
    });
    out.into_iter().map(|m| m.into_inner().unwrap().expect("every item ran")).collect()
}

/// Reads git for every repo: per repo its worktrees, branches and remote (in parallel), then one
/// `git status` per worktree (in parallel across all repos).
pub fn read_git(config: &Config) -> GitState {
    read_git_from(config, None, &|_| true)
}

/// One repo's worktrees, branches and remote, as read: what `read_git_from` reuses while the
/// repo's refs and worktrees do not move.
type Listed = (Result<Vec<git::Worktree>, String>, Vec<git::BranchRef>, Option<String>, u64, Instant);

/// `read_git`, reading again only what moved since `before` (NIT-339): a repo's worktree list and
/// branches when its refs or worktrees moved (or after REPO_FRESH), and a worktree's uncommitted
/// files when its HEAD or index moved, or after ACTIVE_FRESH where `active` (a session worked in
/// it lately) and IDLE_FRESH elsewhere. Its counts against the integration branch and its last
/// commit come from the repo's branches, so they are as current as the refs.
/// Whether a repo's worktree list and branches read at `listed_at` with refs at `was` still stand
/// at `now`, its refs now at `fp` (NIT-537): its refs and worktrees did not move, and not for
/// longer than REPO_FRESH.
fn reuse_listing(was: u64, listed_at: Instant, fp: u64, now: Instant) -> bool {
    was == fp && now.saturating_duration_since(listed_at) < REPO_FRESH
}

/// Whether a worktree's earlier count `c` still stands at `now` (NIT-537): its HEAD and index
/// (`fp`, None when it cannot be told) and the commit it is on did not move, it was counted, and it
/// is younger than `fresh`.
fn reuse_count(c: &Counted, fp: Option<u64>, head: &str, now: Instant, fresh: Duration) -> bool {
    fp.is_some() && c.fingerprint == fp && c.head == head && c.dirty.is_some() && now.saturating_duration_since(c.at) < fresh
}

pub fn read_git_from(config: &Config, before: Option<&GitState>, active: &(dyn Fn(&str) -> bool + Sync)) -> GitState {
    let fingerprint = crate::watch::repos_fingerprint(config);
    // Counts against another integration branch are not reused.
    let earlier = |repo: &RepoConfig| before.and_then(|b| b.repos.iter().find(|r| r.root == repo.root && r.integration_branch == repo.integration_branch));
    let heads: Vec<Listed> = par_map(&config.repos, |repo: &RepoConfig| {
        let fp = crate::watch::repo_fingerprint(std::path::Path::new(&repo.root));
        if let Some(e) = earlier(repo).filter(|e| reuse_listing(e.fingerprint, e.listed_at, fp, Instant::now())) {
            return (e.worktrees.clone(), e.branches.clone(), e.slug.clone(), fp, e.listed_at);
        }
        let worktrees = git::list_worktrees(&repo.root).map_err(|e| e.to_string());
        let branches = git::list_branches(&repo.root, &repo.integration_branch).unwrap_or_default();
        let slug = git::bitbucket_slug(&repo.root).or_else(|| git::github_slug(&repo.root));
        (worktrees, branches, slug, fp, Instant::now())
    });
    // A repo whose worktrees and branches were reused: its refs did not move.
    let still: Vec<bool> = heads.iter().zip(&config.repos).map(|(h, repo)| earlier(repo).is_some_and(|e| e.listed_at == h.4)).collect();
    let integration: Vec<u64> = config.repos.iter().map(|r| git::ref_fingerprint(&r.root, &r.integration_branch)).collect();
    let jobs: Vec<(&git::Worktree, &RepoConfig, &[git::BranchRef], u64)> = heads
        .iter()
        .enumerate()
        .flat_map(|(r, (worktrees, branches, ..))| {
            let repo = &config.repos[r];
            let integration = integration[r];
            worktrees.iter().flatten().map(move |wt| (wt, repo, branches.as_slice(), integration))
        })
        .collect();
    let read = par_map(&jobs, |(wt, repo, branches, integration)| {
        let line = wt.branch.as_deref().and_then(|b| branches.iter().find(|x| x.name == b));
        let counted_by_repo = line.is_some_and(|b| b.ahead.is_some() && b.behind.is_some());
        let fp = git::worktree_fingerprint(&wt.path);
        let fresh = if active(&wt.path) { ACTIVE_FRESH } else { IDLE_FRESH };
        let last = earlier(repo).and_then(|e| {
            let i = e.worktrees.as_ref().ok()?.iter().position(|w| w.path == wt.path)?;
            e.counted.get(i).cloned()
        });
        // The commit it is on comes from the repo's listing, which moves with every ref: a branch
        // moved under it (`git update-ref`) leaves its HEAD file and index as they were.
        let reuse = last.filter(|c| reuse_count(c, fp, &wt.head, Instant::now(), fresh));
        // Not counted by the repo's branches: its counts against the integration branch are its
        // own reads, current while neither it nor the repo's refs moved.
        if !counted_by_repo {
            if let Some(c) = reuse.as_ref().filter(|c| c.integration == *integration && c.state.is_some()).cloned() {
                return (Ok(c.state.clone().expect("filtered")), c, false);
            }
        }
        let state = git::worktree_state_with(&wt.path, &repo.integration_branch, line, reuse.as_ref().and_then(|c| c.dirty)).map_err(|e| e.to_string());
        let counted = match reuse.filter(|_| counted_by_repo) {
            Some(c) => (c, false),
            // Taken again after the count: `git status` may rewrite the index as it reads it.
            None => (
                Counted {
                    fingerprint: git::worktree_fingerprint(&wt.path),
                    head: wt.head.clone(),
                    at: Instant::now(),
                    dirty: state.as_ref().ok().map(|s| s.dirty_files),
                    state: state.as_ref().ok().filter(|_| !counted_by_repo).cloned(),
                    integration: *integration,
                },
                true,
            ),
        };
        (state, counted.0, counted.1)
    });
    let relisted = still.iter().filter(|s| !**s).count();
    let recounted = read.iter().filter(|r| r.2).count();
    let mut read = read.into_iter();
    let repos = heads
        .into_iter()
        .zip(&config.repos)
        .map(|((worktrees, branches, slug, fingerprint, listed_at), repo)| {
            let n = worktrees.as_ref().map_or(0, Vec::len);
            let (states, counted): (Vec<_>, Vec<_>) = read.by_ref().take(n).map(|(s, c, _)| (s, c)).unzip();
            RepoGit { root: repo.root.clone(), integration_branch: repo.integration_branch.clone(), states, worktrees, branches, slug, fingerprint, listed_at, counted }
        })
        .collect();
    GitState { repos, fingerprint, read_at: Instant::now(), relisted, recounted }
}

/// Git state reused across snapshots: while no ref, HEAD, worktree list or the config moved, and
/// for at most `GIT_FRESH`, a snapshot reads only the database. Uncommitted edits (which move
/// none of those) show within `GIT_FRESH`, as the app's fallback refresh asks for a new one.
pub struct GitCache(Mutex<Option<Arc<GitState>>>);

const GIT_FRESH: Duration = Duration::from_secs(25);

impl GitCache {
    pub const fn new() -> GitCache {
        GitCache(Mutex::new(None))
    }

    /// The cached state when it is still current for `config`, else a read of what moved since
    /// (`read_git_from`; `active` says where a session worked lately). The lock is held while
    /// reading, so refreshes that arrive together share one read.
    pub fn get(&self, config: &Config, active: &(dyn Fn(&str) -> bool + Sync)) -> Arc<GitState> {
        let mut cached = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let same_repos = |s: &GitState| s.repos.iter().map(|r| &r.root).eq(config.repos.iter().map(|r| &r.root));
        if let Some(state) = cached.as_ref() {
            if state.read_at.elapsed() < GIT_FRESH && same_repos(state) && state.fingerprint == crate::watch::repos_fingerprint(config) {
                return state.clone();
            }
        }
        let state = Arc::new(read_git_from(config, cached.as_deref(), active));
        *cached = Some(state.clone());
        state
    }
}

impl Default for GitCache {
    fn default() -> Self {
        GitCache::new()
    }
}

pub fn snapshot(config: &Config, db: &Db) -> Result<Board> {
    build(config, db, &read_git(config))
}

/// A snapshot that reuses `cache`'s git state while the repos have not changed, and reads again
/// only the worktrees that moved when they have.
pub fn snapshot_cached(config: &Config, db: &Db, cache: &GitCache) -> Result<Board> {
    let lately: Vec<String> = db.sessions_since(now() - ACTIVE_WINDOW_SECS)?.into_iter().map(|s| crate::paths::normalize(&s.cwd)).collect();
    let active = |worktree: &str| {
        let worktree = crate::paths::normalize(worktree);
        lately.iter().any(|cwd| within(cwd, &worktree))
    };
    build(config, db, &cache.get(config, &active))
}

/// Already-normalized paths: no filesystem work in the session/worktree comparison loops.
fn within(child: &str, parent: &str) -> bool {
    child == parent || child.strip_prefix(parent).is_some_and(|rest| rest.starts_with('/'))
}

/// One normalization per distinct path for this snapshot. On Windows, expanding a short cwd
/// such as RUNNER~1 calls the filesystem; doing it for every pair dominates a cached read.
struct BoardPaths<'a>(HashMap<&'a str, String>);

impl<'a> BoardPaths<'a> {
    fn new(paths: impl Iterator<Item = &'a str>) -> Self {
        let mut normalized = HashMap::new();
        for path in paths {
            normalized.entry(path).or_insert_with(|| crate::paths::normalize(path));
        }
        Self(normalized)
    }

    fn get(&self, path: &str) -> &str { &self.0[path] }

    fn contains(&self, child: &str, parent: &str) -> bool {
        within(self.get(child), self.get(parent))
    }
}

fn build(config: &Config, db: &Db, git_state: &GitState) -> Result<Board> {
    let sessions = db.sessions_since(now() - SESSION_WINDOW_SECS)?;
    let paths = BoardPaths::new(
        sessions.iter().map(|s| s.cwd.as_str())
            .chain(config.repos.iter().map(|r| r.root.as_str()))
            .chain(git_state.repos.iter().flat_map(|r| r.worktrees.iter().flatten().map(|w| w.path.as_str()))),
    );
    let issues = db.issues()?;
    let prs = db.prs()?;
    // Branches cut before a project changed its key still name the old one.
    let aliases = db.project_aliases()?;
    let mut views = Vec::new();

    for (repo, g) in config.repos.iter().zip(&git_state.repos) {
        let worktrees = match &g.worktrees {
            Ok(w) => w,
            Err(e) => {
                views.push(RepoView {
                    name: repo.name.clone(),
                    root: repo.root.clone(),
                    integration_branch: repo.integration_branch.clone(),
                    project: repo.project.clone(),
                    rows: vec![],
                    branches: vec![],
                    error: Some(e.clone()),
                    unmatched_sessions: vec![],
                });
                continue;
            }
        };

        // Longest path first, so a session in a nested worktree is not claimed by its parent.
        let mut order: Vec<usize> = (0..worktrees.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(worktrees[i].path.len()));
        let mut claimed = vec![false; sessions.len()];
        let mut session_for = vec![None; worktrees.len()];
        for &i in &order {
            for (j, s) in sessions.iter().enumerate() {
                if !claimed[j] && paths.contains(&s.cwd, &worktrees[i].path) {
                    claimed[j] = true;
                    // `sessions` is newest first, so the first match is the latest.
                    if session_for[i].is_none() {
                        session_for[i] = Some(s.clone());
                    }
                }
            }
        }

        let slug = g.slug.clone();
        let rows = worktrees
            .iter()
            .zip(session_for)
            .zip(&g.states)
            .map(|((wt, session), git_state)| {
                let (vendor, issue_key) = wt
                    .branch
                    .as_deref()
                    .map(git::parse_branch)
                    .unwrap_or((None, None));
                let issue_key = issue_key.map(|k| crate::projects::current_key(&aliases, &k));
                let (state, error) = match git_state {
                    Ok(s) => (Some(s.clone()), None),
                    Err(e) => (None, Some(e.clone())),
                };
                let issue = issue_key
                    .as_ref()
                    .and_then(|k| issues.iter().find(|i| &i.key == k).cloned());
                let pr = wt.branch.as_deref().and_then(|b| pr_for(&prs, slug.as_deref(), b));
                let needs_me = state.as_ref().is_some_and(|s| s.rebase_in_progress)
                    || session.as_ref().is_some_and(|s| s.state == "waiting")
                    || issue.as_ref().is_some_and(|i| i.needs_human());
                TaskRow {
                    worktree: wt.path.clone(),
                    branch: wt.branch.clone(),
                    is_main: wt.is_main,
                    vendor: session.as_ref().map(|s| s.vendor.clone()).or(vendor),
                    issue_key,
                    state,
                    error,
                    session,
                    issue,
                    pr,
                    needs_me,
                }
            })
            .collect();

        let branches = loose_branches(repo, worktrees, &g.branches, &issues, &prs, &aliases, slug.as_deref());

        let unmatched_sessions = sessions
            .iter()
            .zip(&claimed)
            .filter(|(s, c)| !**c && paths.contains(&s.cwd, &repo.root))
            .map(|(s, _)| s.clone())
            .collect();

        views.push(RepoView {
            name: repo.name.clone(),
            root: repo.root.clone(),
            integration_branch: repo.integration_branch.clone(),
            project: repo.project.clone(),
            rows,
            branches,
            error: None,
            unmatched_sessions,
        });
    }
    let on_board: HashSet<&str> = views
        .iter()
        .flat_map(|v| v.rows.iter())
        .filter_map(|r| r.issue_key.as_deref())
        .collect();
    let needs_me_issues = issues
        .iter()
        .filter(|i| {
            let stopped = i.track.stuck.as_deref() == Some("Land stopped");
            (stopped || i.needs_human() || (i.is_humans() && i.is_open() && i.state != "Backlog"))
                && !on_board.contains(i.key.as_str())
        })
        .cloned()
        .collect();


    let agents = agents(db, config, &sessions, &views, &issues, &aliases, &paths)?;
    let archived = db.archived_project_keys()?;
    let visible = |project: Option<&str>, key: Option<&str>| {
        !project.is_some_and(|p| archived.contains(&p.to_uppercase()))
            && !key.and_then(|k| k.split_once('-')).is_some_and(|(p, _)| archived.contains(&p.to_uppercase()))
    };
    let remote: Vec<&Session> = sessions.iter().filter(|s| s.cwd.starts_with("remote:")).collect();
    let remote_work = if archived.is_empty() { SessionWork::new() } else { db.issues_sessions_work_on(&remote.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), now())? };
    let remote_sessions = remote.into_iter().filter(|s| visible(None, remote_work.get(&s.id).and_then(|w| w.0.as_deref()))).cloned().collect();
    let views = views.into_iter().filter(|v| visible(v.project.as_deref(), None)).collect();
    let agents = agents.into_iter().filter(|a| visible(a.project.as_deref(), a.issue_key.as_deref())).collect();
    Ok(Board { repos: views, needs_me_issues, asks: db.open_asks()?, sync: db.sync_statuses()?, remote_sessions, agents, after_land_failed: db.after_land_failed()?, notices: db.notices()?, reviewers_down: db.reviewers_down()?, same_vendor_reviews: db.same_vendor_reviews()? })
}

/// One row per local session: where it runs, and the issue its own events name.
fn agents(
    db: &Db,
    config: &Config,
    sessions: &[Session],
    views: &[RepoView],
    issues: &[IssueRecord],
    aliases: &std::collections::HashMap<String, String>,
    paths: &BoardPaths<'_>,
) -> Result<Vec<AgentRow>> {
    let local: Vec<&Session> = sessions.iter().filter(|s| !s.cwd.starts_with("remote:")).collect();
    let mut named = db.issues_sessions_work_on(&local.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), now())?;
    // An agent whose calls name no session acts under its folder's id (`claude:c:/code/app`), a
    // crew worker always: its hooks report the same agent under its own session id. Where such a
    // session in the folder was seen since the folder's record, it is the agent (its state is the
    // current one) and the record is not another; the record's work is its own when it is the only
    // one there. A record newer than every session there (Codex calls without a thread, after an
    // earlier thread went idle) is the agent at work, and stays.
    let folder_id = |s: &Session| s.id == format!("{}:{}", s.vendor, paths.get(&s.cwd));
    let place = |s: &Session| (s.vendor.clone(), paths.get(&s.cwd).to_string());
    let mut in_folder: std::collections::HashMap<(String, String), Vec<(&str, i64)>> = std::collections::HashMap::new();
    for s in local.iter().filter(|s| !folder_id(s)) {
        in_folder.entry(place(s)).or_default().push((s.id.as_str(), s.last_seen_at));
    }
    let superseded = |s: &Session| folder_id(s) && in_folder.get(&place(s)).is_some_and(|there| there.iter().any(|(_, seen)| *seen >= s.last_seen_at));
    for s in local.iter().filter(|s| superseded(s)) {
        if let (Some([(only, _)]), Some(work)) = (in_folder.get(&place(s)).map(Vec::as_slice), named.get(&s.id).cloned()) {
            let mine = named.entry(only.to_string()).or_default();
            mine.0 = mine.0.take().or(work.0);
            mine.1 = mine.1.take().or(work.1);
        }
    }
    let local: Vec<&Session> = local.iter().copied().filter(|s| !superseded(s)).collect();
    let mut out = Vec::new();
    for s in local {
        let repo = config.repos.iter().zip(views).filter(|(_, v)| paths.contains(&s.cwd, &v.root) || v.rows.iter().any(|r| paths.contains(&s.cwd, &r.worktree))).map(|(r, _)| r).next();
        // The task worktree it runs in: the deepest one holding its folder, a main checkout aside.
        let row = views.iter().flat_map(|v| v.rows.iter()).filter(|r| !r.is_main && paths.contains(&s.cwd, &r.worktree)).max_by_key(|r| r.worktree.len());
        let (from_events, report) = named.get(&s.id).cloned().unwrap_or_default();
        let issue_key = from_events.map(|k| crate::projects::current_key(aliases, &k)).or_else(|| row.and_then(|r| r.issue_key.clone()));
        let issue = issue_key.as_ref().and_then(|k| issues.iter().find(|i| i.key.eq_ignore_ascii_case(k)).cloned());
        let needs_me = s.state == "waiting" || issue.as_ref().is_some_and(|i| i.needs_human());
        out.push(AgentRow {
            session: s.clone(),
            repo: repo.map(|r| r.name.clone()),
            project: repo.and_then(|r| r.project.clone()),
            worktree: row.map(|r| r.worktree.clone()),
            issue_key,
            issue,
            report,
            needs_me,
        });
    }
    Ok(out)
}

/// Per session: the issue its own events name, and its latest report line.
pub type SessionWork = std::collections::HashMap<String, (Option<String>, Option<String>)>;

impl Db {
    /// For each of `sessions`, the issue its own events name and its latest report line. The issue
    /// is the one of its latest claim, start_task or hand-in, or of a report or note newer than that
    /// within `REPORT_NAMES_ISSUE_SECS` of `now`: an agent working from the main checkout names its
    /// issue only in what it does, never in its folder. What a submit or land writes as it goes (its
    /// outcome, and the status lines it logs from the worktree, with a `cwd`) is not the agent's
    /// act: its job runs on after the agent moved on, so it names nothing and is no report.
    pub fn issues_sessions_work_on(&self, sessions: &[&str], now: i64) -> Result<SessionWork> {
        let mut out = SessionWork::new();
        if sessions.is_empty() {
            return Ok(out);
        }
        let wanted: HashSet<&str> = sessions.iter().copied().collect();
        let mut stmt = self.conn.prepare(
            "SELECT actor, ts, type, issue_key, summary, cwd IS NOT NULL FROM event
             WHERE ts >= ?1 AND (type IN ('claimed', 'worktree', 'submit_queued', 'status', 'note', 'handoff')) ORDER BY ts, id",
        )?;
        let rows = stmt.query_map([now - SESSION_WINDOW_SECS], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, bool>(5)?))
        })?;
        for row in rows {
            let (actor, ts, kind, issue, summary, has_cwd) = row?;
            if !wanted.contains(actor.as_str()) {
                continue;
            }
            let entry = out.entry(actor).or_default();
            let strong = matches!(kind.as_str(), "claimed" | "worktree" | "submit_queued");
            // A pipeline step's line, logged from the worktree it works in; the agent's own
            // reports and notes name their issue without one.
            let pipeline = !strong && has_cwd && issue.is_some();
            if pipeline {
                continue;
            }
            if kind == "status" {
                entry.1 = summary.or(entry.1.take());
            }
            if let Some(key) = issue.filter(|_| strong || ts >= now - REPORT_NAMES_ISSUE_SECS) {
                entry.0 = Some(key.to_uppercase());
            }
        }
        Ok(out)
    }
}

/// Branches no worktree has checked out. A repo whose branches cannot be listed shows none rather
/// than failing the whole board.
fn loose_branches(
    repo: &RepoConfig,
    worktrees: &[git::Worktree],
    branches: &[git::BranchRef],
    issues: &[IssueRecord],
    prs: &[PrRecord],
    aliases: &std::collections::HashMap<String, String>,
    slug: Option<&str>,
) -> Vec<BranchRow> {
    let checked_out: HashSet<&str> = worktrees.iter().filter_map(|w| w.branch.as_deref()).collect();
    branches
        .iter()
        .filter(|b| b.name != repo.integration_branch && !checked_out.contains(b.name.as_str()))
        .cloned()
        .map(|b| {
            let (vendor, issue_key) = git::parse_branch(&b.name);
            let issue_key = issue_key.map(|k| crate::projects::current_key(aliases, &k));
            let issue = issue_key.as_ref().and_then(|k| issues.iter().find(|i| &i.key == k).cloned());
            let pr = pr_for(prs, slug, &b.name);
            BranchRow {
                name: b.name,
                vendor,
                issue_key,
                ahead: b.ahead,
                behind: b.behind,
                last_commit_subject: b.last_commit_subject,
                last_commit_at: b.last_commit_at,
                issue,
                pr,
            }
        })
        .collect()
}

/// `prs` is newest first. Without a known remote, the branch name alone decides.
fn pr_for(prs: &[PrRecord], slug: Option<&str>, branch: &str) -> Option<PrRecord> {
    let matching: Vec<&PrRecord> = prs
        .iter()
        .filter(|p| p.branch == branch && slug.is_none_or(|s| p.repo.eq_ignore_ascii_case(s)))
        .collect();
    matching
        .iter()
        .find(|p| p.state == "OPEN")
        .or(matching.first())
        .map(|p| (*p).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_snapshots_match_short_paths_without_confusing_nested_worktrees_or_siblings() {
        use crate::test_repo::git as sh;
        let dir = crate::paths::unique_temp("nitely-snapshot-paths", "");
        let root = dir.join("app");
        crate::test_repo::init(&root, &[("a.txt", "a")]);
        let wt = root.join("tasks/one");
        sh(&root, &["worktree", "add", "-q", "-b", "claude/app-1-work", &wt.to_string_lossy(), "main"]);
        let child = wt.join("src");
        let sibling = root.join("tasks/one-other");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let mut db = Db::open(&dir.join("t.db")).unwrap();
        for (id, path) in [("claude:child", &child), ("codex:sibling", &sibling)] {
            db.record(&crate::db::NewEvent {
                session_id: id.into(), vendor: id.split(':').next().unwrap().into(),
                cwd: crate::paths::short_path(&path.to_string_lossy()),
                kind: "tool".into(), summary: None, state: "working".into(),
            }).unwrap();
        }
        let config = Config {
            repos: vec![RepoConfig { name: "app".into(), root: crate::paths::short_path(&root.to_string_lossy()), integration_branch: "main".into(), project: Some("APP".into()) }],
            ..Default::default()
        };
        let cache = GitCache::new();
        for _ in 0..2 {
            let board = snapshot_cached(&config, &db, &cache).unwrap();
            let rows = &board.repos[0].rows;
            assert_eq!(rows.iter().find(|r| !r.is_main).unwrap().session.as_ref().unwrap().id, "claude:child");
            assert_eq!(rows.iter().find(|r| r.is_main).unwrap().session.as_ref().unwrap().id, "codex:sibling");
            let child = board.agents.iter().find(|a| a.session.id == "claude:child").unwrap();
            assert_eq!(child.project.as_deref(), Some("APP"));
            assert_eq!(child.issue_key.as_deref(), Some("APP-1"));
            assert_eq!(crate::paths::normalize(child.worktree.as_ref().unwrap()), crate::paths::normalize(&wt.to_string_lossy()));
            assert!(board.agents.iter().find(|a| a.session.id == "codex:sibling").unwrap().worktree.is_none());
        }
        drop(db);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// NIT-570: a stalled-rounds notice reaches the Inbox, the newest of its issue, until dismissed.
    #[test]
    fn a_stalled_rounds_notice_shows_until_the_person_dismisses_it() {
        let dir = crate::paths::unique_temp("nitely-notices", "");
        let mut db = Db::open(&dir.join("t.db")).unwrap();
        db.create_project("APP", "App").unwrap();
        let actor = crate::issues::Actor::Agent("claude:test".into());
        let new = crate::issues::NewIssue { project: "APP".into(), title: "Rows".into(), kind: "bug".into(), body: "b".into(), evidence: "e".into(), source: "human".into(), ..Default::default() };
        let key = db.create_issue(&new, &actor).unwrap().key;
        db.add_note(&key, "An ordinary note", "note", &actor).unwrap();
        assert!(db.notices().unwrap().is_empty(), "a note is no notice");
        db.add_note(&key, &crate::submit_rules::stalled_notice(&key, "5 review rounds in a row asked for changes"), "note", &actor).unwrap();
        db.add_note(&key, &crate::submit_rules::stalled_notice(&key, "6 review rounds in a row asked for changes"), "note", &actor).unwrap();
        let shown = db.notices().unwrap();
        assert_eq!(shown.len(), 1, "the newest of the issue: {shown:?}");
        assert!(shown[0].summary.contains("6 review rounds") && shown[0].issue_key.as_deref() == Some(key.as_str()));
        db.dismiss_notice(shown[0].id).unwrap();
        assert!(db.notices().unwrap().is_empty(), "dismissed: an older one of the same issue does not come back");
        drop(db);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// What the reread test below decides, with the clock given (NIT-537).
    #[test]
    fn a_listing_and_a_count_stand_only_while_nothing_moved_and_they_are_fresh() {
        let at = Instant::now();
        assert!(reuse_listing(7, at, 7, at + REPO_FRESH / 2));
        assert!(!reuse_listing(7, at, 8, at), "refs or worktrees moved");
        assert!(!reuse_listing(7, at, 7, at + REPO_FRESH), "too old");
        let c = Counted { fingerprint: Some(1), head: "abc".into(), at, dirty: Some(0), state: None, integration: 0 };
        let fresh = Duration::from_secs(10);
        assert!(reuse_count(&c, Some(1), "abc", at + Duration::from_secs(9), fresh));
        assert!(!reuse_count(&c, None, "abc", at, fresh), "a worktree whose HEAD and index cannot be read is counted again");
        assert!(!reuse_count(&c, Some(2), "abc", at, fresh), "its HEAD or index moved");
        assert!(!reuse_count(&c, Some(1), "def", at, fresh), "a branch moved under it");
        assert!(!reuse_count(&Counted { dirty: None, ..c.clone() }, Some(1), "abc", at, fresh), "never counted");
        assert!(!reuse_count(&c, Some(1), "abc", at + fresh, fresh), "too old");
    }

    #[test]
    fn each_session_works_on_the_issue_its_own_events_name() {
        let dir = crate::paths::unique_temp("nitely-agents", "");
        let db = Db::open(&dir.join("t.db")).unwrap();
        let now = 1_800_000_000;
        let event = |ts: i64, actor: &str, kind: &str, issue: Option<&str>, summary: &str| {
            db.conn.execute("INSERT INTO event (ts, actor, type, issue_key, summary) VALUES (?1, ?2, ?3, ?4, ?5)", rusqlite::params![ts, actor, kind, issue, summary]).unwrap();
        };
        // Three sessions in one folder, each on its own issue.
        event(now - 3600, "claude:a", "claimed", Some("APP-1"), "Took the issue");
        event(now - 600, "claude:a", "status", Some("APP-1"), "Writing the export");
        event(now - 300, "claude:a", "status", None, "Running the tests");
        // Started one long ago, then reports on another now: the newer names it.
        event(now - 7200, "claude:b", "worktree", Some("APP-2"), "Started claude/app-2-x from main");
        event(now - 120, "claude:b", "note", Some("APP-3"), "Picked up APP-3 too");
        // Only a report from hours ago: it names nothing any more.
        event(now - 7200, "claude:c", "status", Some("APP-4"), "Looking around");
        // Another session's claim is not this one's.
        event(now - 60, "claude:d", "claimed", Some("APP-5"), "Took the issue");
        // Handed in APP-6, moved on to APP-7; the hand-in's outcome arrives later under its id.
        event(now - 900, "claude:e", "submit_queued", Some("APP-6"), "Handed in as job 3");
        event(now - 600, "claude:e", "claimed", Some("APP-7"), "Took the issue");
        event(now - 30, "claude:e", "submit", Some("APP-6"), "Review passed; ready to land");
        // And its job's status line, logged from the worktree as `log_event` does.
        db.conn.execute("INSERT INTO event (ts, actor, cwd, type, issue_key, summary) VALUES (?1, 'claude:e', 'C:/code/wt/app-6', 'status', 'APP-6', 'Reviewed alone, not in a batch')", [now - 20]).unwrap();
        let named = db.issues_sessions_work_on(&["claude:a", "claude:b", "claude:c", "claude:e"], now).unwrap();
        assert_eq!(named["claude:e"].0.as_deref(), Some("APP-7"), "a submit's outcome and its job's lines are not where the agent is");
        assert_eq!(named["claude:a"], (Some("APP-1".to_string()), Some("Running the tests".to_string())));
        assert_eq!(named["claude:b"].0.as_deref(), Some("APP-3"));
        assert_eq!(named["claude:c"].0, None);
        assert!(!named.contains_key("claude:d"));
        drop(db);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn par_map_keeps_order_and_runs_everything() {
        let items: Vec<u32> = (0..50).collect();
        let out = par_map(&items, |n| {
            std::thread::sleep(Duration::from_millis(u64::from(50 - n) % 7));
            n * 2
        });
        assert_eq!(out, items.iter().map(|n| n * 2).collect::<Vec<_>>());
        assert!(par_map(&Vec::<u32>::new(), |n| *n).is_empty());
    }
}
