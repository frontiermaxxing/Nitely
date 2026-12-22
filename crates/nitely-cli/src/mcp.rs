//! `nitely mcp`: a Model Context Protocol server on stdio (newline-delimited JSON-RPC 2.0).
//! This is how agents work with Nitely: take the next issue, report progress, leave notes, file
//! what they find, and ask the human. Every call acts as an agent, never as the human, so it can
//! not approve or answer.
//!
//! Each tool call runs on a thread of its own and is answered when it ends, so a long one (a lane
//! run, a land) never holds up the agent's next calls; a call the client cancels is not answered;
//! and no call waits past `wait_cap`, below the clients' own timeouts (NIT-308). The calls that can
//! run longer (a land, a lane run, `submit` with wait) run in a process of their own, which goes on
//! when the server or its client is gone.

use anyhow::{anyhow, bail, Context, Result};
use nitely_core::db::NewEvent;
use nitely_core::issues::{branch_name, BatchItem, KINDS, OWNERS, SOURCES, STATES};
use nitely_core::playbook::{self, Playbook};
use nitely_core::{paths, resolve_project, Actor, Config, Db, NewIssue};
use nitely_crew::triage::TriageDb;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Clone)]
pub(crate) struct Server {
    vendor: String,
    cwd: String,
    /// The executable this server started from, and how that file looked then. When `nitely
    /// install` puts a new build there, tool calls go to it (see `forward`).
    exe: Option<(PathBuf, (u64, SystemTime))>,
    /// Set for an agent on another machine, reaching this one through `nitely serve`.
    remote: Option<Remote>,
}

/// An agent on another machine: the name of its token, and the project it works in by default.
#[derive(Clone)]
pub(crate) struct Remote {
    pub name: String,
    pub project: Option<String>,
}

/// Tools that work in a repo on this machine, so not for an agent elsewhere.
const LOCAL_ONLY: &[&str] = &["start_task", "run_gate", "run", "submit", "submit_status", "land", "widen", "triage", "get_triage", "quick_start", "quick_land", "link_thread", "thread_events"];

impl Server {
    pub(crate) fn remote(name: &str, project: Option<String>) -> Server {
        Server { vendor: "agent".into(), cwd: String::new(), exe: None, remote: Some(Remote { name: name.into(), project }) }
    }

    /// One id per agent per directory, e.g. `claude:c:/code/nitely-worktrees/nit-3`; an
    /// agent on another machine is `claude@mac`, after its token.
    fn agent(&self) -> String {
        match &self.remote {
            Some(r) => format!("{}@{}", self.vendor, r.name),
            None => format!("{}:{}", self.vendor, paths::normalize(&self.cwd)),
        }
    }

    /// Where the session records say the agent works.
    fn place(&self) -> String {
        match &self.remote {
            Some(r) => format!("remote:{}", r.name),
            None => self.cwd.clone(),
        }
    }

    /// Who a call acts as: its session (see `session` and `claude_session`), so a claim, a note or
    /// a move names the agent that made it, not every session in its folder (NIT-194). A crew
    /// worker keeps its folder's id: the supervisor knows it by that id, and its worktree is its own.
    fn actor_for(&self, session: &str) -> Actor {
        if crew_worker() {
            return Actor::Agent(self.agent());
        }
        Actor::Agent(session.to_string())
    }

    /// The Claude Code session making a call: the one whose PreToolUse hook noted the call's tool
    /// use id (`_meta["claudecode/toolUseId"]`); without that (hooks not set up for it yet), the
    /// session Claude Code named when it started this server (`named`, its
    /// `CLAUDE_CODE_SESSION_ID`), while that session is still open: a `/clear` starts another.
    fn claude_session(&self, params: &Value, db: &Db, named: Option<&str>) -> Option<String> {
        // A crew worker's reports go under its folder's id too, where the supervisor reads them.
        if self.vendor != "claude" || self.remote.is_some() || crew_worker() {
            return None;
        }
        let call = params.pointer("/_meta/claudecode~1toolUseId").and_then(Value::as_str).filter(|c| !c.is_empty());
        if let Some(session) = call.and_then(|c| db.session_of_tool_call(c).ok().flatten()) {
            return Some(session);
        }
        let named = format!("claude:{}", named.filter(|s| !s.is_empty())?);
        db.session(&named).ok().flatten().filter(|s| s.state != "ended").map(|s| s.id)
    }

    /// The session a tool call's report or ask counts toward. Codex names its thread on every
    /// call (`_meta.threadId`), the same id its turn-end hook reports, so each thread is a session
    /// of its own even when several work in one folder (NIT-36). Otherwise the agent id.
    fn session(&self, params: &Value) -> String {
        let meta = params.get("_meta");
        let thread = meta
            .and_then(|m| m.get("threadId"))
            .or_else(|| meta.and_then(|m| m.pointer("/x-codex-turn-metadata/thread_id")))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty());
        match thread {
            Some(t) if self.vendor == "codex" && self.remote.is_none() => format!("codex:{t}"),
            _ => self.agent(),
        }
    }
}

/// Whether this server serves a crew worker: the supervisor sets `NITELY_CREW` in its worker's MCP
/// configuration (crew.rs), and knows the worker by its folder's id.
fn crew_worker() -> bool {
    std::env::var_os("NITELY_CREW").is_some()
}

/// The longest one call waits in this server before it answers that it is still waiting: below
/// the timeout the client gives a call, so no call outlives the client that made it. The client
/// says who it is when it connects (`initialize`), which sets this. `NITELY_MCP_WAIT_CAP`
/// (seconds) sets it, for tests.
fn wait_cap() -> Duration {
    let secs = std::env::var("NITELY_MCP_WAIT_CAP").ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| CLIENT_WAIT.load(std::sync::atomic::Ordering::Relaxed));
    Duration::from_secs(secs)
}

/// The wait cap for the client this server answers, in seconds (`cap_for`).
static CLIENT_WAIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(300);

/// Sets the wait cap for the client `vendor` this process answers: from `initialize`, or from the
/// vendor a forwarded or detached call carries, since those never see `initialize`.
fn for_client(vendor: &str) {
    CLIENT_WAIT.store(cap_for(vendor), std::sync::atomic::Ordering::Relaxed);
}

/// The wait cap for a client (NIT-314): Claude Code gives a call 30 minutes without a word, so it
/// gets the 10 minutes the tools promise (NIT-697); Codex gives one 60 seconds by default, and
/// other clients are not known to give more.
fn cap_for(vendor: &str) -> u64 {
    if vendor == "claude" { 600 } else { 50 }
}

/// A lock that another thread's panic does not poison for the rest.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Tool calls running in this process.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Counts as work in flight while it lives.
struct Busy;

impl Busy {
    fn start() -> Busy {
        IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits until no call is in flight: the client closed its end, and what it asked last (a wait on
/// a run, a call forwarded to a newer build) still ends and answers before the process exits.
fn finish_in_flight() {
    while IN_FLIGHT.load(Ordering::SeqCst) > 0 {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Writes one message as a whole line: replies from several threads never interleave.
fn send(out: &Mutex<std::io::Stdout>, message: &Value) {
    let mut out = lock(out);
    writeln!(out, "{message}").ok();
    out.flush().ok();
}

/// How long `run_status` waits, in seconds: what it was asked, at most ten minutes and at most the
/// client's wait cap.
fn status_wait(asked: Option<u64>, cap: Duration) -> u64 {
    asked.unwrap_or(0).min(600).min(cap.as_secs())
}

/// Tool calls still running, and those of them the client cancelled: a cancelled one is not
/// answered. A call is forgotten when it ends, so an id the client uses again is a new call, and a
/// cancel for an id not running marks nothing. One lock for both, so a call cannot end between
/// the check and the mark (NIT-536: the bookkeeping, tested without a server).
#[derive(Default)]
struct Calls {
    running: HashSet<String>,
    cancelled: HashSet<String>,
}

impl Calls {
    fn start(&mut self, id: &str) {
        self.running.insert(id.to_string());
    }
    fn cancel(&mut self, id: &str) {
        if self.running.contains(id) {
            self.cancelled.insert(id.to_string());
        }
    }
    /// Whether the call that ended is answered.
    fn end(&mut self, id: &str) -> bool {
        self.running.remove(id);
        !self.cancelled.remove(id)
    }
}

pub fn serve() -> Result<()> {
    let exe = std::env::current_exe().ok().and_then(|p| nitely_core::install::stamp(&p).map(|s| (p, s)));
    let server = Mutex::new(Server { vendor: "agent".into(), cwd: std::env::current_dir()?.to_string_lossy().into_owned(), exe, remote: None });
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let calls: Arc<Mutex<Calls>> = Arc::default();
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => msg,
            Err(e) => {
                send(&out, &error_response(Value::Null, -32700, &format!("parse error: {e}")));
                continue;
            }
        };
        match (msg.get("method").and_then(Value::as_str).unwrap_or(""), msg.get("id")) {
            ("notifications/cancelled", _) => {
                if let Some(id) = msg.pointer("/params/requestId").map(Value::to_string) {
                    lock(&calls).cancel(&id);
                }
            }
            // A tool call runs on its own thread: a long one holds up nothing after it.
            ("tools/call", Some(id)) => {
                let (mut server, out, calls, id) = (lock(&server).clone(), Arc::clone(&out), Arc::clone(&calls), id.to_string());
                lock(&calls).start(&id);
                let busy = Busy::start();
                std::thread::spawn(move || {
                    let _busy = busy;
                    let reply = handle(&mut server, &msg);
                    if lock(&calls).end(&id) {
                        if let Some(reply) = reply {
                            send(&out, &reply);
                        }
                    }
                });
            }
            // The rest (initialize, tools/list, ping) is quick, and initialize sets who calls.
            _ => {
                let reply = handle(&mut lock(&server), &msg);
                if let Some(reply) = reply {
                    send(&out, &reply);
                }
            }
        }
    }
    finish_in_flight();
    Ok(())
}

/// Runs this tool call in a process of its own (`nitely mcp-detached`), acting for `session`, and
/// waits for it up to `wait_cap`. That process outlives this server and its client, so a land the
/// agent stops waiting on, or whose session ends, still finishes. Past the cap, answers with what
/// `pending` says, given the log the process writes and what it has said so far (`{queued}`, a
/// lane run's id once it is queued).
fn run_apart(server: &Server, session: &str, params: &Value, pending: impl FnOnce(&std::path::Path, Option<Value>) -> Result<Value>) -> Result<Value> {
    let jobs = paths::data_dir().join("jobs");
    std::fs::create_dir_all(&jobs)?;
    sweep_apart(&jobs);
    let name = params.get("name").and_then(Value::as_str).unwrap_or("call");
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let stem = format!("mcp-{name}-{}-{stamp}", std::process::id());
    let (out, log) = (jobs.join(format!("{stem}.json")), jobs.join(format!("{stem}.log")));
    let file = std::fs::File::create(&log).with_context(|| format!("creating {}", log.display()))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("mcp-detached").stdin(Stdio::piped()).stdout(Stdio::from(file.try_clone()?)).stderr(Stdio::from(file));
    if std::path::Path::new(&server.cwd).is_dir() {
        cmd.current_dir(&server.cwd);
    }
    let mut child = nitely_core::submit_job::spawn_detached(&mut cmd).context("starting nitely mcp-detached")?;
    let request = json!({ "vendor": server.vendor, "cwd": server.cwd, "params": params, "session": session, "out": out.to_string_lossy() });
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{request}")?;
    }
    let (tx, rx) = mpsc::channel();
    // Reaped when it ends, however long after this call answered.
    std::thread::spawn(move || {
        tx.send(child.wait()).ok();
    });
    let said = || std::fs::read(&out).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    match rx.recv_timeout(wait_cap()) {
        Err(mpsc::RecvTimeoutError::Timeout) => pending(&log, said()),
        _ => {
            let answer = said().filter(|a| a.get("ok").is_some() || a.get("error").is_some());
            let answer = answer.with_context(|| format!("the call's process ended without an answer; its log: {}", log.display()))?;
            std::fs::remove_file(&out).ok();
            std::fs::remove_file(&log).ok();
            match answer.get("error").and_then(Value::as_str) {
                Some(e) => bail!("{e}"),
                None => Ok(answer.get("ok").cloned().unwrap_or(Value::Null)),
            }
        }
    }
}

/// How long a past-cap call's answer and log stay in `jobs/` for whoever wants to read them.
const APART_KEPT_SECS: u64 = 24 * 60 * 60;

/// Removes the answers and logs of calls that ran past the cap, once they are a day old: nobody
/// waited for those when they ended, so nothing else removes them.
fn sweep_apart(jobs: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(jobs) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > APART_KEPT_SECS);
        if name.starts_with("mcp-") && (name.ends_with(".json") || name.ends_with(".log")) && old {
            std::fs::remove_file(e.path()).ok();
        }
    }
}

/// In the process `run_apart` started: where its answer goes, and so where a lane run's id goes
/// once it is queued, for the server's answer past the cap.
static ANSWER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// `nitely mcp-detached`: the process `run_apart` starts. Runs the call here, as the session the
/// server resolved, and writes {ok} or {error} to `out`.
pub fn run_detached() -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let request: Value = serde_json::from_str(&input).context("mcp-detached takes {vendor, cwd, params, session, out} on stdin")?;
    let server = Server { vendor: str_arg(&request, "vendor").unwrap_or("agent").to_string(), cwd: req(&request, "cwd")?.to_string(), exe: None, remote: None };
    for_client(&server.vendor);
    let params = request.get("params").cloned().unwrap_or(json!({}));
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    ANSWER.set(PathBuf::from(req(&request, "out")?)).ok();
    let answer = match run_tool_as(&server, name, &args, &params, Some(req(&request, "session")?)) {
        Ok(v) => json!({ "ok": v }),
        // Older than the database: the newer build being installed answers instead (NIT-314).
        Err(e) if crate::newer::is_newer_database(&e) => {
            if crate::newer::hand_over_with_input(&input) {
                return Ok(());
            }
            json!({ "error": crate::newer::older_build(&e) })
        }
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    println!("{answer}");
    write_whole(std::path::Path::new(req(&request, "out")?), &serde_json::to_vec(&answer)?)?;
    Ok(())
}

/// Writes `path` whole: a new file renamed over it, so whoever reads it meanwhile sees the old
/// content or the new, never half of it.
fn write_whole(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, path)
}

pub(crate) fn handle(server: &mut Server, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    // Notifications (no id) get no response.
    let id = id?;
    let result = match method {
        "initialize" => Ok(initialize(server, &params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools_for(server) })),
        // A remote session runs here, in this build: its server is restarted to update.
        "tools/call" => Ok(if server.remote.is_some() { None } else { forward(server, &params) }.unwrap_or_else(|| call_tool(server, &params))),
        _ => return Some(error_response(id, -32601, &format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err::<Value, anyhow::Error>(e) => error_response(id, -32603, &format!("{e:#}")),
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(server: &mut Server, params: &Value) -> Value {
    let client = params.pointer("/clientInfo/name").and_then(Value::as_str).unwrap_or("").to_lowercase();
    server.vendor = if client.contains("claude") {
        "claude"
    } else if client.contains("cursor") {
        "cursor"
    } else if client.contains("codex") {
        "codex"
    } else {
        "agent"
    }
    .into();
    for_client(&server.vendor);
    let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
    let version = if SUPPORTED_VERSIONS.contains(&requested) { requested } else { SUPPORTED_VERSIONS[0] };
    // The repo's own instructions when Nitely watches it, else where to find a project's.
    let instructions = match &server.remote {
        Some(r) => remote_instructions(r),
        None => Config::load()
            .ok()
            .and_then(|c| nitely_core::instructions::for_dir(&c, &server.cwd))
            .unwrap_or_else(|| nitely_core::instructions::ANY_PROJECT.to_string()),
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "nitely", "version": env!("CARGO_PKG_VERSION") },
        "instructions": instructions
    })
}

/// What an agent on another machine is told: it reaches the backlog, not the repo flow.
fn remote_instructions(r: &Remote) -> String {
    let project = r.project.as_deref().map(|p| format!(" Its default project is {p}.")).unwrap_or_default();
    format!(
        "This is Nitely's backlog, reached over the local network as `{name}`.{project} Read the project's brief with \
`get_project` first, use `next_task` to claim work, `report` what you are doing, `file_issue` what you find (it refuses likely duplicates), `note` with handoff: true \
before you stop, and `ask` when only the human can decide. Starting worktrees, the gate, submit and land run on the \
machine that holds the repo, so they are not available here: do the work in your own checkout and say in your \
handoff note what branch it is on. Link every issue and ask you name with the `url` the tools return. Never set Approved: \
only the human approves.",
        name = r.name
    )
}

/// Tools that make a branch or worktree, check a change or land it: a managed project's flow, which
/// a Tracking project uses only where its own instructions ask for it.
const MANAGED: &[&str] = &["start_task", "quick_start", "quick_land", "widen", "run_gate", "run", "submit", "land", "goal_branch", "checkpoint", "request_acceptance"];
const ONLY_WHEN_ASKED: &str = "Not part of this project's workflow: it is in Tracking mode, where Nitely is the board only. Call it only when the project's own instructions, your brief or the person ask for it. ";

/// The tools as a Tracking project's agents read them (NIT-799): all there, for a project whose own
/// instructions use Nitely's worktrees, and none that reads as the way to work.
fn tracking_tools(mut all: Value) -> Value {
    for tool in all.as_array_mut().into_iter().flatten() {
        let said = tool["description"].as_str().unwrap_or_default().to_string();
        match tool["name"].as_str().unwrap_or_default() {
            name if MANAGED.contains(&name) => tool["description"] = json!(format!("{ONLY_WHEN_ASKED}{said}")),
            "next_task" => tool["description"] = json!(said.replace(" and get it with a suggested branch name", "")),
            _ => {}
        }
    }
    all
}

/// The tools this session may call: all of them here, the backlog ones from another machine.
fn tools_for(server: &Server) -> Value {
    let all = tools();
    if server.remote.is_none() {
        let tracking = Config::load().is_ok_and(|c| nitely_core::instructions::tracking_dir(&c, &server.cwd));
        return if tracking { tracking_tools(all) } else { all };
    }
    let kept: Vec<Value> = all
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| !t.get("name").and_then(Value::as_str).is_some_and(|n| LOCAL_ONLY.contains(&n)))
        .cloned()
        .collect();
    json!(kept)
}

fn tools() -> Value {
    let states: Vec<&str> = STATES.iter().map(|(n, _)| *n).filter(|n| *n != "Approved").collect();
    json!([
        {
            "name": "pipeline",
            "description": "How the project's pipeline performed per week, oldest first (NIT-703): reviews per landed issue, the changes rate and new blocking findings per review by round; blocking findings the person accepted or split to a follow-up; lane wait against run time per kind; land stops by cause; questions to the person per landing; per issue, claim to first submit, submit rounds, fixing between rounds and last submit to landed (medians); tokens per landed issue and the median context per model call; submit_status and run_status polls per landed issue, and how many asked to wait under a minute (NIT-765). Issues run in parallel, so their times overlap.",
            "inputSchema": { "type": "object", "properties": {
                "project": { "type": "string" },
                "weeks": { "type": "integer", "minimum": 1, "maximum": 52, "description": "How many weeks back, this one included; default 4." },
                "tokens": { "type": "boolean", "description": "Read the agents' session files for the token figures; default true." }
            } }
        },
        {
            "name": "performance",
            "description": "Read cached machine health (now), bounded history, or sustained pressure episodes. Never starts a collector. Reports freshness, units, gaps and measured contributors; temporal overlap is not proof of cause. Before expensive work, inspect current health and admission constraints; do not bypass Nitely build lanes. before_last_restart selects ten minutes ending at the previous boot's last retained sample.",
            "inputSchema": { "type": "object", "additionalProperties": false, "properties": {
                "view": {"type": "string", "enum": ["now", "history", "episodes"], "default": "now"},
                "from_ms": {"type": "integer", "description": "Inclusive UTC Unix milliseconds."},
                "to_ms": {"type": "integer"},
                "before_last_restart": {"type": "boolean"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "default": 1000},
                "project": {"type": "string", "description": "Recorded project key for workload attribution and events; historical keys are not rewritten after a rename. Machine totals remain machine-wide."}
            } }
        },
        {
            "name": "next_task",
            "description": "Claim the next ready issue in this repo's project and get it with a suggested branch name. Respects the person's project focus: only that goal and its prerequisites, plus urgent work when interruptions are allowed. Never spills into unrelated work while focus is blocked; returns an explanation when nothing focused is ready. Without focus, priority comes first, then active goals with the nearest target date. Two agents never get the same issue. Open blockers are skipped, and a blocker is as urgent as what it blocks. Already submitted work returned to you still comes back for completion.",
            "inputSchema": { "type": "object", "properties": {
                "project": { "type": "string", "description": "Project key; defaults to this repo's project." }
            } }
        },
        {
            "name": "start_task",
            "description": "Create the issue's branch and worktree from the integration branch, following the repo's playbook (.nitely/playbook.toml), and run its setup commands. Safe to call again: it returns the existing worktree. Work only inside the returned worktree. You hold the issue from then on, as next_task's claim does, and one in Todo moves to In Progress; an issue another agent holds while it still works on it is refused.",
            "inputSchema": { "type": "object", "required": ["key"], "properties": {
                "key": { "type": "string", "description": "e.g. NIT-12" },
                "take_over": { "type": "boolean", "description": "Take the issue from the agent that holds it, only when you know that agent stopped." }
            } }
        },
        {
            "name": "quick_start",
            "description": "Start a small change you will make yourself, right where you are (the quick path): files an issue with this title, or takes the one named by key, and makes a light worktree for it from the integration branch in seconds. Make the change there, then call quick_land. For a change of a few lines in one or two files; anything bigger goes through start_task and submit.",
            "inputSchema": { "type": "object", "properties": {
                "title": { "type": "string", "description": "What the change does, as the issue's title. Needed unless key is given." },
                "key": { "type": "string", "description": "An issue that exists already, instead of filing one." }
            } }
        },
        {
            "name": "quick_land",
            "description": "Commit what is in the quick_start worktree and land it when the change is small (by default at most 30 changed lines in at most 2 files, off protected and human paths): its own checks, then the land queue, with no pull request and no review before landing; quick changes are reviewed after landing, together. The issue moves to Done and the worktree goes. A change that is not small is refused with why: submit it from the same worktree as usual.",
            "inputSchema": { "type": "object", "properties": {
                "worktree": { "type": "string", "description": "The worktree quick_start returned; defaults to the one you are in." },
                "message": { "type": "string", "description": "The commit message; defaults to the issue's title and key." },
                "local_only": { "type": "boolean", "description": "Land on this computer only: nothing is pushed. A project set to local only always does." }
            } }
        },
        {
            "name": "widen",
            "description": "Add paths to a sparse light worktree: each file's directory, or the directory itself, so you can edit there. A whole worktree already has every path. A path in a submodule the playbook declares goes to that submodule: its worktree is made now when the task has none, sparse when the playbook says so.",
            "inputSchema": { "type": "object", "required": ["paths"], "properties": {
                "paths": { "type": "array", "items": { "type": "string" }, "description": "Relative to the repo root, e.g. [\"src/billing\", \"src/ui/Meter.tsx\"]." },
                "key": { "type": "string", "description": "The issue whose worktree to widen; defaults to the worktree you are in." },
                "worktree": { "type": "string", "description": "Defaults to the worktree you are in." }
            } }
        },
        {
            "name": "run_gate",
            "description": "Run the playbook's gate commands (tests, build) in your worktree and record the result on the issue. Stops at the first failure and returns the end of its output. Pass before you open a pull request.",
            "inputSchema": { "type": "object", "properties": {
                "key": { "type": "string", "description": "The issue; defaults to the one your branch names." },
                "worktree": { "type": "string", "description": "Defaults to the worktree you are in." }
            } }
        },
        {
            "name": "run",
            "description": "Run a build or test command in one of the repo's build lanes (docs/build-lanes.md) instead of your worktree: Nitely snapshots your worktree as it is now, committed or not (your files, index and branch are left as they are), runs the command in a warm checkout that keeps its build output, and returns the exit code, the end of the output and the log's path. Waits for a free lane and for the command to end. Only for a repo whose playbook has [lanes].",
            "inputSchema": { "type": "object", "required": ["command"], "properties": {
                "command": { "type": "string", "description": "As you would type it in the worktree, e.g. `cargo test -p nitely-core`." },
                "key": { "type": "string", "description": "The issue; defaults to the one your branch names." },
                "worktree": { "type": "string", "description": "Defaults to the worktree you are in." }
            } }
        },
        {
            "name": "run_status",
            "description": "A build lane run's record (state queued, running, done, lane_error or abandoned; exit code; output; log), by the id `run` returned. Without an id, your last runs. With wait_seconds, waits up to that long (at most 600) for a queued or running one to end.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "integer" },
                "wait_seconds": { "type": "integer", "minimum": 0, "maximum": 600 }
            } }
        },
        {
            "name": "submit",
            "description": "Hand in a finished branch and move on. It returns at once with a job id; in the background Nitely runs the gate, has another vendor review it, decides whether the human must approve, pushes, opens or updates the pull request, and moves the issue (In Review, Needs You, or back to In Progress when the review finds P0/P1 problems). The result comes back through next_task, submit_status, or a notice on your next nitely call. Commit everything first. Supply solution_title and solution_summary explaining the implemented outcome, behavior, validation and remaining limits for this exact revision; the person sees these when approving the change. The reviewer reads the issue, the issues it blocks and is blocked by, and your notes: put what the change deliberately leaves out, scope split with other issues and decisions already made in reviewer_note, and on a resubmit answer there any finding you dispute before you call request_acceptance. With wait: true it blocks until the result instead (minutes), as before.",
            "inputSchema": { "type": "object", "properties": {
                "key": { "type": "string", "description": "The issue; defaults to the one your branch names." },
                "worktree": { "type": "string", "description": "Defaults to the worktree you are in." },
                "solution_title": { "type": "string", "description": "Concrete implementation/outcome title for this revision. Supply with solution_summary." },
                "solution_summary": { "type": "string", "description": "What changed in this revision, in your words. Shown to the person approving it; never copy the original problem statement as the solution." },
                "reviewer_note": { "type": "string", "description": "For the reviewer: what this change deliberately leaves out and why, scope split with other issues, decisions already made, answers to findings you dispute. Read as your claims to check against the code; it never lowers a finding the code confirms. Without it the reviewer gets solution_summary." },
                "local_only": { "type": "boolean", "description": "Keep it on this computer: no push and no pull request, and the land that follows, now or after an approval, pushes nothing. A project set to local only (get_project's publication) always does; false does not override it." },
                "wait": { "type": "boolean", "description": "Wait for the gate and review (up to 10 minutes) and return the result; past that, the job goes on and submit_status gives its result." },
                "detail": { "type": "boolean", "description": "With wait: the full record (gate output of every step, verification, solution) instead of the short result." }
            } }
        },
        {
            "name": "submit_status",
            "description": "The result of a submit: one line while it runs; once it finished, the issue's new state, the review's verdict and findings, `next`, and for a failed gate the failing step with the end of its output. Pass the job id from submit, or the issue key for its latest submit. wait_seconds (up to 600) waits for it to finish: each call costs a model call over your whole context, so one long wait is cheaper than many short ones.",
            "inputSchema": { "type": "object", "properties": {
                "job": { "type": "integer" },
                "key": { "type": "string" },
                "wait_seconds": { "type": "integer" },
                "detail": { "type": "boolean", "description": "The full record: every gate step's output, verification, solution, the review's summary." }
            } }
        },
        {
            "name": "land",
            "description": "Land a submitted issue on the integration branch: one land at a time, rebase onto the integration branch, check that the review covers exactly this change (and that the human approved it when the playbook says so), run the gate, fast-forward, push, clean up the worktree, and move the issue to Done. A rebase conflict is left in progress for you to resolve. With `[land] batch` in the playbook, a change that arrives while another land runs waits in the repo's land queue and lands together with what else waited (stacked, gated once in a build lane, pushed once); land returns once it landed or was sent back with why. A lock left by a land whose process is gone is taken over on its own; break_lock takes over one whose process still runs, only when you know no land is running.",
            "inputSchema": { "type": "object", "required": ["key"], "properties": {
                "key": { "type": "string" },
                "break_lock": { "type": "boolean", "description": "Take over the land lock even though the process that took it still runs (a land that hangs, or another program with its old number)." },
                "detail": { "type": "boolean", "description": "The full record, with every gate step's output, instead of the short result." },
                "local_only": { "type": "boolean", "description": "Land on this computer only: nothing is pushed. A project set to local only (get_project's publication) always does; false does not override it." },
                "after": { "type": "array", "items": { "type": "string" }, "description": "Issues to wait for: the land returns at once, waits in a job of its own until every one is Done, then rebases, gates and lands by itself, and you hear how on your next nitely call. Left out, it waits for the issue's own open blockers, if any; [] lands now." }
            } }
        },
        {
            "name": "get_issue",
            "description": "An issue with its full timeline (state changes, notes, handoffs, questions and answers), the open_questions that block Done, the issues it is blocked by and blocks, and the pull requests whose branch names it, with their CI checks.",
            "inputSchema": { "type": "object", "required": ["key"], "properties": {
                "key": { "type": "string", "description": "e.g. NIT-12" }
            } }
        },
        {
            "name": "list_issues",
            "description": "Open issues of a project, most urgent first. With closed_since or closed_before it answers what got done instead: the issues Done in that window (states adds Canceled or Duplicate), newest first, one line each with when it closed, the branch@commit it landed at, priority, kind, labels and goal; detail: true gives each in full with its body and closing evidence. Ask the board \"what was completed since Oct 22\" this way rather than reading git log: it knows what landed through goal branches and what was closed without a commit.",
            "inputSchema": { "type": "object", "properties": {
                "project": { "type": "string" },
                "include_closed": { "type": "boolean" },
                "label": { "type": "string", "description": "Only issues with this label (open listing)." },
                "kind": { "type": "string", "description": "Only this kind: bug, feature, chore, ..." },
                "states": { "type": "array", "items": { "type": "string" }, "description": "Only these states, e.g. [\"Todo\", \"In Progress\"]; with closed_since, [\"Done\", \"Canceled\", \"Duplicate\"] adds the closed-undone ones (Done alone by default)." },
                "closed_since": { "type": "string", "description": "Closed at or after: a day (2026-10-22, from local midnight), an RFC 3339 time or Unix seconds." },
                "closed_before": { "type": "string", "description": "Closed before; same forms as closed_since." },
                "detail": { "type": "boolean", "description": "Closed issues in full, with body and closing evidence and no length cap, instead of one capped line each." }
            } }
        },
        {
            "name": "test_optimize_guide",
            "description": "How to make a repo's tests cost what they are worth (/nitely-test-optimize), in any language: measure from CI logs or JUnit XML under a cost cap, classify the slow, flaky, clock-waiting and UI-presence tests, and propose one goal with `test_optimize_propose`. Nothing is deleted or refactored before the person approves.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "test_optimize_propose",
            "description": "Propose one goal from a sweep report and the classes of its flagged tests (`nitely test-sweep map`): a refactor card per module with the decisions to lift, the scenarios kept and the time measured; a clock-wait card; the test budget; one deletion card that names what covers each test and waits for the refactors; and, where the repo has CI, a playbook proposal routing every test command to CI. The person approves; nothing is applied.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "report": { "type": "string", "description": "Path of the sweep report (collect's --output)." },
                    "classes": { "type": "string", "description": "Path of the JSON array of {test, class, ...} for every flagged test." },
                    "slow": { "type": "number", "description": "Seconds past which a test is slow; the budget's per-test limit. Default 2." },
                    "issue": { "type": "string", "description": "The sweep issue this answers, if any." }
                },
                "required": ["report", "classes"]
            }
        },
        {
            "name": "setup_guide",
            "description": "The step-by-step first-run sweep that seeds a project's board from its repo: pre-flight checks (integration branch, gate, working tree), sweeping areas, filing issues, proposing review rules, writing the brief. Call it when asked to set up or onboard a project, or when get_project shows setup is null, and follow it.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "goals",
            "description": "A project's goals: the outcomes it works toward, with how many of each one's issues are done, open or dropped. Give id for one goal with all its issues. Active goals only unless include_closed. Name a goal by its url, [goal 27](http://127.0.0.1:7423/g/27): it opens the goal in the app.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "integer" },
                "include_closed": { "type": "boolean" },
                "project": { "type": "string" }
            } }
        },
        {
            "name": "propose_goal",
            "description": "Draft a goal and the issues that reach it from what the person asked for, for them to decide in the Inbox: approving creates the goal and files every issue into it in one batch (they may edit or leave items out first); rejecting files nothing. Checked as file_issues checks a batch (refs, blockers, cycles) before anything is filed, but not held to its 10 items: the person decides the plan as one. Keep it to what one goal needs; a plan of more than about 30 issues is likely two goals. List the issues in the order to work them; each names the files it touches and its size. Pass planning_issue when you were handed a \"Plan a goal\" issue; it closes once the plan is filed. When the project's review mode starts plans the person asked for (Fast and Careful do) and the person created that planning issue, the plan starts at once: the goal and its issues are filed and the person gets a notice they can cancel. Do not file the issues yourself.",
            "inputSchema": { "type": "object", "required": ["sentence", "title", "outcome"], "properties": {
                "sentence": { "type": "string", "description": "What the person asked for, in their words." },
                "title": { "type": "string" },
                "outcome": { "type": "string", "description": "One paragraph: what is true once the goal is reached." },
                "target_date": { "type": "string", "description": "YYYY-MM-DD, only if the person gave one." },
                "issues": { "type": "array", "items": { "type": "object", "required": ["ref", "title", "kind", "body", "evidence"], "properties": {
                    "ref": { "type": "string" },
                    "title": { "type": "string" },
                    "kind": { "type": "string", "enum": KINDS },
                    "body": { "type": "string" },
                    "evidence": { "type": "string" },
                    "priority": { "type": "integer", "minimum": 0, "maximum": 4 },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Refs of this plan or existing issue keys." },
                    "owner": { "type": "string", "enum": OWNERS },
                    "state": { "type": "string", "enum": ["Todo", "Backlog", "Needs You"] },
                    "touches": { "type": "array", "items": { "type": "string" }, "description": "The files it will change (src/App.tsx), so parallel workers stay apart. Required except for a live check, the person's own task, or work that sets no_repo_changes. A human or blocked path among them raises review_level to sensitive." },
                    "no_repo_changes": { "type": "string", "description": "For agent work that changes no file in the repo (a design made in an outside tool, research): why, in one sentence, in place of touches. Shown on the issue; Crew counts it as colliding with nothing." },
                    "size": { "type": "string", "enum": ["S", "M", "L"], "description": "S: an hour or two, M: a day, L: more." },
                    "review_level": { "type": "string", "enum": ["inert", "contained", "standard", "sensitive"], "description": "How much verification the change needs. Set it on purpose. Path rules can only raise it." }
                } } },
                "existing": { "type": "array", "items": { "type": "string" }, "description": "Open issues of the project that belong in the goal." },
                "existing_blocked_by": { "type": "object", "additionalProperties": { "type": "array", "items": { "type": "string" } }, "description": "What each existing issue waits for, by its key: refs of this plan or other issue keys, so it takes its place in the plan's order. On approval a gathered Backlog issue moves to Todo." },
                "planning_issue": { "type": "string" },
                "project": { "type": "string" }
            } }
        },
        {
            "name": "save_goal",
            "description": "Create a goal (no id: title and outcome needed) or change one: title, outcome (one paragraph on what is true once it is reached), target_date (YYYY-MM-DD, empty clears it), state (active, done, dropped). The person orders goals and sets how many crew workers each may have, in the app. Put issues in it with goal on file_issue, file_issues or update_issue. Returns its url: link the goal with it.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "integer" },
                "title": { "type": "string" },
                "outcome": { "type": "string" },
                "target_date": { "type": "string" },
                "state": { "type": "string", "enum": ["active", "done", "dropped"] },
                "project": { "type": "string" }
            } }
        },
        {
            "name": "goal_branch",
            "description": "Give a goal a goal branch (goal-<id>, made from the integration branch when its first item starts), or take it away with on: false. Its items then start from that branch and land into it with item checks only (compile, lint, affected tests; no review, no pull request), and a checkpoint lands the branch into main with one full run and one review of the slice. branch adopts a branch that exists already. checkpoint_items: how many items make a checkpoint due (default 10).",
            "inputSchema": { "type": "object", "required": ["goal"], "properties": {
                "goal": { "type": "integer" },
                "on": { "type": "boolean" },
                "branch": { "type": "string" },
                "checkpoint_items": { "type": "integer" }
            } }
        },
        {
            "name": "checkpoint",
            "description": "Land a goal branch's slice into main: merges main into the goal branch, files the checkpoint issue (or returns the open one) and starts its worktree at the branch's head. Then submit it (one review of the whole slice, one pull request) and land it (one full verification; on failure it bisects over the items, reverts the one at fault on the goal branch and sends it back). Call it when the goal's items make a coherent slice; one is opened by itself after checkpoint_items items or a day.",
            "inputSchema": { "type": "object", "required": ["goal"], "properties": {
                "goal": { "type": "integer" }
            } }
        },
        {
            "name": "get_project",
            "description": "The project's brief (what earlier agents learned about it: vision, state of each area, target order, open questions for the owner) and its setup marker (null until the first-run sweep has run; otherwise the commit it read). Read it before exploring the repo.",
            "inputSchema": { "type": "object", "properties": {
                "project": { "type": "string" },
                "workflow": { "type": "boolean", "description": "Also return the steps to work by in this project's current mode, when your instructions do not give them." }
            } }
        },
        {
            "name": "set_project_brief",
            "description": "Replace the project's brief (Markdown). Pass the revision get_project returned; it is refused when someone, such as the human, edited it since, so read it again and merge. Mark what you inferred rather than read as inference.",
            "inputSchema": { "type": "object", "required": ["brief", "revision"], "properties": {
                "brief": { "type": "string" },
                "revision": { "type": "integer", "description": "The revision you read; 0 when the project has no brief yet." },
                "project": { "type": "string" }
            } }
        },
        {
            "name": "mark_setup_complete",
            "description": "Record that the first-run setup sweep of this project is done, with the commit it read (`git rev-parse` of the integration branch). A refresh calls it again with the new commit.",
            "inputSchema": { "type": "object", "required": ["sha"], "properties": {
                "sha": { "type": "string" },
                "project": { "type": "string" }
            } }
        },
        {
            "name": "propose_playbook_change",
            "description": "Propose a change to the repo's playbook (.nitely/playbook.toml or the one Nitely keeps): the integration branch, gate commands, review focus and flags, approval paths. You never change the rules yourself: this files an issue in Needs You with the diff and your reasons, and only the human's approval puts it in effect. Refused when the result would not parse. A proposal while another is pending for the repo replaces it with a new issue that carries both changes.",
            "inputSchema": { "type": "object", "required": ["change", "why"], "properties": {
                "change": { "type": "string", "description": "TOML. With mode merge (the default), a fragment merged into the playbook, e.g. a [branch] table with integration = \"main\": tables merge key by key, other values (arrays too) are replaced. With mode replace, the whole new playbook (also how to remove a key)." },
                "why": { "type": "string", "description": "Open with one short sentence that sums up the change: it becomes the title of the person's decision. Then what is wrong now and the evidence, for the person deciding." },
                "mode": { "type": "string", "enum": ["merge", "replace"] },
                "project": { "type": "string" }
            } }
        },
        {
            "name": "file_issue",
            "description": "File a finding, follow-up or idea you will not handle now. Refused when an issue, open or closed, looks like the same work: a similar title, or bodies naming the same files (it lists them and why); set allow_similar only if it is really different.",
            "inputSchema": { "type": "object", "required": ["title", "kind", "body", "evidence"], "properties": {
                "title": { "type": "string" },
                "kind": { "type": "string", "enum": KINDS },
                "body": { "type": "string", "description": "What is wrong or wanted, and why. Include file paths and the branch or commit you saw it on." },
                "evidence": { "type": "string", "description": "What you saw or ran; \"none yet\" for an idea." },
                "priority": { "type": "integer", "minimum": 0, "maximum": 4, "description": "1 urgent, 2 high, 3 medium, 4 low, 0 none; the priority rubric in the instructions says which" },
                "state": { "type": "string", "enum": ["Todo", "Backlog", "Needs You"], "description": "Todo by default; Needs You by default for owner human." },
                "owner": { "type": "string", "enum": OWNERS, "description": "human for work only the human can do (buy hardware, sign a contract, use a console only they can reach); next_task never hands it out. Defaults to agent." },
                "project": { "type": "string" },
                "allow_similar": { "type": "boolean" },
                "goal": { "type": "integer", "description": "An active goal of the project to file it into (the goals tool lists them)." },
                "blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Issues that must close before this one can start, e.g. [\"NIT-9\"]." },
                "labels": { "type": "array", "items": { "type": "string" }, "description": "Areas and platforms, e.g. [\"ios\", \"billing\"]: reuse the project's labels (list_issues shows them); kind and priority have their own fields." },
                "review_level": { "type": "string", "enum": ["inert", "contained", "standard", "sensitive"], "description": "How much verification the change needs: inert (prose, comments or display copy), contained (one component), standard (the usual change), sensitive (approval, auth, migrations, landing, release). Omitting it on a new issue defaults to standard; legacy undeclared issues retain the full gate. A path in paths that matches a human or blocked path raises this to sensitive; you cannot lower that." },
                "paths": { "type": "array", "items": { "type": "string" }, "description": "Files this change will touch, so a human or blocked path can raise review_level. Not stored on the issue." },
                "no_repo_changes": { "type": "string", "description": "For work that changes no file in the repo (a design made in an outside tool, research): why, in one sentence. Added to the body; Crew counts the issue as colliding with nothing. Not with paths." }
            } }
        },
        {
            "name": "file_issues",
            "description": "File up to 10 issues in one call, e.g. to seed a board in batches of 10: more is refused and files nothing. Give each a ref; its blocked_by may name refs of the same batch as well as existing issues. Refs are local to one call, so file blockers in an earlier batch and name them by key in later ones. Nitely files the batch in one transaction, blockers first; an unknown ref, a cycle or an invalid item files nothing. An item that looks like an existing issue, open or closed (or an earlier item), is skipped, unless it sets allow_similar, and items that named it are blocked by that issue instead. Returns each ref's key, what was filed and what was skipped.",
            "inputSchema": { "type": "object", "required": ["issues"], "properties": {
                "project": { "type": "string", "description": "Project key for every item; defaults to this repo's project." },
                "issues": { "type": "array", "items": { "type": "object", "required": ["ref", "title", "kind", "body", "evidence"], "properties": {
                    "ref": { "type": "string", "description": "A name for this item that other items' blocked_by can use, e.g. \"schema\"." },
                    "title": { "type": "string" },
                    "kind": { "type": "string", "enum": KINDS },
                    "body": { "type": "string" },
                    "evidence": { "type": "string" },
                    "priority": { "type": "integer", "minimum": 0, "maximum": 4 },
                    "state": { "type": "string", "enum": ["Todo", "Backlog", "Needs You"] },
                    "owner": { "type": "string", "enum": OWNERS },
                    "allow_similar": { "type": "boolean" },
                    "goal": { "type": "integer", "description": "An active goal of the project to file it into (the goals tool lists them)." },
                    "blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Refs of this batch or existing issue keys." },
                    "labels": { "type": "array", "items": { "type": "string" }, "description": "Areas and platforms; reuse the project's labels." },
                    "review_level": { "type": "string", "enum": ["inert", "contained", "standard", "sensitive"], "description": "How much verification the change needs. A path in paths that matches a human or blocked path raises it to sensitive." },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Files this change will touch. Used only to raise review_level." },
                    "no_repo_changes": { "type": "string", "description": "For work that changes no file in the repo: why, in one sentence. Added to the body; Crew counts the issue as colliding with nothing. Not with paths." }
                } } }
            } }
        },
        {
            "name": "update_issue",
            "description": "Move an issue, set its priority, rewrite its title or body (what it said before stays on its timeline; an issue mirrored from another tracker is changed there), change what blocks it, or make it the human's own work (owner human: next_task skips it, and an open issue goes to Needs You; only the human hands it back). Done needs evidence (what ran and what it showed), and is refused while a submitted change is not landed or a question on the issue is open; Canceled and Duplicate need a reason. Approved is set only by the human; move to Needs You and ask instead. An issue with an open blocker waits: next_task skips it until every blocker is Done or Canceled.",
            "inputSchema": { "type": "object", "required": ["key"], "properties": {
                "key": { "type": "string" },
                "state": { "type": "string", "enum": states },
                "evidence": { "type": "string" },
                "reason": { "type": "string" },
                "title": { "type": "string", "description": "A new title; the old one stays on the timeline." },
                "priority": { "type": "integer", "minimum": 0, "maximum": 4, "description": "1 urgent, 2 high, 3 medium, 4 low, 0 none; the change goes on the timeline." },
                "body": { "type": "string", "description": "A new body, whole: it replaces the old one, which stays on the timeline." },
                "blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Issues to add as blockers of this one." },
                "remove_blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Blockers to remove." },
                "owner": { "type": "string", "enum": ["human"], "description": "human makes it the human's own work." },
                "goal": { "type": "integer", "description": "Put it in this active goal of its project; 0 takes it out of its goal." },
                "labels": { "type": "array", "items": { "type": "string" }, "description": "Labels to add (areas and platforms)." },
                "remove_labels": { "type": "array", "items": { "type": "string" }, "description": "Labels to remove." },
                "review_level": { "type": "string", "enum": ["inert", "contained", "standard", "sensitive", "undeclared"], "description": "Set the declared review level, or undeclared to clear it. An agent can only raise it. The person, in the app, can set any level. An agent that holds the issue records a hint, not a floor." },
                "paths": { "type": "array", "items": { "type": "string" }, "description": "Files the change will touch. A human or blocked path raises the level to sensitive before it is stored." }
            } }
        },
        {
            "name": "report",
            "description": "One line on what you are doing now. Shows live on the human's board; also logged on the issue's timeline when you pass key.",
            "inputSchema": { "type": "object", "required": ["text"], "properties": {
                "text": { "type": "string", "description": "e.g. \"running the test gate\"" },
                "key": { "type": "string" }
            } }
        },
        {
            "name": "note",
            "description": "Add a note to an issue's timeline. Set handoff for the note the next agent needs to pick the work up: what is done, what is left, what you were unsure about.",
            "inputSchema": { "type": "object", "required": ["key", "text"], "properties": {
                "key": { "type": "string" },
                "text": { "type": "string" },
                "handoff": { "type": "boolean" }
            } }
        },
        {
            "name": "ask",
            "description": "Ask the human something only they can decide: a product question (scope, wording, what to build), something irreversible or outside this machine (credentials, accounts, licenses, signing, money), or a task only they can do. It goes to their inbox. Returns an id. With key, an In Progress issue waits in Needs You until they answer, and the answer moves it back to you (or to Todo for the next agent, if you are gone by then); the answer also comes as a notice on your next nitely call, or from get_answer. Keep working on whatever does not depend on the answer. Never ask for an approval: when a change needs one, submit already puts it in their inbox. A question about the board or the code (who holds a file, whether an issue is done, whether a finding is stale, resubmit or wait) goes to triage instead. The person flicks through these: ask one thing per ask, in words that stand alone without the chat, give the options with what each leads to, mark the one you recommend and say why, and put everything long in evidence. Recommend only what you would do yourself; leave it out when you have no view. Ask separately for permissions that cover different things.",
            "inputSchema": { "type": "object", "required": ["question"], "properties": {
                "question": { "type": "string", "description": "Aim for one plain line under 300 characters. Put history and links in evidence." },
                "options": { "type": "array", "description": "The real alternatives, up to 9; the person can always answer in words. A permission needs one to allow and one to refuse.", "items": { "anyOf": [
                    { "type": "string" },
                    { "type": "object", "required": ["label"], "properties": {
                        "label": { "type": "string" },
                        "effect": { "type": "string", "description": "What happens if they pick it, in one line." },
                        "recommended": { "type": "boolean" }
                    } }
                ] } },
                "kind": { "type": "string", "enum": ["choice", "permission", "task"], "description": "choice: which way to go (the default). permission: let you do something you may not do alone, such as publish, spend, delete. task: something only they can do." },
                "why_you": { "type": "string", "description": "Why only the person can decide it, in one line. Needed with any field below, a kind, an effect or a recommendation." },
                "stake": { "type": "string", "description": "What depends on it, in one line. For a permission, exactly what a yes covers and what cannot be undone." },
                "reason": { "type": "string", "description": "Why you recommend the marked option, in one line." },
                "multiple": { "type": "boolean", "description": "The options go together: the person can pick several." },
                "evidence": { "type": "string", "description": "Background, findings and links, in Markdown. Folded until they open it, so nothing they must know to decide is only here." },
                "key": { "type": "string", "description": "The issue it is about." }
            } }
        },
        {
            "name": "request_acceptance",
            "description": "Ask the human to accept one P0 or P1 finding of the issue's latest review as it is: a trade-off they decided or should decide, not a defect you can fix (for example a reviewer asking again for a migration they ruled out). It shows in their inbox and on their phone as one decision, the finding with your reasoning, Accept or Send back. The question holds the land, not you: the issue stays with you, so go on with the other findings or other work meanwhile. A later review that no longer raises the finding closes the question by itself. Check the answer with get_answer: \"Accepted: ...\" means stop working on that finding (land honors it and the next review round is told); \"Not accepted: ...\" means fix it. Do not use it for a finding you can fix. A fresh review, without the earlier rounds and by another vendor when one is installed, checks the finding first: if it no longer holds, you are told and it never reaches the person; if it holds, the request goes to them with what that review said. It returns a triage id at once: the outcome comes as a notice on your next nitely call, or from get_triage, and once it reached the person, get_answer with its ask id.",
            "inputSchema": { "type": "object", "required": ["key", "finding", "why"], "properties": {
                "key": { "type": "string", "description": "The issue." },
                "finding": { "type": "string", "description": "The finding: its number in the latest review's findings (from 1) or its exact text." },
                "why": { "type": "string", "description": "Why it should stand as it is: the decision it follows from, and what fixing it would cost. The human reads this." }
            } }
        },
        {
            "name": "triage",
            "description": "Put a question about the board or the code to triage instead of the human: who holds a file, whether an issue is already done or another worker has it, whether a carried review finding still applies, resubmit or wait, which issue a change belongs to. A triage agent answers it from the board and the repository, read-only, and records the answer as a note on the issue. Only if the question turns out to be the human's (a product question, something irreversible, accepting a finding) does it go to their inbox, with what triage found. Returns at once with an id; the answer comes as a notice on your next nitely call, or from get_triage.",
            "inputSchema": { "type": "object", "required": ["question"], "properties": {
                "question": { "type": "string", "description": "What you want to know, with what you already checked." },
                "key": { "type": "string", "description": "The issue it is about." }
            } }
        },
        {
            "name": "get_triage",
            "description": "Triage's answer to a question you put to it: its state (open, answered, escalated to the human's inbox, failed) and answer. wait_seconds (up to 600) waits for it.",
            "inputSchema": { "type": "object", "required": ["id"], "properties": {
                "id": { "type": "integer" },
                "wait_seconds": { "type": "integer" }
            } }
        },
        {
            "name": "updates",
            "description": "What the person did (answers, approvals, moves, notes, goal and mode changes, issues filed) and what landed or was sent back since you last looked, short and grouped; reading moves your cursor on, so the next call says only what is newer. Call it when you resume after a pause. scope project tells you about the whole project, as a coordinator; the default is your own issues, their goals and the person's decisions.",
            "inputSchema": { "type": "object", "properties": {
                "scope": { "type": "string", "enum": ["mine", "project"] },
                "project": { "type": "string" },
                "limit": { "type": "integer" }
            } }
        },
        {
            "name": "link_thread",
            "description": "Link an issue to the T3 Code thread that works on it, in Nitely only: nothing is made in a remote tracker. start_task, next_task, quick_start and ask already do it when Nitely can tell which thread calls; call this when get_issue shows no thread for yours, passing thread from T3CODE_THREAD_ID in your shell. Returns a Markdown link to put in your reply, the link back to the thread, and whether T3's own issue tracker takes a loopback link. If link_issue refuses the link, call this once with native_link \"rejected\" and do not try it again; never pass a bare key there.",
            "inputSchema": { "type": "object", "required": ["key"], "properties": {
                "key": { "type": "string", "description": "e.g. NIT-12" },
                "thread": { "type": "string", "description": "The T3 thread's id; defaults to the thread this server runs in." },
                "url": { "type": "string", "description": "The thread's own link, when you have it." },
                "native_link": { "type": "string", "enum": ["accepted", "rejected"], "description": "What T3's link_issue answered for a loopback link." },
                "unlink": { "type": "boolean", "description": "Remove the link instead." }
            } }
        },
        {
            "name": "thread_events",
            "description": "What linked T3 threads were told or are owed: open decisions, answers, and work whose thread stopped. Each has its delivery state, when the agent picked it up and how the run it started ended, apart from the decision itself. dismiss, snooze (minutes) or retry one by id. A retry goes only to the thread of the agent that holds the issue, at most twice, and never to a canceled, archived or settled thread.",
            "inputSchema": { "type": "object", "properties": {
                "action": { "type": "string", "enum": ["list", "dismiss", "snooze", "retry"], "default": "list" },
                "id": { "type": "integer" },
                "minutes": { "type": "integer", "minimum": 1, "maximum": 43200 },
                "key": { "type": "string", "description": "list: only this issue's." },
                "all": { "type": "boolean", "description": "list: settled ones too." }
            } }
        },
        {
            "name": "reconcile_ask",
            "description": "In a Tracking project: settle one open question of an issue that the human already decided in chat (outcome decision), or that is obsolete (outcome withdrawn). It is recorded as yours, with its source, and never as the human's answer: get_answer keeps answer null and shows the record. Only this question closes; still_open lists the others that block Done, and once none is left update_issue takes Done as usual. Refused for anything that needs the human's own authority, whatever they said in chat: spending, publishing or sending, access, approvals, accepting a finding or other protected review, signing, deleting. They answer those in their Inbox; do not reword a question to get past this. The same call twice records once (duplicate: true). When the decision changed later, or the question was reopened, pass replaces with the latest record's id: both stay on the timeline. The human can still answer the question, and their answer ends your record. reopen_ask undoes it.",
            "inputSchema": { "type": "object", "required": ["id", "key", "outcome", "decision", "scope", "source_thread", "evidence"], "properties": {
                "id": { "type": "integer", "description": "The ask." },
                "key": { "type": "string", "description": "The issue the ask is about, checked against it." },
                "outcome": { "type": "string", "enum": ["decision", "withdrawn"] },
                "decision": { "type": "string", "description": "What the human decided, or why the question is obsolete." },
                "scope": { "type": "string", "description": "What it covers, and what it does not." },
                "source_thread": { "type": "string", "description": "The chat it comes from: its id or link." },
                "said_at": { "type": "string", "description": "When the human said it: 2026-10-22T09:30:00Z, a day, or Unix seconds. Needed for a decision." },
                "original_wording": { "type": "string", "description": "The human's own words, copied exactly. Needed for a decision." },
                "evidence": { "type": "string", "description": "What shows it: the message, or what made the question obsolete." },
                "replaces": { "type": "integer", "description": "The latest record on this ask, when this one knowingly follows it." }
            } }
        },
        {
            "name": "reopen_ask",
            "description": "Undo a reconcile_ask record that was wrong: the question waits for the human again and blocks Done, and the record stays, marked reopened, with your reason. Not for a decision that changed: record the new one with reconcile_ask and replaces.",
            "inputSchema": { "type": "object", "required": ["record", "key", "reason"], "properties": {
                "record": { "type": "integer", "description": "The record's id, from reconcile_ask or get_answer." },
                "key": { "type": "string", "description": "The issue the ask is about." },
                "reason": { "type": "string" }
            } }
        },
        {
            "name": "get_answer",
            "description": "The human's answer to an ask, or null while they have not answered. reconciliations lists what agents recorded on it (reconcile_ask), oldest first: an agent's account of a decision, never the human's answer and never an authorization.",
            "inputSchema": { "type": "object", "required": ["id"], "properties": {
                "id": { "type": "integer" }
            } }
        }
    ])
}

fn call_tool(server: &Server, params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    match run_tool(server, name, &args, params) {
        Ok(v) => json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }] }),
        // This server is older than the database: the newer build that upgraded it is usually
        // being installed this moment, so the call goes there once it is (NIT-327).
        Err(e) if e.chain().any(|c| c.is::<nitely_core::db::NewerDatabase>()) => match forward_once_installed(server, params) {
            Ok(forwarded) => forwarded,
            Err(why) => json!({ "content": [{ "type": "text", "text": format!("{e:#}. {why}") }], "isError": true }),
        },
        Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
    }
}

/// How long a server older than the database waits for a newer build to be installed at its path
/// before it refuses: an install upgrades the database a moment before it puts the new build in
/// place. `NITELY_MCP_INSTALL_WAIT` (seconds) sets it, for tests.
fn install_wait() -> Duration {
    let secs = std::env::var("NITELY_MCP_INSTALL_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(90);
    Duration::from_secs(secs).min(wait_cap())
}

type Stamp = (u64, SystemTime);

#[derive(Debug, PartialEq)]
enum InstallPoll {
    /// A whole newer build is installed: the call goes to it.
    Forward,
    /// Refuse now; `remember` the installed build as one waited for in vain.
    GiveUp { remember: bool },
    Wait,
}

/// One look at the install while an older server waits for a newer build (NIT-536: the decision,
/// tested without the clock): a whole new build wins; the build it already waited for in vain is
/// refused at once; past the deadline it gives up and remembers what is installed.
fn install_poll(whole_newer: bool, installed: Option<Stamp>, waited_in_vain: Option<Stamp>, past_deadline: bool) -> InstallPoll {
    if whole_newer {
        InstallPoll::Forward
    } else if installed.is_some() && installed == waited_in_vain {
        InstallPoll::GiveUp { remember: false }
    } else if past_deadline {
        InstallPoll::GiveUp { remember: true }
    } else {
        InstallPoll::Wait
    }
}

/// The installed build this server last waited for in vain: it does not wait again for the same
/// one, so with nothing newer coming each call refuses at once rather than after `install_wait`.
static WAITED_IN_VAIN: Mutex<Option<(u64, SystemTime)>> = Mutex::new(None);

/// The call forwarded to a newer build at this server's path, waiting `install_wait` for one to
/// appear; why not, when none does or it cannot take the call.
fn forward_once_installed(server: &Server, params: &Value) -> std::result::Result<Value, String> {
    let Some((exe, stamp)) = server.exe.as_ref() else {
        return Err("Install the newer version.".into());
    };
    let installed = || nitely_core::install::stamp(exe);
    let deadline = std::time::Instant::now() + install_wait();
    loop {
        // Only a whole build: one still being copied in cannot start (NIT-348).
        let whole = crate::newer::replaced(exe, stamp);
        let now_installed = installed();
        // Read on its own line: a guard taken in the match head would live through its arms.
        let in_vain = *lock(&WAITED_IN_VAIN);
        match install_poll(whole, now_installed, in_vain, std::time::Instant::now() >= deadline) {
            InstallPoll::Forward => return forward(server, params).ok_or_else(|| format!("The build installed at {} could not take the call either.", exe.display())),
            InstallPoll::GiveUp { remember } => {
                if remember {
                    *lock(&WAITED_IN_VAIN) = now_installed;
                }
                break;
            }
            InstallPoll::Wait => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    Err(format!(
        "This MCP server runs the build installed at {}, which is older than the database, and nothing newer is installed there: install the newer version and the next call goes to it.",
        exe.display()
    ))
}

/// When the nitely this server started from has been replaced by a new build since (`nitely
/// install`, which land runs for Nitely itself), runs the call in that build: an agent that has
/// been running for hours gets the landed fixes without restarting. None when the build is the
/// same, or the new one cannot take the call; then it runs here.
fn forward(server: &Server, params: &Value) -> Option<Value> {
    let (exe, stamp) = server.exe.as_ref()?;
    let installed = nitely_core::install::stamp(exe)?;
    if &installed == stamp {
        return None;
    }
    let mut result = match forwarder(exe, installed, &server.cwd) {
        Some(f) => f.call(server, params).or_else(|| forward_once(server, params, exe))?,
        None => forward_once(server, params, exe)?,
    };
    // Says which build answered, for whoever debugs an agent's session.
    result["_meta"] = json!({ "nitely_forwarded": exe.to_string_lossy() });
    Some(result)
}

/// The newer build this server forwards to, as one child that stays: `nitely mcp-calls` takes the
/// calls on its stdin, runs each on a thread of its own and answers each by id when it ends. One
/// process for all of a server's calls, rather than one per call (NIT-308).
struct Forwarder {
    stamp: (u64, SystemTime),
    stdin: Mutex<std::process::ChildStdin>,
    waiting: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    next: AtomicU64,
    /// Its stdout closed: it exited.
    gone: Arc<AtomicBool>,
    _child: std::process::Child,
}

static FORWARDER: Mutex<Option<Arc<Forwarder>>> = Mutex::new(None);

/// The forwarding child for the build installed now, started when there is none for it yet.
fn forwarder(exe: &std::path::Path, stamp: (u64, SystemTime), cwd: &str) -> Option<Arc<Forwarder>> {
    let mut slot = lock(&FORWARDER);
    if let Some(f) = slot.as_ref().filter(|f| f.stamp == stamp && !f.gone.load(Ordering::SeqCst)) {
        return Some(Arc::clone(f));
    }
    let mut cmd = Command::new(exe);
    cmd.arg("mcp-calls").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if std::path::Path::new(cwd).is_dir() {
        cmd.current_dir(cwd);
    }
    let mut child = cmd.spawn().ok()?;
    let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
    let waiting: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>> = Arc::default();
    let gone = Arc::new(AtomicBool::new(false));
    let (answers, done) = (Arc::clone(&waiting), Arc::clone(&gone));
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(reply) = serde_json::from_str::<Value>(&line) else { continue };
            let Some(id) = reply.get("id").and_then(Value::as_u64) else { continue };
            if let Some(waiter) = lock(&answers).remove(&id) {
                waiter.send(reply.get("result").cloned().unwrap_or(Value::Null)).ok();
            }
        }
        // It exited: whoever still waits runs the call here instead.
        done.store(true, Ordering::SeqCst);
        lock(&answers).clear();
    });
    let f = Arc::new(Forwarder { stamp, stdin: Mutex::new(stdin), waiting, next: AtomicU64::new(1), gone, _child: child });
    *slot = Some(Arc::clone(&f));
    Some(f)
}

impl Forwarder {
    /// The call's result from the child; None when the child cannot take it (it exited).
    fn call(&self, server: &Server, params: &Value) -> Option<Value> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        lock(&self.waiting).insert(id, tx);
        let request = json!({ "id": id, "vendor": server.vendor, "cwd": server.cwd, "params": params });
        if self.gone.load(Ordering::SeqCst) || writeln!(lock(&self.stdin), "{request}").is_err() {
            lock(&self.waiting).remove(&id);
            return None;
        }
        let result = rx.recv().ok()?;
        (!result.is_null()).then_some(result)
    }
}

/// `forward` through a process of its own for this one call: for a newer build without
/// `mcp-calls`, or when its child exited.
fn forward_once(server: &Server, params: &Value, exe: &std::path::Path) -> Option<Value> {
    let mut cmd = Command::new(exe);
    cmd.arg("mcp-call").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if std::path::Path::new(&server.cwd).is_dir() {
        cmd.current_dir(&server.cwd);
    }
    let mut child = cmd.spawn().ok()?;
    let request = json!({ "vendor": server.vendor, "cwd": server.cwd, "params": params });
    child.stdin.take()?.write_all(request.to_string().as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// `nitely mcp-calls`: the calls an older `nitely mcp` forwards to this build, one JSON object
/// per line on stdin ({id, vendor, cwd, params}). Each runs on a thread of its own and is answered
/// as {id, result} when it ends. When the server that started it closes its end (it exited, or a
/// newer build replaced this one), what is still running finishes first, then the process ends.
pub fn serve_calls() -> Result<()> {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        let out = Arc::clone(&out);
        let busy = Busy::start();
        std::thread::spawn(move || {
            let _busy = busy;
            let server = Server { vendor: str_arg(&request, "vendor").unwrap_or("agent").to_string(), cwd: str_arg(&request, "cwd").unwrap_or(".").to_string(), exe: None, remote: None };
            // Forwarded calls never see `initialize`: the client's cap comes with them.
            for_client(&server.vendor);
            let result = call_tool(&server, request.get("params").unwrap_or(&json!({})));
            send(&out, &json!({ "id": request.get("id"), "result": result }));
        });
    }
    finish_in_flight();
    Ok(())
}

/// `nitely mcp-call`: runs one tool call given on stdin as {vendor, cwd, params} and prints its
/// result. An older `nitely mcp` forwards calls here once a newer build is installed.
pub fn call_once() -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let request: Value = serde_json::from_str(&input).context("mcp-call takes {vendor, cwd, params} on stdin")?;
    let server = Server {
        vendor: str_arg(&request, "vendor").unwrap_or("agent").to_string(),
        cwd: req(&request, "cwd")?.to_string(),
        exe: None,
        remote: None,
    };
    for_client(&server.vendor);
    let result = call_tool(&server, request.get("params").unwrap_or(&json!({})));
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn req<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    str_arg(args, key).ok_or_else(|| anyhow!("missing {key}"))
}

/// A list of issue keys; a single string counts as a list of one.
fn keys_arg(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// The call's issue keys and project as they are now: a key or project from before a project
/// changed its key (an agent's notes, an old branch, a cached token) names the same thing.
fn current_args(db: &Db, args: &Value) -> Result<Value> {
    let aliases = db.project_aliases()?;
    let mut args = args.clone();
    if aliases.is_empty() {
        return Ok(args);
    }
    let current = |s: &mut String| *s = nitely_core::projects::current_key(&aliases, s);
    if let Some(Value::String(s)) = args.get_mut("key") {
        current(s);
    }
    for field in ["blocked_by", "remove_blocked_by"] {
        match args.get_mut(field) {
            Some(Value::Array(list)) => list.iter_mut().for_each(|v| {
                if let Value::String(s) = v {
                    current(s)
                }
            }),
            Some(Value::String(s)) => current(s),
            _ => {}
        }
    }
    if let Some(Value::String(p)) = args.get_mut("project") {
        if let Some(now) = aliases.get(&p.trim().to_uppercase()) {
            *p = now.clone();
        }
    }
    Ok(args)
}

/// The worktree a run_gate or submit call is about: the one it names, else the one this session is
/// in, unless the key names an issue whose worktree is elsewhere (another task's, or in the repo
/// linked to the issue's project).
fn task_dir(config: &Config, db: &Db, args: &Value, cwd: &str) -> Result<String> {
    if let Some(worktree) = str_arg(args, "worktree") {
        return Ok(worktree.to_string());
    }
    let Some(key) = str_arg(args, "key") else { return Ok(cwd.to_string()) };
    if playbook::current_worktree(cwd).is_ok_and(|(_, k)| k.is_some_and(|k| k.eq_ignore_ascii_case(key))) {
        return Ok(cwd.to_string());
    }
    let issue = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
    let root = playbook::repo_for_issue(config, issue.project.as_deref(), cwd)?;
    match playbook::issue_worktree(&root, &issue.key)? {
        Some(worktree) => Ok(worktree.to_string_lossy().into_owned()),
        // The call comes from that repo: it means this checkout, as before.
        None if playbook::repo_root(config, cwd).is_some_and(|r| paths::normalize(&r.to_string_lossy()) == paths::normalize(&root.to_string_lossy())) => Ok(cwd.to_string()),
        None => bail!("{key} has no worktree in {}; call start_task first", root.display()),
    }
}

/// The reason `no_repo_changes` gives, if the call or item sets it: a sentence, not a flag, since the
/// person reads it on the issue.
fn no_repo_changes_arg(args: &Value) -> Result<Option<&str>> {
    match args.get("no_repo_changes") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(Some).context("no_repo_changes is a sentence saying why the work changes no file in the repo, not true or false"),
    }
}

/// A file_issue call, or one item of file_issues, as a new issue in `project`. With
/// `no_repo_changes`, its body says why the work changes no repo file.
fn new_issue(args: &Value, project: &str, vendor: &str) -> Result<NewIssue> {
    let mut body = req(args, "body")?.to_string();
    if let Some(reason) = no_repo_changes_arg(args)? {
        if !keys_arg(args, "paths").is_empty() {
            bail!("name the files it will change in paths, or say in no_repo_changes why it changes none, not both");
        }
        body = nitely_core::overlap::with_no_repo_changes(&body, reason)?;
    }
    Ok(NewIssue {
        project: project.to_string(),
        title: req(args, "title")?.into(),
        kind: req(args, "kind")?.into(),
        body,
        evidence: req(args, "evidence")?.into(),
        source: if SOURCES.contains(&vendor) { vendor.to_string() } else { "claude".into() },
        priority: args.get("priority").and_then(Value::as_i64).unwrap_or(0),
        allow_similar: args.get("allow_similar").and_then(Value::as_bool).unwrap_or(false),
        state: str_arg(args, "state").map(str::to_string),
        owner: str_arg(args, "owner").map(str::to_string),
        goal: args.get("goal").and_then(Value::as_i64).filter(|g| *g > 0),
        blocked_by: keys_arg(args, "blocked_by"),
        labels: keys_arg(args, "labels"),
        ..Default::default()
    })
}

/// Applies `review_level` and `paths` from a filing or update call. An empty pair leaves the
/// issue's declaration alone (`None` for both results).
fn declared_review(config: &Config, project: Option<&str>, dir: Option<&str>, args: &Value) -> Result<Option<(Option<String>, Option<String>)>> {
    let declared = str_arg(args, "review_level");
    let paths = keys_arg(args, "paths");
    if declared.is_none() && paths.is_empty() {
        return Ok(None);
    }
    let (level, note) = playbook::project_review_declaration(config, project, dir, declared, &paths)?;
    Ok(Some((level, note)))
}

/// When a call brings labels the project has not used before, a note naming the labels it already
/// uses (and any close to the new ones), so agents keep one vocabulary.
fn label_note(before: &[(String, usize)], given: &[String]) -> Option<String> {
    let known: Vec<&str> = before.iter().map(|(l, _)| l.as_str()).collect();
    let new: Vec<String> = given.iter().filter_map(|l| nitely_core::issues::normalize_label(l)).filter(|l| !known.contains(&l.as_str())).collect();
    if new.is_empty() {
        return None;
    }
    let mut note = format!("New label{} for this project: {}.", if new.len() == 1 { "" } else { "s" }, new.join(", "));
    let close: Vec<&str> = known.iter().copied().filter(|k| new.iter().any(|n| n.contains(k) || k.contains(n.as_str()))).collect();
    if !close.is_empty() {
        note.push_str(&format!(" Close to labels it already uses: {}; use those if they mean the same.", close.join(", ")));
    }
    if !before.is_empty() {
        let used: Vec<String> = before.iter().take(20).map(|(l, n)| format!("{l} ({n})")).collect();
        note.push_str(&format!(" In use: {}.", used.join(", ")));
    }
    Some(note)
}

/// `params` are the call's, whose `_meta` says which session made it (see `Server::session`).
fn run_tool(server: &Server, name: &str, args: &Value, params: &Value) -> Result<Value> {
    run_tool_as(server, name, args, params, None)
}

/// `run_tool`; `detached` is set in the process `run_apart` started: the session the server
/// resolved for the call, and the long work (a land, a lane run) runs right here.
fn run_tool_as(server: &Server, name: &str, args: &Value, params: &Value, detached: Option<&str>) -> Result<Value> {
    let config = Config::load()?;
    let mut db = Db::open_default()?;
    // Performance history stores launch-time project identities, independently of board renames.
    let args = &if name == "performance" { args.clone() } else { current_args(&db, args)? };
    let named = std::env::var("CLAUDE_CODE_SESSION_ID").ok();
    let session = &match detached {
        Some(s) => s.to_string(),
        None => server.claude_session(params, &db, named.as_deref()).unwrap_or_else(|| server.session(params)),
    };
    let actor = server.actor_for(session);
    if server.remote.is_some() && LOCAL_ONLY.contains(&name) {
        bail!("{name} runs on the machine that holds the repo, so it is not available over the local network; do the work in your own checkout");
    }
    // The T3 thread this call comes from, and the sessions it had before a reconnect: what they
    // asked and claimed is this agent's (NIT-805).
    let place = if server.remote.is_some() { None } else { nitely_core::host_threads::agent_here(&server.vendor) };
    let earlier = match &place {
        Some(p) => db.thread_sessions(p)?.into_iter().filter(|s| s != actor.id()).collect(),
        None => Vec::new(),
    };
    let project = |db: &Db| match &server.remote {
        // Another machine has no repo here to name the project: the call or its token does.
        Some(r) => str_arg(args, "project")
            .map(str::to_uppercase)
            .or_else(|| r.project.clone())
            .with_context(|| format!("name the project: the token {} has no default project", r.name))
            // A token made before its project changed key still names the old one.
            .and_then(|p| Ok(db.project(&p)?.map(|x| x.key).unwrap_or(p))),
        None => resolve_project(&config, db, str_arg(args, "project"), &server.cwd),
    };

    // A submit that came back to this agent is told before anything else (NIT-212).
    let returned = if name == "next_task" && server.remote.is_none() {
        // Only one of the project asked for: an agent working across projects gets this one's work.
        db.returned_submit(actor.id(), &project(&db)?)?
    } else {
        None
    };
    let mut out = match name {
        "pipeline" => {
            let weeks = args.get("weeks").and_then(Value::as_u64).unwrap_or(4) as usize;
            let tokens = args.get("tokens").and_then(Value::as_bool).unwrap_or(true) && server.remote.is_none();
            json!(nitely_crew::pipeline::read(&db, tokens.then_some(&config), &project(&db)?, weeks, nitely_core::db::now())?)
        }
        "performance" => json!(nitely_crew::performance_query::query(&nitely_core::performance::directory(), &serde_json::from_value(args.clone())?)?),
        "next_task" if returned.is_some() => {
            let job = returned.as_ref().unwrap();
            db.mark_submit_jobs_delivered(&[job.id])?;
            let next = if nitely_core::project_modes::tracking_issue(&db, &job.issue)? {
                "The submit you called came back: fix what it says in the same worktree, commit, and submit again, or finish the change the way the project's own instructions say."
            } else {
                "Your submit came back: fix what it says in the same worktree (start_task with this key if the worktree is gone), commit, and submit again."
            };
            json!({
                "issue": db.issue(&job.issue)?,
                "returned": job.outcome(),
                "job": job.id,
                "worktree": job.worktree,
                "next": next
            })
        }
        "next_task" => {
            let project = project(&db)?;
            match nitely_core::overlap::next_task(&config, &mut db, &project, actor.id(), &[])? {
                Some(nitely_core::overlap::Picked { issue, why }) => {
                    // A Tracking project's Git is its own: no branch, no worktree, no hand-in (NIT-799).
                    let mut out = if nitely_core::project_modes::tracking_issue(&db, &issue.key)? {
                        json!({
                            "issue": issue,
                            "next": "The issue is yours. Do the work where and how the project's own instructions say, report as you go, and close it with update_issue Done and evidence. If you stop before it is done, leave a handoff note."
                        })
                    } else {
                        let root = if server.remote.is_some() { None } else { playbook::repo_for_issue(&config, issue.project.as_deref(), &server.cwd).ok() };
                        let branch = match root {
                            Some(root) => Playbook::load(&root)?.branch_for(&server.vendor, &issue),
                            None => branch_name(&server.vendor, &issue.key, &issue.title),
                        };
                        let next = if nitely_core::overlap::changes_no_repo_files(&issue.body) {
                            format!("Call start_task with this key: it claims the issue and, unless a branch for it was started before, makes no branch or worktree. Then: {} If start_task did make a worktree, work there and submit as usual. Report as you go, and leave a handoff note before you stop.", nitely_core::overlap::OUTSIDE_REPO)
                        } else {
                            "Call start_task with this key for the branch and worktree, work there, report as you go, call submit when it is committed, and leave a handoff note before you stop.".to_string()
                        };
                        json!({
                            "issue": issue,
                            "branch": branch,
                            "next": next
                        })
                    };
                    // Why this one: work in flight holds files a more urgent issue would touch.
                    if let Some(why) = why {
                        out["why"] = json!(why);
                    }
                    // Answers its asker never took, now this agent's to act on (NIT-547).
                    let answers = db.answers_waiting_on(&issue.key)?;
                    if !answers.is_empty() {
                        db.mark_answers_delivered(&answers.iter().map(|a| a.id).collect::<Vec<_>>(), actor.id())?;
                        out["answers"] = json!(answers.iter().map(|a| a.outcome()).collect::<Vec<_>>());
                    }
                    out
                }
                None => {
                    let waiting: Vec<String> = db
                        .list_issues(Some(&project), false)?
                        .into_iter()
                        .filter(|i| i.state == "Todo" && !i.blocked_by.is_empty())
                        .map(|i| format!("{} (blocked by {})", i.key, i.blocked_by.join(", ")))
                        .collect();
                    let message = if let Some(reason) = db.project_focus_wait_reason(&project)? {
                        reason
                    } else if waiting.is_empty() {
                        format!("Nothing in Todo for {project}.")
                    } else {
                        format!("Nothing ready in {project}; waiting on blockers: {}.", waiting.join("; "))
                    };
                    json!({ "issue": null, "message": message })
                }
            }
        }
        "start_task" => {
            let key = req(args, "key")?;
            let issue = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
            let root = playbook::repo_for_issue(&config, issue.project.as_deref(), &server.cwd)?;
            // The agent starting it holds it, so next_task does not hand it to another (NIT-274).
            let take_over = args.get("take_over").and_then(Value::as_bool).unwrap_or(false);
            let took = match &actor {
                // Its own claims also go by its vendor alone: what `nitely issue next --agent` claims as.
                Actor::Agent(id) => db.claim_for_start(&issue.key, id, &[vec![server.agent(), server.vendor.clone()], earlier.clone()].concat(), take_over)?,
                Actor::Human => None,
            };
            let mut started = playbook::start_task(&db, &root, &issue, &server.vendor, &actor)?;
            started.warnings.extend(took);
            let mut out = json!(started);
            // Answers its asker never took, as next_task gives them (NIT-547).
            let answers = db.answers_waiting_on(&issue.key)?;
            if !answers.is_empty() {
                db.mark_answers_delivered(&answers.iter().map(|a| a.id).collect::<Vec<_>>(), actor.id())?;
                out["answers"] = json!(answers.iter().map(|a| a.outcome()).collect::<Vec<_>>());
            }
            out
        }
        "quick_start" => {
            let issue = match str_arg(args, "key") {
                Some(key) => db.issue(key)?.with_context(|| format!("no issue {key}"))?,
                None => {
                    let title = str_arg(args, "title").context("pass the change's title, or the key of its issue")?;
                    let source = if SOURCES.contains(&server.vendor.as_str()) { server.vendor.clone() } else { "claude".into() };
                    let project = project(&db)?;
                    db.create_issue(&nitely_core::quick::new_issue(&project, title, &source), &actor)?
                }
            };
            let root = playbook::repo_for_issue(&config, issue.project.as_deref(), &server.cwd)?;
            let took = match &actor {
                Actor::Agent(id) => db.claim_for_start(&issue.key, id, &[server.agent(), server.vendor.clone()], false)?,
                Actor::Human => None,
            };
            let mut started = nitely_core::quick::start(&db, &root, &issue, &server.vendor, &actor)?;
            started.warnings.extend(took);
            let mut out = json!(started);
            out["next"] = json!(format!("Make the change in {}, then call quick_land with that worktree.", started.worktree));
            out
        }
        "quick_land" => {
            let dir = task_dir(&config, &db, args, &server.cwd)?;
            nitely_core::install::check_current(&config, &dir, env!("NITELY_COMMIT"))?;
            if detached.is_some() {
                json!(nitely_core::quick::land(&mut db, &config, &dir, str_arg(args, "message"), local_only(args), &actor)?)
            } else {
                run_apart(server, session, params, |log, _| {
                    Ok(json!({ "still_running": true, "log": log.to_string_lossy(), "next": format!("The quick land is still running after {}s, in a process of its own that goes on without this call. get_issue shows when it landed or why it stopped.", wait_cap().as_secs()) }))
                })?
            }
        }
        "widen" => {
            let dir = task_dir(&config, &db, args, &server.cwd)?;
            let (worktree, _) = playbook::current_worktree(&dir)?;
            json!(nitely_core::light::widen(&worktree, &keys_arg(args, "paths"))?)
        }
        "run_gate" => {
            let dir = task_dir(&config, &db, args, &server.cwd)?;
            let (worktree, branch_key) = playbook::current_worktree(&dir)?;
            let key = str_arg(args, "key").map(str::to_string).or(branch_key);
            let root = playbook::repo_root(&config, &dir).with_context(|| format!("{dir} is not inside a git repo"))?;
            json!(playbook::run_gate(&db, &root, &worktree, key.as_deref(), &actor)?)
        }
        "run" => {
            let dir = task_dir(&config, &db, args, &server.cwd)?;
            let command = req(args, "command")?;
            if detached.is_some() {
                // Its id as soon as it is queued, where the server looks past the cap.
                let mut said = None;
                json!(nitely_core::lanes::run_in(&config, &db, &dir, str_arg(args, "key"), command, &actor, &mut |r| {
                    if said != Some(r.id) {
                        said = Some(r.id);
                        if let Some(answer) = ANSWER.get() {
                            write_whole(answer, json!({ "queued": r.id }).to_string().as_bytes()).ok();
                        }
                    }
                })?)
            } else {
                run_apart(server, session, params, |log, said| {
                    // Its id once queued, or from its answer if it ended just as the cap passed.
                    let queued = said.as_ref().and_then(|s| s.get("queued").or_else(|| s.pointer("/ok/id"))).and_then(Value::as_i64);
                    let run = match queued {
                        Some(id) => db.lane_run(id)?,
                        None => None,
                    };
                    Ok(match run {
                        Some(r) => {
                            let next = format!("Still {} after {}s: call run_status with id {} (and wait_seconds) for the result.", r.state, wait_cap().as_secs(), r.id);
                            let mut v = json!(r);
                            v["next"] = json!(next);
                            v
                        }
                        None => json!({ "still_running": true, "log": log.to_string_lossy(), "next": format!("Not queued yet after {}s; `nitely lanes` shows it once it is.", wait_cap().as_secs()) }),
                    })
                })?
            }
        }
        "run_status" => match args.get("id").and_then(Value::as_i64) {
            Some(id) => {
                let wait = status_wait(args.get("wait_seconds").and_then(Value::as_u64), wait_cap());
                let issue = db.lane_run(id)?.and_then(|r| r.issue);
                // What it asked to wait, not what this client allows: a capped long wait is no short poll.
                let asked = args.get("wait_seconds").and_then(Value::as_u64).unwrap_or(0).min(600);
                db.record_status_poll(issue.as_deref(), name, actor.id(), asked)?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
                loop {
                    let run = db.lane_run(id)?.with_context(|| format!("no run {id}"))?;
                    let open = run.state == "queued" || run.state == "running";
                    if !open || std::time::Instant::now() >= deadline {
                        let mut out = json!(run);
                        if open && wait > 0 {
                            out["next"] = json!(format!("Still {} after {wait}s: call run_status with id {id} again.", run.state));
                        }
                        break out;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            }
            None => {
                // A look at its last runs is a poll too, about the issue of the newest one.
                let runs = db.lane_runs_by(actor.id(), 5)?;
                db.record_status_poll(runs.first().and_then(|r| r.issue.as_deref()), name, actor.id(), 0)?;
                json!(runs)
            }
        },
        "submit" => {
            let dir = match task_dir(&config, &db, args, &server.cwd) {
                Ok(dir) => dir,
                Err(e) => {
                    // Work outside the repo has no worktree to submit from: say what to do instead.
                    if let Some(issue) = str_arg(args, "key").map(|k| db.issue(k)).transpose()?.flatten() {
                        nitely_core::submit::refuse_outside_repo(&issue, false)?;
                    }
                    return Err(e);
                }
            };
            nitely_core::install::check_current(&config, &dir, env!("NITELY_COMMIT"))?;
            let solution = nitely_core::submit::SolutionSummary::from_fields(str_arg(args, "solution_title"), str_arg(args, "solution_summary"))?;
            let opts = nitely_core::submit::SubmitOptions { dir: &dir, issue_key: str_arg(args, "key"), skip_review: false, local_only: local_only(args), batch: false, solution: solution.as_ref(), solution_commit: None, solution_patch_id: None };
            let runner = nitely_core::submit_job::DetachedProcess { nitely: std::env::current_exe()? };
            nitely_core::submit_job::brief_before(&db, &opts, str_arg(args, "reviewer_note"), &actor)?;
            let job = nitely_core::submit_job::submit_async(&mut db, &config, &opts, &actor, &runner)?;
            if args.get("wait").and_then(Value::as_bool).unwrap_or(false) {
                // The job runs in a process of its own, so it outlives this call and this server;
                // waiting on it here is only waiting.
                let job = nitely_core::submit_job::wait(&db, job.id, wait_cap())?;
                job_json(&db, &job, &actor, detail(args))?
            } else if !job.finished() {
                let to = nitely_core::publication::submit_destination(&db, &opts).map(|to| format!(" It lands into {to}.")).unwrap_or_default();
                json!(format!(
                    "Handed in as submit job {}: the gate and the review run in the background.{to} Pick up other work (next_task), or end your turn: on Claude Code, Nitely wakes you when it ends. Where nothing wakes you, make one submit_status call with job {} and wait_seconds {} at a time, never short polls; the result also comes as a notice on your next nitely call.",
                    job.id,
                    job.id,
                    wait_cap().as_secs()
                ))
            } else {
                job_json(&db, &job, &actor, false)?
            }
        }
        "submit_status" => {
            let job = match (args.get("job").and_then(Value::as_i64), str_arg(args, "key")) {
                (Some(id), _) => db.submit_job(id)?.with_context(|| format!("no submit job {id}"))?,
                (None, Some(key)) => db.latest_submit_job(key)?.with_context(|| format!("{key} has no submit yet"))?,
                (None, None) => bail!("pass the job id submit returned, or the issue key"),
            };
            let seconds = args.get("wait_seconds").and_then(Value::as_u64).unwrap_or(0).min(600).min(wait_cap().as_secs());
            db.record_status_poll(Some(&job.issue), name, actor.id(), args.get("wait_seconds").and_then(Value::as_u64).unwrap_or(0).min(600))?;
            let job = nitely_core::submit_job::wait(&db, job.id, std::time::Duration::from_secs(seconds))?;
            job_json(&db, &job, &actor, detail(args))?
        }
        "land" => {
            let key = req(args, "key")?;
            let issue = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
            let root = playbook::repo_for_issue(&config, issue.project.as_deref(), &server.cwd)?;
            nitely_core::install::check_current(&config, &root.to_string_lossy(), env!("NITELY_COMMIT"))?;
            // Waiting for other issues to land first (NIT-456): the named ones, else the issue's own
            // open blockers; an empty list lands now. A job of its own waits, then lands.
            let after = match (detached, args.get("after").and_then(Value::as_array)) {
                (Some(_), _) => vec![],
                (None, Some(named)) if named.is_empty() => vec![],
                (None, named) => {
                    let named: Vec<String> = named.into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                    nitely_core::land_job::waits_for(&db, key, &named)?
                }
            };
            if !after.is_empty() {
                let job = nitely_core::land_job::enqueue(&db, key, &after, &server.cwd, local_only(args), &actor)?;
                let log = paths::data_dir().join("jobs").join(format!("land-{}.log", job.id));
                let pid = nitely_core::submit_job::spawn_nitely(&std::env::current_exe()?, &["land-job".into(), job.id.to_string()], &root, &log)?;
                nitely_core::land_job::set_pid(&db, job.id, pid)?;
                let job = db.land_job(job.id)?.context("the land job's record went missing")?;
                let to = nitely_core::publication::destination_of(&db, &root, key, job.local_only)?;
                let mut out = json!(job);
                out["next"] = json!(format!(
                    "Handed in: it lands by itself into {to}, once {} {} landed, as a land of yours, and the outcome comes as a notice on your next nitely call. Pick up other work or stop.",
                    after.join(", "),
                    if after.len() == 1 { "has" } else { "have" }
                ));
                out["log"] = json!(log.to_string_lossy());
                out
            } else if detached.is_some() {
                let break_lock = args.get("break_lock").and_then(Value::as_bool).unwrap_or(false);
                let opts = nitely_core::land::LandOptions { dir: &server.cwd, issue_key: key, push: !local_only(args), keep: false, break_lock };
                let landed = json!(nitely_core::land::land(&mut db, &config, &opts, &actor)?);
                if detail(args) { landed } else { brief(&landed) }
            } else {
                run_apart(server, session, params, |log, _| {
                    Ok(json!({ "still_running": true, "log": log.to_string_lossy(), "next": format!("The land of {key} is still running after {}s, in a process of its own that goes on without this call. get_issue {key} shows when it landed or why it stopped.", wait_cap().as_secs()) }))
                })?
            }
        }
        "get_issue" => {
            let key = req(args, "key")?;
            let issue = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
            json!({
                "issue": issue,
                "relations": db.relations(&issue.key)?,
                "timeline": db.timeline(&issue.key)?,
                "asks": db.asks_about(&issue.key)?.into_iter().map(|a| json!({
                    "id": a.id, "url": nitely_core::links::ask_url(a.id),
                    "asked_at": a.asked_at, "question": a.question,
                    "answered_at": a.answered_at, "closed": a.closed
                })).collect::<Vec<_>>(),
                "open_questions": db.open_questions(&issue.key)?,
                "pull_requests": db.prs_for_issue(&issue.key)?,
                "verification": nitely_core::verification::recent(&db, &issue.key)?,
                "verification_timing": if server.remote.is_some() { None } else {
                    playbook::repo_for_issue(&config,issue.project.as_deref(),&server.cwd).ok()
                        .map(|root|nitely_crew::verification_timing::report(&db,&root,&issue.key)).transpose()?
                },
                "verification_health": issue.project.as_deref().map(|p|nitely_core::verification_backstop::project_health(&db,p)).transpose()?,
                "verification_audits": issue.project.as_deref().map(|p|nitely_core::verification_audit::report(&db,p,10)).transpose()?,
                "proposal": db.proposal_for_issue(&issue.key)?,
                "threads": if server.remote.is_some() { None } else { Some(db.thread_links(Some(&issue.key), true)?) }
            })
        }
        "list_issues" => {
            use nitely_core::issues::{kind_and_state_match, parse_time};
            let project = project(&db)?;
            let kinds: Vec<String> = str_arg(args, "kind").map(|k| vec![k.to_string()]).unwrap_or_default();
            let states: Vec<String> = match args.get("states") {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(String::from).collect(),
                Some(Value::String(s)) => s.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                _ => Vec::new(),
            };
            let when = |key: &str| str_arg(args, key).map(|t| parse_time(t).with_context(|| key.to_string())).transpose();
            let (since, before) = (when("closed_since")?, when("closed_before")?);
            if since.is_some() || before.is_some() {
                let closed: Vec<_> = db.closed_issues(&project, since, before, &states)?.into_iter().filter(|c| kind_and_state_match(c.kind.as_deref(), &c.state, &kinds, &[])).collect();
                if detail(args) {
                    json!({ "count": closed.len(), "closed": closed })
                } else {
                    closed_lines(&closed)
                }
            } else {
                let include_closed = args.get("include_closed").and_then(Value::as_bool).unwrap_or(false) || !states.is_empty();
                let label = str_arg(args, "label").and_then(nitely_core::issues::normalize_label);
                let issues: Vec<_> = db
                    .list_issues(Some(&project), include_closed)?
                    .into_iter()
                    .filter(|i| label.as_ref().is_none_or(|l| i.labels.contains(l)) && kind_and_state_match(i.kind.as_deref(), &i.state, &kinds, &states))
                    .collect();
                json!(issues)
            }
        }
        // `test_sweep_guide`, its old name, for agents with older instructions (NIT-558).
        "test_optimize_guide" | "test_sweep_guide" => json!({ "guide": nitely_core::test_sweep::GUIDE, "classify": nitely_core::test_sweep::OPTIMIZE_GUIDE }),
        "test_optimize_propose" => {
            use nitely_core::test_sweep;
            let project = project(&db)?;
            let root = playbook::repo_for_issue(&config, Some(&project), &server.cwd)?;
            let here = std::path::Path::new(&server.cwd);
            let report = test_sweep::Report::read(&here.join(req(args, "report")?))?;
            let classes = test_sweep::read_classes(&here.join(req(args, "classes")?))?;
            let repo = test_sweep::repo_facts(&db, &config, &root)?;
            let record = db.catches_by_test(&project)?;
            let facts = test_sweep::OptimizeFacts {
                slow_seconds: args.get("slow").and_then(Value::as_f64).unwrap_or(2.0),
                tests: &repo.tests,
                ci_commands: &repo.ci_commands,
                has_ci: repo.has_ci,
                has_lanes: repo.has_lanes,
                playbook: repo.target.as_ref(),
                record: &record,
                package: repo.package.as_ref(),
            };
            json!(report.propose(&mut db, &project, str_arg(args, "issue").map(String::from), &classes, &facts, &actor)?)
        }
        "setup_guide" => json!({ "guide": nitely_core::instructions::SETUP_GUIDE }),
        "goals" => match args.get("id").and_then(Value::as_i64) {
            Some(id) => json!(db.goal_detail(id)?),
            None => json!(db.goals(&project(&db)?, args.get("include_closed").and_then(Value::as_bool).unwrap_or(false))?),
        },
        "propose_goal" => {
            for item in args.get("issues").and_then(Value::as_array).into_iter().flatten() {
                no_repo_changes_arg(item).with_context(|| format!("item {}", str_arg(item, "ref").unwrap_or("?")))?;
            }
            let mut plan = nitely_core::goal_plans::GoalPlan {
                sentence: req(args, "sentence")?.into(),
                title: req(args, "title")?.into(),
                outcome: req(args, "outcome")?.into(),
                target_date: str_arg(args, "target_date").map(str::to_string),
                issues: serde_json::from_value(args.get("issues").cloned().unwrap_or(json!([]))).context("issues: each needs ref, title, kind, body and evidence")?,
                existing: keys_arg(args, "existing"),
                existing_blocked_by: serde_json::from_value(args.get("existing_blocked_by").cloned().unwrap_or(json!({}))).context("existing_blocked_by: an object of issue key to refs or keys")?,
                planning_issue: None,
            };
            let project = project(&db)?;
            for item in &mut plan.issues {
                let (level, note) = playbook::project_review_declaration(&config, Some(&project), server.remote.is_none().then_some(server.cwd.as_str()), item.review_level.as_deref().or(Some("standard")), &item.touches)
                    .with_context(|| format!("item {}", item.local_ref))?;
                item.review_level = level;
                item.review_note = note;
            }
            json!(db.propose_goal(&project, &plan, str_arg(args, "planning_issue"), &actor)?)
        }
        "save_goal" => {
            let change = nitely_core::goals::GoalChange {
                title: str_arg(args, "title").map(str::to_string),
                outcome: str_arg(args, "outcome").map(str::to_string),
                // An empty string clears the date, so it is read as given.
                target_date: args.get("target_date").and_then(Value::as_str).map(str::to_string),
                state: str_arg(args, "state").map(str::to_string),
                ..Default::default()
            };
            let id = args.get("id").and_then(Value::as_i64);
            let project = match id {
                Some(_) => String::new(),
                None => project(&db)?,
            };
            json!(db.save_goal(&project, id, &change, &actor)?)
        }
        "goal_branch" => {
            let goal = args.get("goal").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing goal"))?;
            if args.get("on").and_then(Value::as_bool) == Some(false) {
                db.disable_goal_branch(goal, &actor)?;
                json!({ "goal": goal, "goal_url": nitely_core::links::goal_url(goal), "branch": null })
            } else {
                let g = db.goal(goal)?.with_context(|| format!("no goal {goal}"))?;
                let root = playbook::repo_for_issue(&config, Some(&g.project), &server.cwd)?;
                db.enable_goal_branch(goal, &root, str_arg(args, "branch"), args.get("checkpoint_items").and_then(Value::as_i64), &actor)?;
                json!(db.goal(goal)?)
            }
        }
        "checkpoint" => {
            let goal = args.get("goal").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing goal"))?;
            let opened = nitely_core::goal_branch::checkpoint(&mut db, &config, goal, &server.cwd, None, &actor)?;
            // Started as start_task starts any issue: held by this agent.
            if let Actor::Agent(id) = &actor {
                db.claim_for_start(&opened.checkpoint.issue, id, &[server.agent(), server.vendor.clone()], false)?;
            }
            let opened = nitely_core::goal_branch::checkpoint(&mut db, &config, goal, &server.cwd, Some(&server.vendor), &actor)?;
            json!(opened)
        }
        "get_project" => {
            let project = project(&db)?;
            let mut out = json!(db.project_brief(&project)?);
            out["focus"] = json!(db.project_focus(&project)?);
            let mode = db.project_review_mode(&project)?;
            if args.get("workflow").and_then(Value::as_bool).unwrap_or(false) {
                out["workflow"] = json!(match &server.remote {
                    Some(r) => remote_instructions(r),
                    None => nitely_core::instructions::workflow(mode.tracking()).to_string(),
                });
            }
            out["review_mode"] = json!(mode);
            out["publication"] = json!(nitely_core::publication::overview(&db, &config, &project)?);
            out
        }
        "set_project_brief" => {
            let revision = args.get("revision").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing revision: pass the one get_project returned"))?;
            let brief = args.get("brief").and_then(Value::as_str).ok_or_else(|| anyhow!("missing brief"))?;
            json!(db.set_project_brief(&project(&db)?, brief, revision, &actor)?)
        }
        "mark_setup_complete" => json!(db.mark_setup_complete(&project(&db)?, req(args, "sha")?, &actor)?),
        "propose_playbook_change" => {
            let project = project(&db)?;
            let root = playbook::repo_for_issue(&config, Some(&project), &server.cwd)?;
            let normalized = paths::normalize(&root.to_string_lossy());
            let repo = config
                .repos
                .iter()
                .find(|r| paths::normalize(&r.root) == normalized)
                .with_context(|| format!("{} is not connected to Nitely, so it has no playbook Nitely keeps; connect it first", root.display()))?;
            let target = nitely_core::proposals::Target::of(&repo.name, &root);
            let mode = nitely_core::proposals::Mode::parse(str_arg(args, "mode"))?;
            json!(db.propose_playbook_change(&project, &target, mode, req(args, "change")?, req(args, "why")?, &actor)?)
        }
        "file_issue" => {
            let project = project(&db)?;
            let mut new = new_issue(args, &project, &server.vendor)?;
            if let Some((level, note)) = declared_review(&config, Some(&project), server.remote.is_none().then_some(server.cwd.as_str()), args)? {
                new.review_level = level;
                new.review_note = note;
                if new.review_level.is_some() {
                    new.review_source = Some("author".into());
                }
            }
            let before = db.project_labels(&project)?;
            let mut out = json!(db.create_issue(&new, &actor)?);
            if let Some(note) = label_note(&before, &new.labels) {
                out["labels_note"] = json!(note);
            }
            out
        }
        "file_issues" => {
            let project = project(&db)?;
            let list = args.get("issues").and_then(Value::as_array).context("issues must be a list")?;
            nitely_core::issues::check_batch_size(list.len())?;
            let items = list
                .iter()
                .enumerate()
                .map(|(n, item)| {
                    let mut issue = new_issue(item, &project, &server.vendor).with_context(|| format!("item {}", n + 1))?;
                    if let Some((level, note)) = declared_review(&config, Some(&project), server.remote.is_none().then_some(server.cwd.as_str()), item).with_context(|| format!("item {}", n + 1))? {
                        issue.review_level = level;
                        issue.review_note = note;
                        if issue.review_level.is_some() {
                            issue.review_source = Some("author".into());
                        }
                    }
                    Ok(BatchItem { local_ref: str_arg(item, "ref").unwrap_or_default().to_string(), issue, not_duplicates: vec![], distinct_in_batch: false })
                })
                .collect::<Result<Vec<_>>>()?;
            let before = db.project_labels(&project)?;
            let mut out = json!(db.create_issues(&items, &actor)?);
            let given: Vec<String> = items.iter().flat_map(|i| i.issue.labels.clone()).collect();
            if let Some(note) = label_note(&before, &given) {
                out["labels_note"] = json!(note);
            }
            out
        }
        "update_issue" => {
            let key = req(args, "key")?;
            let (add, remove) = (keys_arg(args, "blocked_by"), keys_arg(args, "remove_blocked_by"));
            let owner = str_arg(args, "owner");
            let (add_labels, remove_labels) = (keys_arg(args, "labels"), keys_arg(args, "remove_labels"));
            let goal = args.get("goal").and_then(Value::as_i64);
            let (title, body) = (args.get("title").and_then(Value::as_str), args.get("body").and_then(Value::as_str));
            let priority = args.get("priority").and_then(Value::as_i64);
            let issue = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
            let review = declared_review(&config, issue.project.as_deref(), server.remote.is_none().then_some(server.cwd.as_str()), args)?;
            if let Some((level, _)) = &review {
                if level.is_some() || str_arg(args, "review_level").is_some() {
                    db.check_review_level_change(key, level.as_deref(), &actor)?;
                }
            }
            if str_arg(args, "state").is_none()
                && add.is_empty()
                && remove.is_empty()
                && owner.is_none()
                && add_labels.is_empty()
                && remove_labels.is_empty()
                && goal.is_none()
                && title.is_none()
                && body.is_none()
                && priority.is_none()
                && review.is_none()
            {
                bail!("give a state, title, body, priority, review_level, blocked_by, remove_blocked_by, labels, remove_labels, owner or goal");
            }
            if let Some(p) = priority {
                nitely_core::issues::check_priority(p)?;
            }
            // A mirrored issue, or an empty title or body, is refused before anything changes.
            if title.is_some() || body.is_some() {
                let issue = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
                if issue.origin != "nitely" {
                    bail!("{} is mirrored from {}; change it there", issue.key, issue.origin);
                }
                if title.is_some_and(|t| t.trim().is_empty()) || body.is_some_and(|b| b.trim().is_empty()) {
                    bail!("a title or body cannot be empty");
                }
            }
            // Refuse bad labels and a goal the issue cannot join before anything changes.
            if let Some(goal) = goal {
                db.check_issue_goal(key, Some(goal).filter(|g| *g > 0))?;
            }
            nitely_core::issues::normalize_labels(&add_labels)?;
            nitely_core::issues::normalize_labels(&remove_labels)?;
            if owner.is_some_and(|o| o != "human") {
                bail!("only the human hands their own work back to agents; `ask` them if an agent should do {key}");
            }
            // Check the move first, so a refused move leaves the blockers as they were.
            if let Some(state) = str_arg(args, "state") {
                // A change that reached the integration branch without landing by itself (merged by
                // hand, or in another issue's change) is recorded as landed first (NIT-361).
                if nitely_core::issues::parse_state(state)?.0 == "Done" {
                    if let Ok(root) = playbook::repo_for_issue(&config, issue.project.as_deref(), &server.cwd) {
                        nitely_core::landed_elsewhere::record(&mut db, &root, key, str_arg(args, "evidence"), &actor)?;
                    }
                }
                db.check_move(key, state, str_arg(args, "evidence"), str_arg(args, "reason"), &actor)?;
                db.check_open_asks(key, state)?;
            }
            db.change_blockers(key, &add, &remove, &actor)?;
            // After the blockers, which can still refuse: a refused call changes no text.
            if title.is_some() || body.is_some() {
                db.edit_issue(key, title, body, &actor)?;
            }
            // Naming the files the work will change takes back "Changes no repo files:" (NIT-551).
            if !keys_arg(args, "paths").is_empty() {
                let current = db.issue(key)?.with_context(|| format!("no issue {key}"))?;
                if nitely_core::overlap::changes_no_repo_files(&current.body) {
                    db.edit_issue(key, None, Some(&nitely_core::overlap::without_no_repo_changes(&current.body)), &actor)?;
                }
            }
            if let Some(priority) = priority {
                db.set_priority(key, priority, &actor)?;
            }
            if let Some((level, note)) = review {
                let asked = str_arg(args, "review_level").is_some();
                if level.is_some() || asked {
                    db.set_review_level(key, level.as_deref(), note.as_deref(), &actor)?;
                }
            }
            let mut note = None;
            if !add_labels.is_empty() || !remove_labels.is_empty() {
                let project = db.issue(key)?.and_then(|i| i.project).unwrap_or_default();
                note = label_note(&db.project_labels(&project)?, &add_labels);
                db.change_labels(key, &add_labels, &remove_labels, &actor)?;
            }
            if let Some(owner) = owner {
                db.set_owner(key, owner, &actor)?;
            }
            if let Some(goal) = goal {
                db.set_issue_goal(key, Some(goal).filter(|g| *g > 0), &actor)?;
            }
            let mut out = match str_arg(args, "state") {
                Some(state) => {
                    let mut moved = db.move_issue(key, state, str_arg(args, "evidence"), str_arg(args, "reason"), &actor)?;
                    // A Tracking project's agent takes an issue it was given by name this way, not
                    // with start_task, so the move is what holds it (NIT-799).
                    if moved.state == "In Progress" && moved.claimed_by.is_none() && nitely_core::project_modes::tracking_issue(&db, &moved.key)? {
                        db.claim_for_start(&moved.key, actor.id(), &[], false)?;
                        moved = db.issue(&moved.key)?.with_context(|| format!("no issue {key}"))?;
                    }
                    json!(moved)
                }
                None => json!(db.issue(key)?.with_context(|| format!("no issue {key}"))?),
            };
            if let Some(note) = note {
                out["labels_note"] = json!(note);
            }
            out
        }
        "report" => {
            let text = req(args, "text")?;
            db.record(&NewEvent {
                session_id: session.to_string(),
                vendor: server.vendor.clone(),
                cwd: server.place(),
                kind: "status".into(),
                summary: Some(text.into()),
                state: "working".into(),
            })?;
            if let Some(key) = str_arg(args, "key") {
                // Written by the session the report counts toward, so Activity puts the issue on
                // that Codex thread's lane rather than guessing between threads in one folder.
                db.add_note_from(key, text, "status", &actor, session)?;
                db.renew_claim(key, &server.agent())?;
            }
            json!({ "ok": true })
        }
        "note" => {
            let handoff = args.get("handoff").and_then(Value::as_bool).unwrap_or(false);
            db.add_note(req(args, "key")?, req(args, "text")?, if handoff { "handoff" } else { "note" }, &actor)?;
            // A claim it took under its folder's id, before its calls named its session.
            db.renew_claim(req(args, "key")?, &server.agent())?;
            json!({ "ok": true })
        }
        "ask" => {
            let new = nitely_core::ask_brief::NewAsk::read(args)?;
            let ask = db.create_ask_with(&new.question, &new.options, new.brief.as_ref(), str_arg(args, "key"), Some(&server.place()), &actor)?;
            // Its issue waits in Needs You for the answer, which puts it back (NIT-277).
            db.wait_on_ask(&ask, &actor)?;
            // Show the agent as waiting on the board until it moves on.
            db.record(&NewEvent {
                session_id: session.to_string(),
                vendor: server.vendor.clone(),
                cwd: server.place(),
                kind: "ask".into(),
                summary: Some(format!("Asked: {}", ask.question)),
                state: "waiting".into(),
            })?;
            // Its own link, which opens the question, the answer and the issue (NIT-546).
            let mut out = json!(ask);
            out["url"] = json!(nitely_core::links::ask_url(ask.id));
            if let (Some(p), Some(key)) = (&place, &ask.issue_key) {
                db.link_thread(key, p, actor.id(), None, false)?;
                db.told_decision(ask.id)?;
                out["next"] = json!(format!("Show the person this link in your reply, so they see the question in this thread: [Ask {}]({})", ask.id, nitely_core::links::ask_url(ask.id)));
            }
            out
        }
        "request_acceptance" => {
            // A fresh review checks it first, in the background (NIT-318); the request reaches the
            // person only if the finding still holds.
            let q = nitely_crew::triage::dispute(&db, req(args, "key")?, req(args, "finding")?, req(args, "why")?, Some(&server.place()), &actor)?;
            let q = nitely_crew::triage::start(&mut db, &config, &q, &std::env::current_exe()?)?;
            let f = q.finding.clone().context("a disputed finding's record lost its finding")?;
            db.record(&NewEvent {
                session_id: session.to_string(),
                vendor: server.vendor.clone(),
                cwd: server.place(),
                kind: "ask".into(),
                summary: Some(format!("Asked to accept a finding: {}", f.text)),
                // The question holds the land, not the agent (NIT-568).
                state: "working".into(),
            })?;
            let mut v = triage_json(&db, &q, &actor)?;
            if !q.finished() {
                v["next"] = json!(nitely_crew::triage::DISPUTED_NEXT);
            }
            v
        }
        "updates" => {
            let project = project(&db)?;
            let whole = str_arg(args, "scope") == Some("project");
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 200) as usize;
            let digest = nitely_core::updates::read(&db, actor.id(), &[project], whole, limit)?;
            json!({ "lines": digest.lines, "more": digest.more, "text": digest.block().unwrap_or_else(|| "Nothing new since you last looked.".into()) })
        }
        "get_answer" => {
            let id = args.get("id").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing id"))?;
            let ask = db.ask(id)?.with_context(|| format!("no ask {id}"))?;
            // Read by its asker here, so it is not told again as a notice.
            if ask.answer.is_some() && ([actor.id(), server.agent().as_str()].contains(&ask.asked_by.as_str()) || earlier.contains(&ask.asked_by)) {
                db.mark_answers_delivered(&[ask.id], actor.id())?;
            }
            let ask = db.ask(id)?.with_context(|| format!("no ask {id}"))?;
            let mut out = match &ask.closed {
                // Its issue closed first: nothing to wait for.
                Some(why) => json!({ "id": ask.id, "url": nitely_core::links::ask_url(ask.id), "question": ask.question, "answer": null, "closed": why }),
                // Its link (NIT-546), and who the answer reached and when (NIT-547).
                None => json!({ "id": ask.id, "url": nitely_core::links::ask_url(ask.id), "question": ask.question, "answer": ask.answer, "answered_at": ask.answered_at, "delivered_to": ask.delivered_to, "delivered_at": ask.delivered_at }),
            };
            let records = db.reconciliations(ask.id)?;
            if !records.is_empty() {
                out["reconciliations"] = json!(records);
            }
            out
        }
        "reconcile_ask" => {
            let id = args.get("id").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing id"))?;
            let said_at = match args.get("said_at") {
                Some(Value::Number(n)) => Some(n.as_i64().context("said_at is not a time")?),
                _ => str_arg(args, "said_at").map(|t| nitely_core::issues::parse_time(t).context("said_at")).transpose()?,
            };
            json!(db.reconcile_ask(
                &nitely_core::reconcile::Reconcile {
                    ask: id,
                    key: req(args, "key")?.into(),
                    outcome: req(args, "outcome")?.into(),
                    decision: req(args, "decision")?.into(),
                    scope: req(args, "scope")?.into(),
                    source_thread: req(args, "source_thread")?.into(),
                    said_at,
                    original_wording: str_arg(args, "original_wording").map(str::to_string),
                    evidence: req(args, "evidence")?.into(),
                    replaces: args.get("replaces").and_then(Value::as_i64),
                },
                &actor,
            )?)
        }
        "reopen_ask" => {
            let record = args.get("record").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing record"))?;
            json!(db.reopen_ask(record, req(args, "key")?, req(args, "reason")?, &actor)?)
        }
        "triage" => {
            let q = nitely_crew::triage::ask(&db, req(args, "question")?, str_arg(args, "key"), Some(&server.place()), &actor)?;
            let q = nitely_crew::triage::start(&mut db, &config, &q, &std::env::current_exe()?)?;
            triage_json(&db, &q, &actor)?
        }
        "get_triage" => {
            let id = args.get("id").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing id"))?;
            let seconds = args.get("wait_seconds").and_then(Value::as_u64).unwrap_or(0).min(600);
            let q = nitely_crew::triage::wait(&db, id, std::time::Duration::from_secs(seconds))?;
            triage_json(&db, &q, &actor)?
        }
        "link_thread" => {
            use nitely_core::host_threads::{Place, T3};
            let issue = db.issue(req(args, "key")?)?.with_context(|| format!("no issue {}", req(args, "key").unwrap_or_default()))?;
            let host = T3::find();
            let place = match (str_arg(args, "thread"), &host, place.clone()) {
                (Some(thread), Some(h), _) => Place { environment: nitely_core::host_threads::Host::environment(h).to_string(), thread: thread.to_string() },
                (None, _, Some(p)) => p,
                (Some(_), None, _) => bail!("T3 Code is not installed on this machine, so there is no thread to link. Use the issue's link: {}", issue.url),
                (None, _, None) => bail!("Nitely cannot tell which T3 thread this is: pass thread, from T3CODE_THREAD_ID in your shell. Outside T3 Code, use the issue's link: {}", issue.url),
            };
            if args.get("unlink").and_then(Value::as_bool).unwrap_or(false) {
                json!({ "unlinked": db.unlink_thread(&issue.key, &place)?, "key": issue.key })
            } else {
                let mut link = db.link_thread(&issue.key, &place, actor.id(), str_arg(args, "url"), true)?;
                if let Some(said) = str_arg(args, "native_link") {
                    db.set_native_link(link.id, match said { "accepted" => true, "rejected" => false, other => bail!("native_link is accepted or rejected, not {other}") })?;
                    link.native_link = Some(said.into());
                }
                let next = match link.native_link.as_deref() {
                    Some("rejected") => "T3's tracker does not take a loopback link: use the Markdown link in your reply, and do not call link_issue for it.",
                    Some(_) => "T3's tracker takes this link: link_issue with the url also shows it as a badge.",
                    None => "Use the Markdown link in your reply. link_issue may refuse the url; if it does, call link_thread once more with native_link \"rejected\".",
                };
                json!({ "markdown": format!("[{}]({})", link.issue_key, link.issue_url), "link": link, "messages": thread_mode(&config), "next": next })
            }
        }
        "thread_events" => {
            let id = || args.get("id").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing id"));
            match str_arg(args, "action").unwrap_or("list") {
                "list" => json!({ "events": db.thread_deliveries(str_arg(args, "key"), args.get("all").and_then(Value::as_bool).unwrap_or(false))?, "messages": thread_mode(&config) }),
                "dismiss" => {
                    db.dismiss_delivery(id()?)?;
                    json!({ "ok": true })
                }
                "snooze" => {
                    db.snooze_delivery(id()?, args.get("minutes").and_then(Value::as_i64).context("missing minutes")?)?;
                    json!({ "ok": true })
                }
                "retry" => {
                    nitely_core::host_threads::retry(&config, &db, id()?)?;
                    json!({ "ok": true, "next": "The next round (within a minute, while the app runs) tries it once, if its thread still allows it." })
                }
                other => bail!("thread_events has no action {other}"),
            }
        }
        other => bail!("unknown tool {other}"),
    };
    // The issue just taken up is linked to the thread that took it (NIT-805). A link is an extra:
    // it never fails the work.
    if let (Some(p), true) = (&place, matches!(name, "start_task" | "next_task" | "quick_start")) {
        let key = out.pointer("/issue/key").or_else(|| out.get("issue")).and_then(Value::as_str).or_else(|| str_arg(args, "key")).map(str::to_string);
        if let Some(key) = key {
            if let Err(e) = db.link_thread(&key, p, actor.id(), None, false) {
                eprintln!("nitely: linking {key} to its thread: {e:#}");
            }
        }
    }
    // Submits of this agent's that finished since its last call: one line each (NIT-212).
    if server.remote.is_none() && out.is_object() {
        let done = db.undelivered_submit_jobs(actor.id())?;
        if !done.is_empty() {
            db.mark_submit_jobs_delivered(&done.iter().map(|j| j.id).collect::<Vec<_>>())?;
            out["notices"] = json!(done.iter().map(|j| j.outcome()).collect::<Vec<_>>());
        }
        // Lands that waited for other issues (NIT-456): how each went, told once.
        let landed = db.undelivered_land_jobs(actor.id())?;
        if !landed.is_empty() {
            db.mark_land_jobs_delivered(&landed.iter().map(|j| j.id).collect::<Vec<_>>())?;
            let mut notices = out.get("notices").and_then(Value::as_array).cloned().unwrap_or_default();
            notices.extend(landed.iter().map(|j| json!(j.outcome())));
            out["notices"] = json!(notices);
        }
        // Triage's answers to this agent's questions (NIT-245), told once.
        let answered = db.undelivered_triage(actor.id())?;
        if !answered.is_empty() {
            db.mark_triage_delivered(&answered.iter().map(|q| q.id).collect::<Vec<_>>())?;
            let mut notices = out.get("notices").and_then(Value::as_array).cloned().unwrap_or_default();
            notices.extend(answered.iter().map(|q| json!(q.outcome())));
            out["notices"] = json!(notices);
        }
    }
    // The person's answers to this agent's asks (NIT-277), told once, to a remote agent too: its
    // asks are its own.
    if out.is_object() {
        let me = server.agent();
        let askers: Vec<&str> = [actor.id(), me.as_str()].into_iter().chain(earlier.iter().map(String::as_str)).collect();
        let answers = db.undelivered_answers(&askers)?;
        if !answers.is_empty() {
            db.mark_answers_delivered(&answers.iter().map(|a| a.id).collect::<Vec<_>>(), actor.id())?;
            let mut notices = out.get("notices").and_then(Value::as_array).cloned().unwrap_or_default();
            notices.extend(answers.iter().map(|a| json!(a.outcome())));
            out["notices"] = json!(notices);
        }
    }
    Ok(out)
}

/// Whether the app messages linked threads here, in words.
fn thread_mode(config: &Config) -> &'static str {
    use nitely_core::host_threads::Mode;
    match config.thread_delivery {
        Some(Mode::Send) => "send: an idle thread is told when its question is answered",
        Some(Mode::Observe) => "observe: threads are looked at, never written to",
        None => "off: a thread hears its news when it next connects or calls Nitely",
    }
}

/// A triage question as triage and get_triage return it. An answered one is told to its asker
/// here, so it is not repeated as a notice.
fn triage_json(db: &Db, q: &nitely_crew::triage::Question, actor: &nitely_core::issues::Actor) -> Result<Value> {
    if q.finished() && q.asked_by == actor.id() {
        db.mark_triage_delivered(&[q.id])?;
    }
    let mut v = json!(q);
    v["outcome"] = json!(q.outcome());
    if !q.finished() {
        v["next"] = json!(nitely_crew::triage::ASKED_NEXT);
    }
    Ok(v)
}

/// A submit job as submit and submit_status return it. A finished one is told to its submitter
/// here, so it is not repeated as a notice.
/// Whether the call asked for the full record (`detail`) rather than the short result (NIT-697).
/// Closed issues as one line each, newest first, within `CLOSED_CHARS`; what does not fit is
/// counted, with how to see it (NIT-720).
fn closed_lines(closed: &[nitely_core::issues::ClosedIssue]) -> Value {
    let mut lines = Vec::new();
    let mut used = 0;
    for c in closed {
        let full = c.line();
        let line = match full.char_indices().nth(120) {
            Some((i, _)) => format!("{}…", &full[..i]),
            None => full,
        };
        if used + line.len() > CLOSED_CHARS {
            break;
        }
        used += line.len() + 4;
        lines.push(line);
    }
    let mut out = json!({ "count": closed.len(), "closed": lines, "links": nitely_core::links::issue_url("KEY") });
    if lines.len() < closed.len() {
        out["more"] = json!(format!(
            "{} older not shown: narrow closed_since or closed_before, filter by kind or states, or pass detail: true for all of them",
            closed.len() - lines.len()
        ));
    }
    out
}

/// The most a closed listing answers with by default, in line characters (the NIT-697 budget).
const CLOSED_CHARS: usize = 1800;

fn detail(args: &Value) -> bool {
    args.get("detail").and_then(Value::as_bool).unwrap_or(false)
}

/// How many lines of a failed gate step's output the short result keeps, and at most how many
/// characters of them (log lines can be long: forty of them alone would break the 2k answer).
const FAILED_TAIL: usize = 40;
const FAILED_CHARS: usize = 1_000;
/// At most how many characters of an error the short result keeps.
const ERROR_CHARS: usize = 500;

/// The last `max` characters of `s`, cut at a character boundary, marked when cut.
fn last_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    format!("…{}", s.chars().skip(n - max).collect::<String>())
}

/// The first `max` characters of `s`, marked when cut.
fn first_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    format!("{}… (`detail` gives it in full)", s.chars().take(max).collect::<String>())
}

/// Whether the call asks to keep the change on this computer. It only narrows: the project's
/// own setting holds whatever a call says.
fn local_only(args: &Value) -> bool {
    args.get("local_only").and_then(Value::as_bool).unwrap_or(false)
}

/// A submit's or a land's result as the agent acts on it (NIT-697): its state, the review's
/// verdict and every finding in full, `next`, and of the gate only whether it passed, or the step
/// that failed with the end of its output. A land inside a submit gets the same, without the
/// issue again. Each poll's answer is added to the agent's context, so nothing is said twice:
/// `detail` gives the full record.
fn brief(result: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["issue", "state", "landed", "head", "pushed", "destination", "pr_url", "pr_error", "error", "conflicts", "warnings", "unblocked", "next"] {
        match result.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) if a.is_empty() => {}
            Some(Value::String(s)) if key.ends_with("error") => {
                out.insert(key.into(), json!(first_chars(s, ERROR_CHARS)));
            }
            Some(v) => {
                out.insert(key.into(), v.clone());
            }
        }
    }
    if let Some(review) = result.get("review").filter(|r| r.is_object()) {
        let mut r = serde_json::Map::new();
        for key in ["reviewer", "verdict", "findings", "outside"] {
            if let Some(v) = review.get(key).filter(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty())) {
                r.insert(key.into(), v.clone());
            }
        }
        out.insert("review".into(), Value::Object(r));
    }
    if let Some(gate) = result.get("gate").filter(|g| g.is_object()) {
        out.insert("gate".into(), brief_gate(gate));
    }
    if let Some(land) = result.get("land").filter(|l| l.is_object()) {
        let mut land = brief(land);
        land.as_object_mut().map(|l| l.remove("issue"));
        out.insert("land".into(), land);
    }
    Value::Object(out)
}

/// A gate as `brief` tells it: passed (with how many steps flaked, if any), skipped and why, or
/// the first step that failed with the last `FAILED_TAIL` lines of its output, `FAILED_CHARS` at most.
fn brief_gate(gate: &Value) -> Value {
    if let Some(why) = gate["skipped"].as_str() {
        return json!({ "passed": false, "skipped": why });
    }
    let flaked = gate["flaked"].as_array().map_or(0, Vec::len);
    if gate["passed"].as_bool().unwrap_or(false) {
        return if flaked > 0 { json!({ "passed": true, "flaked": flaked }) } else { json!({ "passed": true }) };
    }
    let results = gate["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(failed) = results.iter().find(|r| !r["ok"].as_bool().unwrap_or(true) && !r["skipped"].as_bool().unwrap_or(false)) else {
        return json!({ "passed": false });
    };
    let output = failed["output"].as_str().unwrap_or("");
    let lines: Vec<&str> = output.lines().collect();
    let tail = last_chars(&lines[lines.len().saturating_sub(FAILED_TAIL)..].join("\n"), FAILED_CHARS);
    let mut out = json!({ "passed": false, "failed": failed["step"].as_str().or(failed["command"].as_str()), "output": tail });
    if failed["timed_out"].as_bool().unwrap_or(false) {
        out["timed_out"] = json!(true);
    }
    out
}

/// A submit job for the agent (NIT-697): one line while it is queued or running; once it finished,
/// `brief` of what submit returned, or why it stopped. `detail` gives the full record.
fn job_json(db: &Db, job: &nitely_core::submit_job::Job, actor: &nitely_core::issues::Actor, detail: bool) -> Result<Value> {
    if job.finished() && job.requested_by == actor.id() {
        db.mark_submit_jobs_delivered(&[job.id])?;
    }
    if !detail {
        return Ok(short_job(job, nitely_core::db::now(), wait_cap().as_secs()));
    }
    let mut v = json!(job);
    v["outcome"] = json!(job.outcome());
    v["next"] = match (&job.result, job.state.as_str()) {
        (Some(r), _) => r["next"].clone(),
        (None, "queued" | "running") => json!(nitely_core::submit_job::QUEUED_NEXT),
        (None, _) => json!("Fix what stopped it, commit, and submit again."),
    };
    v["log"] = json!(nitely_core::submit_job::log_path(job.id).to_string_lossy());
    Ok(v)
}

/// `job_json`'s short form, at time `now`.
fn short_job(job: &nitely_core::submit_job::Job, now: i64, cap: u64) -> Value {
    if !job.finished() {
        let since = now - job.started_at.unwrap_or(job.queued_at);
        return json!(format!(
            "Submit job {} of {} is {} ({} s so far). On Claude Code, end your turn and Nitely wakes you when it ends. Otherwise call submit_status with job {} and wait_seconds {cap}: one long wait costs less than many short ones. The result also comes as a notice on your next nitely call.",
            job.id, job.issue, job.state, since.max(0), job.id
        ));
    }
    let log = nitely_core::submit_job::log_path(job.id).to_string_lossy().into_owned();
    match &job.result {
        Some(result) => {
            let mut v = brief(result);
            v["job"] = json!(job.id);
            v["log"] = json!(log);
            v
        }
        None => json!({
            "job": job.id,
            "issue": job.issue,
            "state": job.state,
            "error": job.error,
            "next": if job.state == "superseded" { "A newer submit of this issue replaced it." } else { "Fix what stopped it, commit, and submit again." },
            "log": log,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_status_waits_what_it_was_asked_within_ten_minutes_and_the_cap() {
        assert_eq!(status_wait(None, Duration::from_secs(300)), 0);
        assert_eq!(status_wait(Some(30), Duration::from_secs(300)), 30);
        assert_eq!(status_wait(Some(9999), Duration::from_secs(3600)), 600);
        assert_eq!(status_wait(Some(600), Duration::from_secs(3)), 3);
    }

    #[test]
    fn an_older_server_forwards_to_a_whole_new_build_and_waits_in_vain_once() {
        let built: Stamp = (7, SystemTime::UNIX_EPOCH);
        assert_eq!(install_poll(true, Some(built), Some(built), true), InstallPoll::Forward, "a new build wins, even late");
        assert_eq!(install_poll(false, Some(built), None, false), InstallPoll::Wait);
        assert_eq!(install_poll(false, Some(built), None, true), InstallPoll::GiveUp { remember: true });
        assert_eq!(install_poll(false, Some(built), Some(built), false), InstallPoll::GiveUp { remember: false }, "no second wait for the same build");
        assert_eq!(install_poll(false, None, None, false), InstallPoll::Wait, "an unreadable path is never the one waited for");
    }

    #[test]
    fn a_cancelled_call_goes_unanswered_and_its_id_is_free_again() {
        let mut calls = Calls::default();
        calls.cancel("7");
        calls.start("7");
        assert!(calls.end("7"), "a cancel before the call ran marks nothing");
        calls.start("4");
        calls.cancel("4");
        assert!(!calls.end("4"), "cancelled while running: no answer");
        calls.start("4");
        assert!(calls.end("4"), "the same id again is a new call");
    }

    #[test]
    fn the_sweep_removes_only_day_old_answers_and_logs_of_calls_apart() {
        let jobs = paths::unique_temp("nitely-apart-sweep", "");
        std::fs::create_dir_all(&jobs).unwrap();
        let day_ago = SystemTime::now() - Duration::from_secs(APART_KEPT_SECS + 60);
        for (name, old) in [("mcp-land-1-1.json", true), ("mcp-land-1-1.log", true), ("mcp-run-1-2.log", false), ("12.log", true)] {
            let f = std::fs::File::create(jobs.join(name)).unwrap();
            if old {
                f.set_modified(day_ago).unwrap();
            }
        }
        sweep_apart(&jobs);
        let mut left: Vec<String> = std::fs::read_dir(&jobs).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["12.log", "mcp-run-1-2.log"], "a submit job's log and a recent call's stay");
        std::fs::remove_dir_all(jobs).ok();
    }

    #[test]
    fn a_new_label_names_the_ones_in_use() {
        let before = vec![("roku".to_string(), 4), ("tizen".to_string(), 2)];
        assert_eq!(label_note(&before, &["Roku".into(), "tizen".into()]), None, "known labels need no note");
        let note = label_note(&before, &["roku-tv".into()]).unwrap();
        assert!(note.contains("New label for this project: roku-tv.") && note.contains("Close to labels it already uses: roku;"), "{note}");
        assert!(note.contains("In use: roku (4), tizen (2)."), "{note}");
        assert!(label_note(&[], &["ios".into()]).unwrap().starts_with("New label for this project: ios."));
    }

    #[test]
    fn the_setup_guide_names_only_tools_that_exist() {
        let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        let guide = nitely_core::instructions::SETUP_GUIDE;
        for tool in ["get_project", "propose_playbook_change", "propose_goal", "ask", "file_issues", "list_issues", "set_project_brief", "mark_setup_complete", "note"] {
            assert!(guide.contains(&format!("`{tool}`")), "the guide uses {tool}");
            assert!(names.contains(&tool.to_string()), "{tool} is a tool");
        }
        assert!(names.contains(&"setup_guide".to_string()));
    }

    #[test]
    fn initialize_negotiates_and_detects_vendor() {
        let mut s = Server { vendor: "agent".into(), cwd: "/w".into(), exe: None, remote: None };
        let r = handle(
            &mut s,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                     "params": { "protocolVersion": "2025-03-26", "clientInfo": { "name": "claude-code" } } }),
        )
        .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(s.vendor, "claude");
        assert!(handle(&mut s, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let tools = handle(&mut s, &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        assert!(tools["result"]["tools"].as_array().unwrap().len() >= 8);
    }

    #[test]
    fn a_call_answers_within_the_timeout_its_client_gives_it() {
        // Codex's default tool timeout is 60 s; Claude Code's idle timeout is 30 minutes (NIT-314).
        assert!(cap_for("codex") < 60 && cap_for("cursor") < 60 && cap_for("agent") < 60);
        assert_eq!(cap_for("claude"), 600);
    }

    /// NIT-720: "what got done since X" answers within the NIT-697 budget by default, newest first,
    /// and says how many older ones it left out and how to see them.
    #[test]
    fn a_closed_listing_fits_the_budget_and_counts_what_it_left_out() {
        let closed: Vec<_> = (0..200)
            .map(|n| nitely_core::issues::ClosedIssue {
                key: format!("APP-{}", 200 - n),
                title: "A title long enough to be cut where a line would run past its share of the budget".repeat(2),
                state: "Done".into(),
                kind: Some("feature".into()),
                priority: 2,
                labels: vec!["ui".into()],
                goal: Some(3),
                closed_at: 1_793_000_000 - n,
                landed: Some("main@7aaf3e13".into()),
                url: String::new(),
                body: "why".repeat(500),
                evidence: "shown".into(),
                done: true,
            })
            .collect();
        let out = closed_lines(&closed);
        assert!(out.to_string().len() < 2000 + 400, "{}", out.to_string().len());
        let shown = out["closed"].as_array().unwrap();
        assert!(shown[0].as_str().unwrap().starts_with("APP-200 Done "), "{out}");
        assert_eq!(out["count"], 200);
        assert!(out["more"].as_str().unwrap().starts_with(&format!("{} older", 200 - shown.len())), "{out}");
        assert!(closed_lines(&closed[..2]).get("more").is_none());
    }

    /// NIT-697: a finished submit says each thing once: its state, every finding in full, `next`,
    /// and for a failed gate only the failing step's last 40 lines; the land inside it too.
    #[test]
    fn a_finished_submit_answers_short_and_says_nothing_twice() {
        let long: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        let gate = json!({ "passed": false, "commit": "abc", "flaked": [], "results": [
            { "command": "cargo build", "ok": true, "seconds": 9, "output": "x".repeat(5000), "skipped": false },
            { "command": "cargo test --jobs 8", "step": "cargo test --jobs {jobs}", "ok": false, "seconds": 9, "output": long, "skipped": false },
            { "command": "npm test", "ok": false, "seconds": 0, "output": "skipped", "skipped": true }
        ] });
        let finding = json!({ "priority": 1, "text": "y".repeat(900), "carried": false });
        let result = json!({
            "issue": "APP-1", "state": "In Progress", "next": "Fix it.", "pr_url": null, "pr_error": null,
            "verification": { "big": "z".repeat(3000) }, "solution": { "summary": "s".repeat(1500) },
            "review": { "reviewer": "codex", "verdict": "fail", "findings": [finding.clone()], "outside": [], "summary": "y".repeat(900), "tokens": 9 },
            "gate": gate.clone(),
            "land": { "issue": "APP-1", "landed": false, "conflicts": [], "warnings": [], "gate": gate, "error": "the gate failed" }
        });
        let b = brief(&result);
        assert_eq!(b["review"]["findings"][0], finding);
        assert!(b["review"].get("summary").is_none() && b["review"].get("outside").is_none());
        assert_eq!(b["gate"]["failed"], "cargo test --jobs {jobs}");
        let out = b["gate"]["output"].as_str().unwrap();
        assert!(out.starts_with("line 61\n") && out.ends_with("line 100"), "{out}");
        assert_eq!(b["land"]["error"], "the gate failed");
        assert!(b["land"].get("issue").is_none() && b.get("verification").is_none() && b.get("solution").is_none() && b.get("pr_url").is_none());
        assert!(b.to_string().len() < 2000 + 900 + 2 * 400, "{}", b.to_string().len());
        assert_eq!(brief_gate(&json!({ "passed": true, "flaked": [{}], "results": [] })), json!({ "passed": true, "flaked": 1 }));
        // Long log lines and a long error stay inside the 2k answer too (NIT-714): the end of the
        // output, where the failure is, and the start of the error.
        let wide: String = (1..=100).map(|i| format!("{i:03} {}\n", "w".repeat(96))).collect();
        let wide_gate = json!({ "passed": false, "results": [{ "command": "cargo test", "ok": false, "output": wide }] });
        let b = brief(&json!({ "issue": "APP-1", "error": "e".repeat(5000), "gate": wide_gate }));
        let out = b["gate"]["output"].as_str().unwrap();
        assert!(out.chars().count() <= FAILED_CHARS + 1 && out.ends_with(&format!("100 {}", "w".repeat(96))), "{out}");
        assert!(b.to_string().len() < 2000, "{}", b.to_string().len());

        let job = |state: &str| nitely_core::submit_job::Job {
            id: 7,
            issue: "APP-1".into(),
            state: state.into(),
            queued_at: 100,
            started_at: Some(160),
            result: (state == "done").then(|| result.clone()),
            worktree: String::new(),
            branch: String::new(),
            head: String::new(),
            solution: None,
            solution_patch_id: None,
            requested_by: String::new(),
            skip_review: false,
            local_only: false,
            ended_at: None,
            pid: None,
            detached: true,
            error: None,
            delivered_at: None,
        };
        let running = short_job(&job("running"), 400, 600);
        assert!(running.as_str().is_some_and(|s| !s.contains('\n') && s.contains("240 s") && s.contains("wait_seconds 600")), "{running}");
        let done = short_job(&job("done"), 400, 600);
        assert_eq!((done["job"].as_i64(), done["state"].as_str()), (Some(7), Some("In Progress")));
    }

    #[test]
    fn codex_calls_count_toward_their_thread() {
        // What Codex 0.163 sends with each tool call (seen with a probe server).
        let call = json!({ "name": "report", "_meta": { "threadId": "01a1-t1", "x-codex-turn-metadata": { "thread_id": "01a1-t1" } } });
        let s = Server { vendor: "codex".into(), cwd: r"C:\Code\App".into(), exe: None, remote: None };
        assert_eq!(s.session(&call), "codex:01a1-t1", "the id the turn-end hook reports");
        let older = json!({ "name": "report", "_meta": { "x-codex-turn-metadata": { "thread_id": "t2" } } });
        assert_eq!(s.session(&older), "codex:t2");
        // The agent id is the folder as paths::normalize spells it: lowercase only on Windows.
        let folder = nitely_core::paths::normalize(r"C:\Code\App");
        assert_eq!(s.session(&json!({ "name": "report" })), format!("codex:{folder}"), "no thread: the agent id");
        let claude = Server { vendor: "claude".into(), ..s };
        assert_eq!(claude.session(&call), format!("claude:{folder}"), "only Codex threads");
    }

    #[test]
    fn claude_calls_act_as_the_session_that_made_them() {
        let dir = nitely_core::paths::unique_temp("nitely-mcp-session", "");
        let mut db = Db::open(&dir.join("t.db")).unwrap();
        let open = |db: &mut Db, id: &str, state: &str| {
            db.record(&NewEvent { session_id: id.into(), vendor: "claude".into(), cwd: r"C:\Code\App".into(), kind: "tool".into(), summary: None, state: state.into() }).unwrap();
        };
        open(&mut db, "claude:s-one", "working");
        open(&mut db, "claude:s-old", "ended");
        // The PreToolUse hook noted which session made the call; the call carries its tool use id.
        db.note_tool_call("toolu_01", "claude:s-one").unwrap();
        let s = Server { vendor: "claude".into(), cwd: r"C:\Code\App".into(), exe: None, remote: None };
        let call = |id: &str| json!({ "name": "report", "_meta": { "claudecode/toolUseId": id } });
        assert_eq!(s.claude_session(&call("toolu_01"), &db, None).as_deref(), Some("claude:s-one"));
        // Not noted (hooks older than this): the session Claude Code named, while it is open.
        assert_eq!(s.claude_session(&call("toolu_02"), &db, Some("s-one")).as_deref(), Some("claude:s-one"));
        assert_eq!(s.claude_session(&call("toolu_02"), &db, Some("s-old")), None, "a session /clear ended");
        assert_eq!(s.claude_session(&call("toolu_02"), &db, None), None, "then the folder's id, as before");
        let codex = Server { vendor: "codex".into(), cwd: r"C:\Code\App".into(), exe: None, remote: None };
        assert_eq!(codex.claude_session(&call("toolu_01"), &db, None), None);
        assert_eq!(s.actor_for("claude:s-one").id(), "claude:s-one");
        drop(db);
        std::fs::remove_dir_all(dir).ok();
    }
}
