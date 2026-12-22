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
