# Tracking projects

Nitely runs a project in one of two ways. You choose when you add the project, and you can switch
in its **Settings → Review mode** at any time.

- **Development** (the default) is for code. Each change is tested and reviewed before it lands,
  on one of the review modes in [review-modes.md](review-modes.md): Fast, Careful, Release or
  Custom.
- **Tracking** is for work that has nothing to test: research, writing, notes, plans, a repo of
  documents. Nitely coordinates the agents and checks nothing. Agents commit their changes in
  place, on the integration branch.

## How agents work

In a Tracking project, agents work in place. An agent claims an issue (`next_task`), changes the
checkout it is in, commits on the integration branch with the issue's key in the subject (for
example `Draft the survey (APP-12)`), and closes the issue Done with the commit as evidence. No
worktree, no `submit`, no `land`, and no push of its own. When the issue moves to Done, Nitely
finds the commits whose subject names its key (those since the issue last landed, so a reopened
issue is checked again), checks what it is about to publish, pushes the integration branch, and
records on the issue that they landed, with the newest commit, so the timeline and the goals show
the work as shipped.

The worktree and `submit` path stays for two cases:

- **Several agents changing the same files at once.** An agent uses `start_task` for a branch and a
  light worktree, commits there, and `submit` rebases it onto the integration branch, pushes it and
  closes the issue in the same call. A rebase conflict comes back to that agent.
- **A change to a path you approve.** A commit in place cannot wait for your approval, so a change
  that touches a path your playbook's `[[approval.human_paths]]` sends to you goes through
  `start_task` and `submit`: it waits for you in the Inbox and lands once you approve it. The
  session start lists those paths for the agent before it commits. If an agent commits such a change
  in place anyway, Nitely publishes nothing until you decide: closing that issue is refused, and so
  is closing any other issue or landing any change while it sits unpublished on the integration
  branch. The agent is told to `ask` you whether to keep it or revert it. What counts is the net
  change (a reverted change is gone, a revert of that revert is back), judged by the rules as
  published as well as by any rule change the commits themselves make.
  `[[approval.blocked_paths]]` refuse it the same way.

Commits made directly on the integration branch are the normal way of working here, so a later
`submit` or `land` in a Tracking project builds on the integration branch as it is. It does not
refuse them as commits Nitely did not land, as it does in a Development project.

## What stays the same

Agents keep the whole coordination flow: the board, `next_task` and claims, `report`, notes and
handoffs, `ask`, `triage`, the crew and goals.

## What Tracking turns off

`submit`, `land` and `quick_land` run no gate, no review, no affected-test selection, no audits,
and no full suite on main afterwards. There is no pull request: the change is rebased onto the
integration branch, pushed and the issue closed, in the same call. The quick path has no size limit.
Review flags in the playbook are not asked, since no reviewer runs. What they say is what happened: it landed on the
integration branch at a commit, or a rebase conflict stopped it.

The instructions agents are served (the MCP instructions, the skill and the session-start text)
describe this flow: work in place, no testing standard, no review rounds. The skill is shared by
every project, so it starts by sending an agent in a Tracking project to the Tracking flow. Agents can read the mode with
`get_project` but never change it. Only you set it, with the same revision checks as any review
mode, so two windows cannot overwrite each other.

A new Tracking project's generated playbook leaves out the `always_human` line that holds every
change of a new Development project until its review rules are approved.

## Switching

A switch applies to the next submit and land. Work queued under Development when you switch to
Tracking lands without the gate and review it was waiting for. Items of a goal branch kept from
before the switch run no item checks, quick changes waiting for their review after landing are
not reviewed, and a change you approve lands by itself.

Each Tracking land becomes the baseline for the full suite on main, marked as unchecked, so a
switch back does not run the full suite over what landed under Tracking. Release verification
still refuses that baseline until the full gate has run on main. Switching back to Development starts on
Fast (or, before you save, the preset you had picked); choose another preset there if you want one.
The next submit runs its gate and review again. Nothing that already landed is checked again.

## Which to use

Use Development whenever a broken change would cost you: code, configuration, anything a build or a
test can check. Use Tracking when you want the agents organised and their work recorded, but every
handed-in change is acceptable as it is, or you read the results yourself.
