//! `nitely threads`: issues linked to their T3 Code threads, and what those threads are told
//! (docs/host-threads.md).

use anyhow::{bail, Context, Result};
use nitely_core::host_threads::{self, Host, Mode, Place, T3};
use nitely_core::{Config, Db};

#[derive(clap::Subcommand)]
pub enum Command {
    /// The links and what is still owed, as JSON.
    List {
        issue: Option<String>,
        /// Settled deliveries and closed issues too.
        #[arg(long)]
        all: bool,
    },
    /// Link an issue to a thread; by default the one this shell runs in.
    Link {
        issue: String,
        #[arg(long)]
        thread: Option<String>,
        /// The agent session that owns it; by default this shell's, else the issue's holder.
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        url: Option<String>,
    },
    /// Remove a link.
    Unlink {
        issue: String,
        #[arg(long)]
        thread: Option<String>,
    },
    /// Stop telling a delivery.
    Dismiss { id: i64 },
    /// Say nothing about a delivery for a while.
    Snooze { id: i64, minutes: i64 },
    /// Try a handed-off delivery once more, where messages to threads are allowed.
    Retry { id: i64 },
    /// One round now, as the app runs every minute. It writes to a thread only when config.json
    /// has "thread_delivery": "send".
    Tick,
}

fn place(thread: Option<String>) -> Result<Place> {
    match thread {
        Some(thread) => Ok(Place { environment: T3::find().context("T3 Code is not installed on this machine")?.environment().to_string(), thread }),
        None => host_threads::here().context("this shell is not in a T3 Code thread; pass --thread"),
    }
}

/// The agent session this shell belongs to.
fn shell_session() -> Option<String> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    var("CLAUDE_CODE_SESSION_ID").map(|s| format!("claude:{s}")).or_else(|| var("CODEX_THREAD_ID").map(|s| format!("codex:{s}")))
}

pub fn run(command: Command) -> Result<()> {
    let db = Db::open_default()?;
    let done = serde_json::json!({ "ok": true });
    match command {
        Command::List { issue, all } => crate::print_json(&serde_json::json!({ "links": db.thread_links(issue.as_deref(), all)?, "events": db.thread_deliveries(issue.as_deref(), all)? })),
        Command::Link { issue, thread, session, url } => {
            let found = db.issue(&issue)?.with_context(|| format!("no issue {issue}"))?;
            // Another thread's owner is not this shell's agent.
            let own = if thread.is_none() { shell_session() } else { None };
            let Some(session) = session.or(own).or(found.claimed_by) else { bail!("nobody holds {issue}: pass --session, e.g. codex:<its session id>") };
            crate::print_json(&db.link_thread(&found.key, &place(thread)?, &session, url.as_deref(), true)?)
        }
        Command::Unlink { issue, thread } => crate::print_json(&serde_json::json!({ "unlinked": db.unlink_thread(&issue, &place(thread)?)? })),
        Command::Dismiss { id } => db.dismiss_delivery(id).and_then(|_| crate::print_json(&done)),
        Command::Snooze { id, minutes } => db.snooze_delivery(id, minutes).and_then(|_| crate::print_json(&done)),
        Command::Retry { id } => host_threads::retry(&Config::load_read_only()?, &db, id).and_then(|_| crate::print_json(&done)),
        Command::Tick => {
            let host = T3::find().context("T3 Code is not installed on this machine")?;
            let send = Config::load_read_only()?.thread_delivery == Some(Mode::Send);
            crate::print_json(&host_threads::tick(&db, &host, send, nitely_core::db::now())?)
        }
    }
}
