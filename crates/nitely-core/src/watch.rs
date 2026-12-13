//! Tells the app when something it shows changed, so views update the moment an agent acts
//! instead of on the next poll. Two cheap checks, run often:
//! - SQLite's `data_version`, which moves whenever another connection commits (a hook, the MCP
//!   server, the CLI, a sync);
//! - the modification times of each watched repo's refs, HEADs and worktree list, and of the config
//!   file (a branch moved, a commit landed, a worktree came or went, a repo was added).
//!
//! The index is left out on purpose: reading a worktree's status can rewrite it, which would make
//! every refresh trigger the next. Uncommitted edits are picked up by the app's slow fallback poll.

use anyhow::Result;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crate::config::Config;
use crate::db::Db;
use crate::paths;

pub struct Watcher {
    db: Db,
    data_version: i64,
    files: u64,
    next_scan: Instant,
}

impl Watcher {
    pub fn new() -> Result<Watcher> {
        let db = Db::open_default()?;
        let data_version = db.data_version()?;
        let (files, next_scan) = scan_files();
        Ok(Watcher { db, data_version, files, next_scan })
    }

    /// Always check the database. Space out expensive filesystem scans independently
    /// so an idle window watching many worktrees does not keep a core busy.
    pub fn changed(&mut self) -> Result<bool> {
        let version = self.db.data_version()?;
        let changed = version != self.data_version;
        self.data_version = version;
        if Instant::now() < self.next_scan {
            return Ok(changed);
        }
        let before = self.files;
        (self.files, self.next_scan) = scan_files();
        Ok(changed || self.files != before)
    }
}

/// Aim for about 1% of a core between polls, with at most three seconds of backoff
/// even when a filesystem is slow. A small repo still gets checked on every tick.
fn scan_files() -> (u64, Instant) {
    let start = Instant::now();
    let files = files_fingerprint();
    let delay = start.elapsed().saturating_mul(100).min(Duration::from_secs(3));
    (files, Instant::now() + delay)
}

impl Db {
    /// Moves whenever another connection commits to the database.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.conn.pragma_query_value(None, "data_version", |r| r.get(0))?)
    }
}

/// What moves when the config file or `config`'s repos' refs, HEADs or worktree lists change.
/// Reads file times only, so it is safe where nothing may be written (`nitely ui`).
pub fn repos_fingerprint(config: &Config) -> u64 {
    let mut h = DefaultHasher::new();
    stamp(&paths::config_path(), &mut h);
    for repo in &config.repos {
        stamp_repo(Path::new(&repo.root), &mut h);
    }
    h.finish()
}

/// `repos_fingerprint` for one repo: what moves when its refs, HEADs or worktree list change.
pub fn repo_fingerprint(root: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    stamp_repo(root, &mut h);
    h.finish()
}

fn files_fingerprint() -> u64 {
    match Config::load() {
        Ok(config) => repos_fingerprint(&config),
        Err(_) => repos_fingerprint(&Config::default()),
    }
}

/// What moves when branches, commits or worktrees change, for a repo's main checkout.
fn stamp_repo(root: &Path, h: &mut DefaultHasher) {
    let git = root.join(".git");
    for name in ["HEAD", "packed-refs", "worktrees", "refs"] {
        stamp(&git.join(name), h);
    }
    stamp_refs(&git.join("refs"), 4, h);
    for (path, _) in entries(&git.join("worktrees")) {
        stamp(&path.join("HEAD"), h);
    }
}

/// read_dir order is unspecified. An unchanged set of refs or worktrees must
/// contribute to the hash in the same order on every scan.
fn entries(dir: &Path) -> Vec<(std::path::PathBuf, std::fs::DirEntry)> {
    let Ok(list) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut entries: Vec<_> = list.flatten().map(|e| (e.path(), e)).collect();
    entries.sort_unstable_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
    entries
}

/// A rename can replace a ref without changing its file timestamp. Keep the
/// parent timestamp too. Windows directory listings can have stale metadata for
/// subdirectories, so query those directly, keeping the fast path for loose refs.
fn stamp_refs(dir: &Path, depth: usize, h: &mut DefaultHasher) {
    for (path, e) in entries(dir) {
        let meta = match e.metadata() {
            Ok(m) if !(m.is_symlink() || cfg!(windows) && m.is_dir()) => Some(m),
            _ => std::fs::metadata(&path).ok(),
        };
        stamp_meta(&path, meta.as_ref(), h);
        if depth > 1 && meta.is_some_and(|m| m.is_dir()) {
            stamp_refs(&path, depth - 1, h);
        }
    }
}

fn stamp(path: &Path, h: &mut DefaultHasher) {
    stamp_meta(path, std::fs::metadata(path).ok().as_ref(), h);
}

fn stamp_meta(path: &Path, meta: Option<&std::fs::Metadata>, h: &mut DefaultHasher) {
    path.hash(h);
    let modified = meta.and_then(|m| m.modified().ok());
    modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).hash(h);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_version_moves_on_another_connections_commit() {
        let path = crate::paths::unique_temp("nitely-watch", ".db");
        let watcher_db = Db::open(&path).unwrap();
        let data_version = watcher_db.data_version().unwrap();
        let mut watcher = Watcher { db: watcher_db, data_version, files: 0, next_scan: Instant::now() + Duration::from_secs(60) };
        assert!(!watcher.changed().unwrap());
        Db::open(&path).unwrap().create_project("NIT", "Nitely").unwrap();
        assert!(watcher.changed().unwrap(), "a database commit does not wait for a repo scan");
        assert!(!watcher.changed().unwrap(), "one commit wakes the board only once");
        drop(watcher);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn opening_the_database_is_not_a_change() {
        let path = crate::paths::unique_temp("nitely-watch-open", ".db");
        let watcher_db = Db::open(&path).unwrap();
        let before = watcher_db.data_version().unwrap();
        for _ in 0..3 {
            let other = Db::open(&path).unwrap();
            other.projects().unwrap();
        }
        assert_eq!(watcher_db.data_version().unwrap(), before, "every app command opens the database; that must not wake the watcher");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn ref_changes_change_the_fingerprint() {
        let repo = crate::paths::unique_temp("nitely-watch-repo", "");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            crate::playbook::run_git(std::process::Command::new("git").arg("-C").arg(&repo).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args)).unwrap()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let a = repo_fingerprint(&repo);
        git(&["branch", "claude/nit-2-x"]);
        let b = repo_fingerprint(&repo);
        assert_ne!(b, a, "a new branch is seen");
        assert_eq!(b, repo_fingerprint(&repo), "an idle repo stays quiet");
        // Advancing a file within an existing directory need not change its parent's mtime.
        let file = std::fs::File::options().write(true).open(repo.join(".git/refs/heads/claude/nit-2-x")).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
        drop(file);
        assert_ne!(repo_fingerprint(&repo), b, "a moved nested ref is seen");
        let moved = repo_fingerprint(&repo);
        git(&["branch", "-D", "claude/nit-2-x"]);
        assert_ne!(repo_fingerprint(&repo), moved, "a deleted ref is seen");
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn replacing_a_ref_with_its_original_timestamp_is_seen() {
        let repo = crate::paths::unique_temp("nitely-watch-replace", "");
        let heads = repo.join(".git/refs/heads");
        std::fs::create_dir_all(&heads).unwrap();
        let branch = heads.join("topic");
        let replacement = repo.join("replacement");
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for (path, id) in [(&branch, "1"), (&replacement, "2")] {
            std::fs::write(path, id.repeat(40)).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
        }
        // Put the directory clock in the past so the rename is observable even
        // on a filesystem where both operations fall within one clock tick.
        let mut options = std::fs::File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x100).custom_flags(0x02000000); // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
        }
        options.read(true).open(&heads).unwrap().set_modified(old).unwrap();
        let before = repo_fingerprint(&repo);
        std::fs::rename(replacement, branch).unwrap();
        assert_ne!(repo_fingerprint(&repo), before);
        std::fs::remove_dir_all(&repo).ok();
    }
}
