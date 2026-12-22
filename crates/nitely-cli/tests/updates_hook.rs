//! The UserPromptSubmit hook adds the session's unread updates to its prompt, through the real
//! `nitely hook claude` (NIT-562): told once, and then nothing until something new happens. And what
//! an agent is told about how to work, over the hook and the MCP server together (NIT-799).

use nitely_core::issues::{Actor, NewIssue};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn a_prompt_hears_its_own_send_back_and_the_reviewer_settings_once() {
    let base = nitely_core::paths::unique_temp("nitely-updates-hook", "");
    std::fs::create_dir_all(&base).unwrap();
    let mut db = nitely_core::Db::open(&base.join("nitely.db")).unwrap();
    db.create_project("APP", "App").unwrap();
    let me = Actor::Agent("claude:s1".into());
    let issue = db
        .create_issue(&NewIssue { project: "APP".into(), title: "Footer link".into(), kind: "feature".into(), body: "b".into(), evidence: "e".into(), source: "claude".into(), allow_similar: true, ..Default::default() }, &me)
        .unwrap();
    // A background submit records the review's verdict under the session that submitted it.
    db.log_event(&me, Some(&issue.key), None, "submit", "Review by codex requested changes. Pull request: x").unwrap();
    db.log_event(&Actor::Human, None, None, "reviewer_settings_changed", "Review settings for app: Saved.").unwrap();

    let prompt = || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_nitely")).args(["hook", "claude"]).current_dir(&base).env("NITELY_HOME", &base).env_remove("NITELY_UPDATES_SCOPE").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let input = serde_json::json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": base.to_string_lossy(), "prompt": "go on" });
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let first = prompt();
    let added: serde_json::Value = serde_json::from_str(first.lines().find(|l| l.contains("additionalContext")).unwrap_or_else(|| panic!("no context added: {first}"))).unwrap();
    let text = added["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(text.contains(&format!("{}: the review asked for changes", issue.key)), "{text}");
    assert!(text.contains("The person changed the reviewer settings"), "{text}");
    assert!(!prompt().contains("additionalContext"), "told once");
    drop(db);
    std::fs::remove_dir_all(base).ok();
}

/// NIT-799: in a Tracking project the hook, the MCP instructions, the tools and next_task together
/// give the workflow once and never send the agent to a worktree or a hand-in. The same project on a
/// managed mode gets the managed flow everywhere, from the next session and the next call.
#[test]
fn a_tracking_project_is_told_the_board_once_and_a_managed_one_its_whole_flow() {
    use nitely_core::project_modes::{Mode, Options};
    use serde_json::{json, Value};
    let base = nitely_core::paths::unique_temp("nitely-tracking-told", "");
    let (home, repo) = (base.join("home"), base.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    nitely_core::connect::init_repo(&repo.to_string_lossy()).unwrap();
    std::fs::write(home.join("config.json"), json!({ "repos": [{ "name": "app", "root": repo.to_string_lossy(), "project": "APP", "integration_branch": "main" }] }).to_string()).unwrap();
    let mut db = nitely_core::Db::open(&home.join("nitely.db")).unwrap();
    db.create_project("APP", "App").unwrap();
    for title in ["Compare the vendors", "Write the summary", "Collect the sources"] {
        db.create_issue(&NewIssue { project: "APP".into(), title: title.into(), kind: "feature".into(), body: "b".into(), evidence: "e".into(), source: "claude".into(), allow_similar: true, ..Default::default() }, &Actor::Human).unwrap();
    }
    let mut set = |mode| {
        let revision = db.project_review_mode("APP").unwrap().revision;
        db.set_project_review_mode("APP", mode, Options::default(), revision, &Actor::Human).unwrap();
    };
    let run = |args: &[&str], input: String| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_nitely")).args(args).current_dir(&repo).env("NITELY_HOME", &home).env_remove("CLAUDE_CODE_SESSION_ID").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let hook = || run(&["hook", "claude"], json!({ "hook_event_name": "SessionStart", "session_id": "s1", "cwd": repo.to_string_lossy() }).to_string());
    // The server answers what was asked before its input closed, each reply under its request's id.
    let mcp = |method: &str, params: Value| -> Value {
        let said = run(&["mcp"], format!("{}\n", json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })));
        serde_json::from_str::<Value>(said.lines().next().unwrap()).unwrap()["result"].clone()
    };
    let call = |name: &str, args: Value| -> Value {
        let result = mcp("tools/call", json!({ "name": name, "arguments": args }));
        let text = result["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap_or_else(|_| panic!("{name}: {text}"))
    };
    let instructions = || mcp("initialize", json!({ "protocolVersion": "2025-06-18", "clientInfo": { "name": "claude-code" } }))["instructions"].as_str().unwrap().to_string();
    let submit_tool = || mcp("tools/list", json!({}))["tools"].as_array().unwrap().iter().find(|t| t["name"] == "submit").unwrap()["description"].as_str().unwrap().to_string();
    let managed = ["start_task", "quick_start", "quick_land", "submit"];

    set(Mode::Tracking);
    let (told, served) = (hook(), instructions());
    for tool in managed {
        assert!(!told.contains(tool) && !served.contains(tool), "{tool}\n{told}\n{served}");
    }
    assert!(served.contains(nitely_core::instructions::TRACKING_WORKFLOW) && !told.contains("`next_task`"), "the steps come once: {told}");
    assert!(submit_tool().starts_with("Not part of this project's workflow"));
    let next = call("next_task", json!({}));
    assert_eq!((next["issue"]["state"].as_str(), next.get("branch")), (Some("In Progress"), None), "{next}");
    assert!(managed.iter().all(|t| !next["next"].as_str().unwrap().contains(t)), "{next}");
    let named = call("update_issue", json!({ "key": "APP-3", "state": "In Progress" }));
    assert!(named["claimed_by"].is_string(), "an issue given by name is held without start_task: {named}");
    assert_eq!(call("update_issue", json!({ "key": "APP-3", "state": "Done", "evidence": "Sources listed." }))["state"], "Done");
    assert_eq!(call("get_project", json!({ "workflow": true }))["workflow"], nitely_core::instructions::TRACKING_WORKFLOW);

    set(Mode::Fast);
    let (told, served) = (hook(), instructions());
    for text in [&told, &served] {
        assert!(text.contains(nitely_core::instructions::WORKFLOW) && text.contains("land on main"), "{text}");
    }
    assert!(submit_tool().starts_with("Hand in a finished branch"));
    let next = call("next_task", json!({}));
    assert!(next["branch"].is_string() && next["next"].as_str().unwrap().contains("Call start_task"), "{next}");
    assert_eq!(call("get_project", json!({ "workflow": true }))["workflow"], nitely_core::instructions::WORKFLOW);
    assert!(call("get_project", json!({})).get("workflow").is_none());
    std::fs::remove_dir_all(base).ok();
}

/// A T3 Code of the test's own: its `t3` command shows one idle thread and records what it is sent.
fn fake_t3(home: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(home.join("userdata")).unwrap();
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("userdata").join("environment-id"), "env-1\n").unwrap();
    std::fs::write(
        home.join("bin").join("t3.js"),
        r#"const fs = require('fs'), log = __dirname + '/sent.jsonl', a = process.argv.slice(2);
if (a[1] === 'show') console.log(JSON.stringify({ thread: { threadId: a[a.length - 1], status: 'completed', latestRunId: 'run:1', activeRunId: null, pendingRequestCount: 0 }, messages: [] }));
else { fs.appendFileSync(log, JSON.stringify({ args: a, text: fs.readFileSync(0, 'utf8') }) + '\n'); console.log(JSON.stringify({ runId: 'run:2', delivery: 'sent' })); }
"#,
    )
    .unwrap();
    let cli = home.join("bin").join(if cfg!(windows) { "t3.cmd" } else { "t3" });
    std::fs::write(&cli, if cfg!(windows) { "@node \"%~dp0t3.js\" %*\r\n" } else { "#!/bin/sh\nexec node \"$(dirname \"$0\")/t3.js\" \"$@\"\n" }).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    cli
}

/// NIT-805, NIT-804: an ask from a T3 thread links the two; its answer reaches the idle thread
/// once, through the real `t3` transport; and the thread's next session reads it as its own.
#[test]
fn a_t3_thread_hears_its_answer_once_and_its_next_session_picks_it_up() {
    let base = nitely_core::paths::unique_temp("nitely-t3", "");
    std::fs::create_dir_all(&base).unwrap();
    let cli = fake_t3(&base.join("t3"));
    std::fs::write(base.join("config.json"), r#"{ "repos": [], "thread_delivery": "send" }"#).unwrap();
    let mut db = nitely_core::Db::open(&base.join("nitely.db")).unwrap();
    db.create_project("APP", "App").unwrap();
    let key = db
        .create_issue(&NewIssue { project: "APP".into(), title: "Footer link".into(), kind: "feature".into(), body: "b".into(), evidence: "e".into(), source: "claude".into(), allow_similar: true, ..Default::default() }, &Actor::Human)
        .unwrap()
        .key;
    // An id as T3 makes them for delegated work, with the `%` a batch file would expand.
    let thread = "thread:delegated:command%3Aone%3Atwo";
    let nitely = |args: &[&str], session: &str, input: serde_json::Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_nitely"))
            .args(args)
            .current_dir(&base)
            .env("NITELY_HOME", &base)
            .env_remove("NITELY_CREW")
            .env_remove("NITELY_HARNESS")
            .env("T3CODE_HOME", base.join("t3"))
            .env("T3CODE_CLI_PATH", &cli)
            .env("T3CODE_THREAD_ID", thread)
            .env("CLAUDE_CODE_ENTRYPOINT", "t3-code")
            .env("CLAUDE_CODE_SESSION_ID", session)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(format!("{input}\n").as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "nitely {args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let connect = |s: &str| nitely(&["hook", "claude"], s, serde_json::json!({ "hook_event_name": "SessionStart", "session_id": s, "cwd": base.to_string_lossy() }));
    let tool = |s: &str, name: &str, args: serde_json::Value| -> serde_json::Value {
        let said: serde_json::Value = serde_json::from_str(&nitely(&["mcp-call"], s, serde_json::json!({ "vendor": "claude", "cwd": base.to_string_lossy(), "params": { "name": name, "arguments": args } }))).unwrap();
        assert!(said.get("isError").is_none(), "{said}");
        serde_json::from_str(said["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    connect("s1");
    let ask = tool("s1", "ask", serde_json::json!({ "key": key, "question": "Blue or red?" }));
    let id = ask["id"].as_i64().unwrap();
    assert!(ask["next"].as_str().unwrap().contains(&nitely_core::links::ask_url(id)));
    let links = tool("s1", "get_issue", serde_json::json!({ "key": key }))["threads"].clone();
    assert_eq!((links[0]["thread"].as_str(), links[0]["issue_url"].as_str()), (Some(thread), Some(nitely_core::links::issue_url(&key).as_str())));

    db.answer_ask(id, "blue", &Actor::Human).unwrap();
    for _ in 0..2 {
        nitely(&["threads", "tick"], "s1", serde_json::json!({}));
    }
    let sent = std::fs::read_to_string(base.join("t3").join("bin").join("sent.jsonl")).unwrap();
    assert_eq!(sent.lines().count(), 1, "{sent}");
    let sent: serde_json::Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["args"][3], thread);
    assert!(sent["text"].as_str().unwrap().contains(&nitely_core::links::ask_url(id)));

    assert!(connect("s2").contains(&format!("[Ask {id}]")), "a reconnect catches up");
    assert_eq!(tool("s2", "get_answer", serde_json::json!({ "id": id }))["delivered_to"], "claude:s2");
    let events = tool("s2", "thread_events", serde_json::json!({ "key": key, "all": true }));
    let answer = events["events"].as_array().unwrap().iter().find(|e| e["kind"] == "answer").unwrap().clone();
    assert_eq!((answer["state"].as_str(), answer["run_id"].as_str()), (Some("done"), Some("run:2")));
    drop(db);
    std::fs::remove_dir_all(base).ok();
}
