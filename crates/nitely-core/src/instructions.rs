//! What an agent is told about working through Nitely. One text, delivered three ways so every
//! agent gets it without a file in the repo: the MCP server's `instructions`, the Claude Code
//! SessionStart hook's output, and the user-level skill and AGENTS.md block that `connect` writes.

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
gate, has another vendor review the branch, opens the pull request, and moves the issue. The result \
comes back through `next_task`, `submit_status`, or a notice on your next nitely call; meanwhile pick \
up other work or stop. `submit` with wait: true blocks until the result instead.
6. Once it is In Review (or the human approved it), `land` puts it on the integration branch.
7. Before you stop, `note` with handoff: true: what is done, what is left, what you were unsure about.
8. Link every issue you name, in replies, commit messages, pull requests and notes: \
[NIT-14](http://127.0.0.1:7423/i/NIT-14), the `url` the tools return. It opens the issue in the Nitely app, \
from a chat, a pull request or a terminal alike. Link an ask the same way, with the `url` that `ask` and \
`get_answer` return: [ask 69](http://127.0.0.1:7423/a/69) opens its question, its answer and its issue.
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

/// The workflow in a Tracking project (NIT-739): the same coordination, with no tests to write and
/// no review to wait for, since nothing checks what lands there.
pub const TRACKING_WORKFLOW: &str = "Nitely tracks this work. Use the `nitely` MCP tools; do not track work anywhere else. `get_project` returns the project's brief, what earlier agents learned about it: read it before exploring the repo, and when you learn something about the project as a whole that the next agent needs, add it with `set_project_brief`.

This project is in Tracking mode: Nitely coordinates the work and checks none of it, so do not write tests for your changes. You work where you are, on the integration branch, and commit there yourself.

1. `next_task` claims the most urgent Todo issue (or claim the one you were given with `update_issue` In Progress). Make the change in the checkout you are in: no worktree, no branch.
2. `report` one line on what you are doing at each step; it shows live on the human's board.
3. Commit on the integration branch with the issue's key in the subject, for example `Draft the survey (APP-12)`. Do not push: close the issue with `update_issue` Done, the commit as evidence, and Nitely checks what would be published, pushes the branch and records on the issue that your commits landed. An issue whose body says \"Changes no repo files:\" has no commit: close it Done with what you did as evidence.
4. A change to a path the person approves (the session start lists them) cannot be committed in place: it waits for their approval. Use `start_task` with the issue's key, work in the worktree it makes, commit there, then `submit`: the change waits in the person's inbox and lands once they approve it. Do the same when several agents change the same files at once: `submit` rebases your branch onto the integration branch and lands it, and a rebase conflict comes back to you to resolve and submit again.
5. `file_issue` anything you find but will not do now (it refuses likely duplicates); `file_issues` files up to 10 at once.
6. When only the human can decide, `ask` with the issue's key, and keep working on what does not depend on the answer. A question about the board or the work (who holds a file, whether an issue is done) goes to `triage`, not the human. Never set Approved: only the human approves.
7. Before you stop, `note` with handoff: true: what is done, what is left, what you were unsure about.
8. Link every issue you name, in replies, commit messages and notes, with the `url` the tools return, for example [NIT-14](http://127.0.0.1:7423/i/NIT-14). Link an ask the same way.
9. `updates` says what the person did in the app and what landed since you last looked. Call it when you resume after a pause, before you tell the person that something waits on them. For what got done since a day, `list_issues` with `closed_since` lists the issues closed then.

Priority when you file: 1 data loss or a leak; 2 something wrong that people rely on, or a blocker; 3 matters but can wait; 4 cleanup and nice-to-haves. State: Todo when an agent can do it now; Backlog for ideas and work waiting on another issue (or Todo with blocked_by naming it); owner human for work only the human can do; decisions go through `ask`.";

/// What the user-level skill says, for every project. It is the same file for every repo, so it
/// first sends an agent in a Tracking project to that project's own flow, which comes first, before
/// the usual one (NIT-789). The session start and the MCP server give a Tracking project only its own.
pub fn skill_text() -> String {
    format!("{TRACKING_CHECK}\n\n## In a Tracking project\n\n{TRACKING_WORKFLOW}\n\n## In any other project\n\n{WORKFLOW}")
}

/// What the skill says before anything else: which of its two flows applies.
pub const TRACKING_CHECK: &str = "First, which flow applies: the session start and the MCP instructions say when this project is in Tracking mode. In a Tracking project, follow only \"In a Tracking project\" below: you work in place and commit yourself, with no worktree and no submit unless a change needs the person's approval. In any other project, follow only \"In any other project\".";

/// Shared by connected-agent instructions and both single and batch reviewer prompts.
pub const TESTING_STANDARD: &str = include_str!("testing_standard.md");

/// The first-run sweep that seeds a new project's board from its repo: the `nitely-setup` skill
/// `connect` installs for Claude Code, and what the `setup_guide` tool returns to every agent.
pub const SETUP_GUIDE: &str = include_str!("setup_guide.md");

/// The skill's description: when an agent should reach for it.
pub const SETUP_DESCRIPTION: &str = "Set up a project in Nitely: sweep the repo once and seed its board with issues, a project brief and proposed review rules. Use it when asked to set up or onboard a project, or when get_project shows setup is null.";

/// The paths a Tracking project's person approves, which an agent may not commit in place (NIT-789).
fn approval_paths(pb: &Playbook) -> String {
    let rules: Vec<String> = pb.approval.human_paths.iter().map(|r| if r.reason.is_empty() { format!("`{}`", r.pattern) } else { format!("`{}` ({})", r.pattern, r.reason) }).collect();
    let always = if pb.approval.always_human { " Every change in this repo waits for the person's approval, so use `start_task` and `submit` for each one." } else { "" };
    if rules.is_empty() {
        return always.to_string();
    }
    format!(" The person approves changes to these paths, so a change to one goes through `start_task` and `submit`, never a commit in place: {}.{always}", rules.join(", "))
}

/// The instructions for an agent working in `dir`: the workflow plus what Nitely knows about the
/// repo, or None when `dir` is not in a repo Nitely watches.
pub fn for_dir(config: &Config, dir: &str) -> Option<String> {
    let repo = config.repo_for_dir(dir)?;
    let pb = Playbook::load(std::path::Path::new(&repo.root)).unwrap_or_default();
    let project = repo.project.as_deref().map(|p| format!(" Its issues are in project {p} ({p}-n keys).")).unwrap_or_default();
    // A Tracking project gets its own workflow and no gate line: nothing checks its changes (NIT-739).
    if repo.project.as_deref().is_some_and(crate::project_modes::tracking_project) {
        return Some(format!("This repo ({}) is connected to Nitely.{project} Work and commit on {}.{}\n\n{TRACKING_WORKFLOW}", repo.name, pb.integration_branch(), approval_paths(&pb)));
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

    /// A Tracking project's agents are not taught to test or to wait for review (NIT-739).
    #[test]
    fn the_tracking_workflow_leaves_out_tests_and_review_rounds() {
        assert!(!TRACKING_WORKFLOW.contains(TESTING_STANDARD.trim()) && !TRACKING_WORKFLOW.contains("request_acceptance") && !TRACKING_WORKFLOW.contains("reviewer_note"));
        // A Tracking project's agent works in place and is never told about a gate or a review it
        // does not have (NIT-789); the shared skill sends it there before anything else.
        let words = TRACKING_WORKFLOW.to_lowercase();
        assert!(!words.contains(" gate") && !words.contains("review"), "{TRACKING_WORKFLOW}");
        let skill = skill_text();
        assert!(skill.starts_with(TRACKING_CHECK) && skill.find(TRACKING_WORKFLOW) < skill.find(WORKFLOW), "Tracking comes first");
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
