//! What an agent is told about working through Nitely: its project's text, delivered so every
//! agent gets it without a file in the repo: the MCP server's `instructions`, the Claude Code
//! SessionStart hook's output, and `get_project` when asked. The user-level skill and AGENTS.md block
//! that `connect` writes serve every project, so they only point at it.

use crate::config::Config;
use crate::playbook::Playbook;

/// The workflow every connected agent follows, independent of the repo.
pub const WORKFLOW: &str = concat!("\
Nitely tracks this work. Use the `nitely` MCP tools; do not track work anywhere else. `get_project` \
returns the project's brief, what earlier agents learned about it: read it before exploring the repo, \
and when you learn something about the project as a whole that the next agent needs, add it with \
`set_project_brief`.

1. `next_task` claims the most urgent Todo issue. Then `start_task` with its key creates the issue's \
branch and worktree from the integration branch and runs setup. Work only in that worktree. An issue \
whose body says \"Changes no repo files:\" (a design in an outside tool, research) gets no branch or worktree: \
do the work, then close it with `update_issue` Done and evidence, with no submit or land. \
A small change (a few lines in one or two files, needing no new test) you make yourself, right where \
you are: `quick_start` with a title (or the key you were given), edit in the worktree it returns, then \
`quick_land`. Do not start another agent or session for it: that is for work big enough to deserve one. \
When `quick_land` says the change is not small or a person must approve it, `submit` from the same \
worktree; when its own checks fail, fix them there and `quick_land` again; when it refuses outright \
(a goal item with a goal branch, a mode with the quick path off), use `start_task` and `submit`.
2. `report` one line on what you are doing at each step; it shows live on the human's board.
3. `file_issue` anything you find but will not fix now (it refuses likely duplicates); `file_issues` \
files up to 10 at once, their blockers naming each other by ref (a later batch names earlier ones by key). When the playbook itself is wrong \
(integration branch, gate, review rules), `propose_playbook_change`: never change the rules yourself.
4. When only the human can decide, `ask` with the issue's key, and keep working on what does not depend \
on the answer: `ask` moves the issue to Needs You, and the answer moves it back to you and comes as a \
notice on your next nitely call. A question about the board or the code (who holds a file, whether an issue \
is done, whether a finding is stale, resubmit or wait) goes to `triage`, not the human. Never set Approved: only the human approves. When a change needs their \
approval, `submit` already puts it in their inbox, so never `ask` for an approval.
5. Commit, then `submit` with `solution_title` and `solution_summary` describing the implemented outcome, behavior, validation and any remaining limits for this revision (not the original problem): it hands the branch in and returns at once. The reviewer reads the issue, the issues around it and your notes: put what the change deliberately leaves out, scope split with other issues and decisions already made in `reviewer_note`, and on a resubmit answer there a finding you dispute before you `request_acceptance`. In the background it runs the \
gate, has another vendor review the branch, opens the pull request, and moves the issue. Then pick \
up other work, or end your turn when you have nothing else to do: on Claude Code, Nitely wakes you \
when the submit, a land or a lane run you started ends, with what it came to. Where nothing wakes you \
(Codex, Cursor), make one `submit_status` call with `wait_seconds: 600` at a time, never short polls: \
each call costs a model call over your whole context. The result also comes through `next_task` and as \
a notice on your next nitely call. `submit` with wait: true blocks until the result instead.
6. Once it is In Review (or the human approved it), `land` puts it on the integration branch.
7. Before you stop, `note` with handoff: true: what is done, what is left, what you were unsure about.
8. Link every issue you name, in replies, commit messages, pull requests and notes: \
[NIT-14](http://127.0.0.1:7423/i/NIT-14), the `url` the tools return. It opens the issue in the Nitely app, \
from a chat, a pull request or a terminal alike. Link an ask the same way, with the `url` that `ask` and \
`get_answer` return: [ask 69](http://127.0.0.1:7423/a/69) opens its question, its answer and its issue. Link a goal with the `url` \
that `goals` and `save_goal` return: [goal 27](http://127.0.0.1:7423/g/27) opens it on its project's page.
9. `updates` says what the person did in the app and what landed since you last looked; on Claude \
Code it also comes with each prompt. Call it when you resume after a pause, before you tell the person \
that something waits on them. For what got done since a day, ask the board, not git log: \
`list_issues` with `closed_since` (and `closed_before`, `kind`, `states`) lists the issues closed then, \
with the commit each landed at.

Priority when you file: 1 exploitable today, data loss or a leak, a production job silently stopped, \
or a broken release; 2 a user-visible bug, a blocker for shipping, or a missing safety net (CI, \
environment switching); 3 correctness or debt that matters but can wait; 4 cleanup and nice-to-haves. \
State: Todo when an agent can do it now; Backlog for ideas, priority 4 and work waiting on another \
issue (or Todo with blocked_by naming it); owner human for work only the human can do; product \
decisions go through `ask`.", "\n\nTesting standard:\n", include_str!("testing_standard.md"));

/// The workflow in a Tracking project (NIT-739, NIT-799): the board and nothing else. How a change is
/// made and lands (checkout, branch, worktree, commit, push) is the project's own to say.
pub const TRACKING_WORKFLOW: &str = "\
This project is in Tracking mode: Nitely is its board, and only its board. Use the `nitely` MCP tools to track the \
work; do not track it anywhere else. Where and how you change files, use Git, check your work and land it is not \
Nitely's to say: follow the project's own instructions and the person. When they say nothing about Git, work in the \
checkout you are in. The tools that make worktrees, run checks or land a change are only for when those \
instructions, or the brief you were started with, ask for them.

1. `get_project` returns the project's brief: read it before exploring the repo, and add what the next agent needs \
with `set_project_brief`.
2. `next_task` claims the most urgent Todo issue. For one you were given by name, `update_issue` with state In Progress.
3. `report` one line at each step; it shows live on the human's board.
4. `file_issue` (or `file_issues`, up to 10) anything you find but will not do now; likely duplicates are refused.
5. When only the human can decide, `ask` with the issue's key, and go on with what does not depend on the answer. A \
question about the board (who holds an issue, whether it is done) goes to `triage`. Never set Approved.
6. When the work is done, `update_issue` with state Done and evidence: what changed, and the commit if there is one.
7. If you stop before it is done, `note` with handoff: true: what is done, what is left, what you were unsure about.
8. Link every issue, ask and goal you name with the `url` the tools return.
9. `updates` says what the person did and what changed since you last looked: call it when you resume.
10. Use `reconcile_ask` to record an ordinary decision made in chat or withdraw an obsolete question. Use `reopen_ask` to correct a record. Only the human grants permission.

Priority: 1 data loss or a leak; 2 wrong and relied on, or a blocker; 3 can wait; 4 nice to have. Todo when an agent \
can do it now, Backlog for ideas and waiting work, owner human for work only the human can do.";

/// The workflow of a project, by whether it is a Tracking project: what `get_project` gives an
/// agent that asks for it.
pub fn workflow(tracking: bool) -> &'static str {
    if tracking { TRACKING_WORKFLOW } else { WORKFLOW }
}

/// What the files `connect` writes for every project at once (the skill, Codex's AGENTS.md block)
/// say, and the MCP server in a folder no project owns. They cannot know the project's mode, and a
/// project can change it, so they hold no steps: they say where the project's own are (NIT-799).
pub const ANY_PROJECT: &str = "\
When the `nitely` MCP tools are available and the repo is connected to Nitely, track the work on its board, and \
nowhere else. How you work depends on the project's mode, so take the steps from the project, not from here:

- The nitely MCP server's instructions, or the session start, give this project's workflow. Follow that one.
- When you have neither, or they may predate a change of mode, call `get_project` with workflow: true before you \
start: its `workflow` is the current one.
- In a Tracking project (`review_mode.mode` is `tracking`) Nitely is the board only: the project's own instructions \
decide the checkout, branches, checks and landing.";

/// Shared by connected-agent instructions and both single and batch reviewer prompts.
pub const TESTING_STANDARD: &str = include_str!("testing_standard.md");

/// The first-run sweep that seeds a new project's board from its repo: the `nitely-setup` skill
/// `connect` installs for Claude Code, and what the `setup_guide` tool returns to every agent.
pub const SETUP_GUIDE: &str = include_str!("setup_guide.md");

/// The skill's description: when an agent should reach for it.
pub const SETUP_DESCRIPTION: &str = "Set up a project in Nitely: sweep the repo once and seed its board with issues, a project brief and proposed review rules. Use it when asked to set up or onboard a project, or when get_project shows setup is null.";

/// Whether the repo's project is a Tracking project.
fn tracking(repo: &crate::config::RepoConfig) -> bool {
    repo.project.as_deref().is_some_and(crate::project_modes::tracking_project)
}

/// Whether `dir` is in a repo whose project is a Tracking project.
pub fn tracking_dir(config: &Config, dir: &str) -> bool {
    config.repo_for_dir(dir).is_some_and(tracking)
}

/// What Claude Code's SessionStart hook adds. The MCP server's instructions already carry a Tracking
/// project's workflow, so the hook names the mode and does not repeat it (NIT-799). It runs again when
/// a session resumes or compacts, so it also corrects a server that started before a change of mode.
pub fn session_start(config: &Config, dir: &str) -> Option<String> {
    let Some(repo) = config.repo_for_dir(dir).filter(|r| tracking(r)) else { return for_dir(config, dir) };
    let project = repo.project.as_deref().unwrap_or_default();
    Some(format!(
        "This repo ({}) is connected to Nitely, project {project}, in Tracking mode: Nitely is the board only, and the \
project's own instructions decide the checkout, branches, checks and landing. The nitely MCP server's instructions \
have the steps; if they describe another mode, they are from before the switch: `get_project` with workflow: true \
gives the current ones.",
        repo.name
    ))
}

/// The instructions for an agent working in `dir`: the workflow plus what Nitely knows about the
/// repo, or None when `dir` is not in a repo Nitely watches.
pub fn for_dir(config: &Config, dir: &str) -> Option<String> {
    let repo = config.repo_for_dir(dir)?;
    let pb = Playbook::load(std::path::Path::new(&repo.root)).unwrap_or_default();
    let project = repo.project.as_deref().map(|p| format!(" Its issues are in project {p} ({p}-n keys).")).unwrap_or_default();
    // A Tracking project gets its own workflow, and no gate or branch line: Nitely runs neither there.
    if tracking(repo) {
        return Some(format!("This repo ({}) is connected to Nitely.{project}\n\n{TRACKING_WORKFLOW}", repo.name));
    }
    let gate = gate_line(&pb);
    // Read-only, and skipped when the database cannot be read: this runs at every session start.
    let offer = repo
        .project
        .as_deref()
        .filter(|p| crate::Db::open_read_only(&crate::paths::db_path()).and_then(|db| db.project_brief(p)).is_ok_and(|b| b.setup.is_none()))
        .map(|p| format!("\n\n{}", setup_offer(p)))
        .unwrap_or_default();
    // A light worktree says what it is and where the rest of the code is.
    let light = crate::playbook::current_worktree(dir)
        .ok()
        .and_then(|(top, _)| crate::light::session_note(&pb, std::path::Path::new(&repo.root), &top))
        .map(|n| format!("\n\n{n}"))
        .unwrap_or_default();
    Some(format!(
        "This repo ({}) is connected to Nitely.{project} Tasks branch from and land on {}. {gate}{offer}{light}\n\n{WORKFLOW}",
        repo.name,
        pb.integration_branch()
    ))
}

/// The gate an agent is told about at session start: its commands by name, so it can check them
/// (the setup sweep's pre-flight does) without reading the playbook file; a count when they are
/// too long to list.
fn gate_line(pb: &Playbook) -> String {
    let named: Vec<String> = pb
        .gate
        .commands
        .iter()
        .map(|c| format!("`{c}`"))
        .chain(pb.gate.steps.iter().map(|s| {
            let some = !s.when_changed.is_empty() || !s.unless_only.is_empty();
            format!("`{}`{}", s.run, if some { " (for some changes)" } else { "" })
        }))
        .collect();
    match named.len() {
        0 => "The playbook has no gate commands yet.".to_string(),
        n if named.iter().map(String::len).sum::<usize>() > 300 => format!("`submit` and `land` run its gate ({n} commands)."),
        _ => format!("`submit` and `land` run its gate: {}.", named.join(", ")),
    }
}

/// What a session in a project nobody has set up is told: offer the sweep, and without a yes run
/// only its cheap pre-flight, which catches a stale integration branch early.
pub fn setup_offer(project: &str) -> String {
    format!(
        "{project} has not been set up: no sweep has read this repo yet. Offer the user, in one line, to seed the {project} \
board from a sweep of the repo (the `setup_guide` tool; `/nitely-setup` in Claude Code), with its cost: one pass and a \
few minutes for a small repo, up to about 5 agents and 20 to 30 minutes for a large one. Start the sweep only on a \
yes, or when `next_task` handed you {project}'s setup issue. Without a yes, run only the guide's Phase 0 pre-flight \
(integration branch, gate commands, working tree) and file what it finds."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Tracking project's agents are taught the board and no way to make or land a change, and the
    /// text for every project teaches neither mode's steps (NIT-739, NIT-799).
    #[test]
    fn only_a_managed_projects_workflow_names_the_tools_that_change_the_repo() {
        let managed = ["`start_task`", "`quick_start`", "`quick_land`", "`submit`", "`land`"];
        for tool in managed {
            assert!(workflow(false).contains(tool), "{tool}");
            assert!(!workflow(true).contains(tool) && !ANY_PROJECT.contains(tool), "{tool}");
        }
        assert!(workflow(false).contains(TESTING_STANDARD.trim()) && !workflow(true).contains(TESTING_STANDARD.trim()));
    }

    #[test]
    fn the_setup_offer_names_the_project_and_holds_back_the_full_sweep() {
        let offer = setup_offer("SHOP");
        assert!(offer.starts_with("SHOP has not been set up") && offer.contains("seed the SHOP board"), "{offer}");
        assert!(offer.contains("only on a yes") && offer.contains("Phase 0 pre-flight"), "{offer}");
        assert!(!offer.contains('\n'), "one paragraph");
    }

    #[test]
    fn the_gate_is_named_so_an_agent_can_check_it() {
        let none = Playbook::parse("").unwrap();
        assert_eq!(gate_line(&none), "The playbook has no gate commands yet.");
        let pb = Playbook::parse("[gate]\ncommands = [\"npm test\"]\n[[gate.steps]]\nrun = \"cargo test\"\nwhen_changed = [\"^crates/\"]\n").unwrap();
        assert_eq!(gate_line(&pb), "`submit` and `land` run its gate: `npm test`, `cargo test` (for some changes).");
        let long = Playbook::parse(&format!("[gate]\ncommands = [\"{}\", \"x\"]\n", "y".repeat(400))).unwrap();
        assert_eq!(gate_line(&long), "`submit` and `land` run its gate (2 commands).");
    }

    #[test]
    fn the_setup_guides_example_rules_are_a_valid_playbook() {
        // A Windows checkout has the file with CRLF line ends.
        let guide = SETUP_GUIDE.replace("\r\n", "\n");
        let start = guide.find("```toml\n").expect("the guide shows example rules") + "```toml\n".len();
        // The example is indented under a list item; TOML does not mind.
        let example = &guide[start..start + guide[start..].find("```").unwrap()];
        let pb = Playbook::parse(example).unwrap();
        assert!(pb.unknown.is_empty(), "every key is one Nitely reads: {:?}", pb.unknown);
        assert_eq!((pb.review.flags.len(), pb.approval.human_paths.len(), pb.approval.blocked_paths.len()), (1, 2, 1));
        for rule in pb.approval.human_paths.iter().chain(&pb.approval.blocked_paths) {
            regex::Regex::new(&rule.pattern).unwrap();
        }
    }
}
