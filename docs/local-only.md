# Keeping a project's changes on this computer

Three outcomes are separate: a change lands on the local integration branch (or its goal's branch),
that branch is pushed to origin, and a release is made. By default a land does the first two. A
project set to **Keep on this computer** (project settings, "Where changes go") does only the first.
`crates/nitely-core/src/publication.rs` holds the rule.

For such a project Nitely:

- lands submits, goal items, checkpoints, quick changes, waiting lands, batches and automatic lands
  as before, with the same checks, reviews and approvals;
- pushes no branch and no ref, opens or closes no pull request, and sends no suite or snapshot to CI
  or to another machine: those commands run in this machine's lanes;
- says where each change goes before it runs: in the reply to `submit` and `land`, in `destination`
  on the result, on the issue, and in `get_project`'s `publication`.

Only the person changes the setting. One call can narrow it, never widen it: `nitely submit --local`,
`nitely land --no-push`, `nitely quick land --no-push`, or `local_only: true` over MCP. Work handed in
to stay here still does when it runs later: after a restart, when its approval lands it, or once the
project pushes again. The setting is read again right before each push, so work queued to push stays
here if the project was made local-only meanwhile.

A repo counts as local-only when the issue's project is, or when the project the repo is connected
to is.

## Pushing later

Turn the setting back to **Push to origin**. The next land that pushes takes the whole integration
branch, so everything that landed here meanwhile goes with it.

## What it does not cover

- The playbook's own commands: a gate or `[[land.after]]` step that uses the network still does.
- `git push` run by an agent or a person outside Nitely.
- Publishing issues to GitHub or Bitbucket, which is its own setting.
- Two projects that land in one repo: once one that pushes lands, the branch goes to origin with the
  local-only one's commits in it. Connect the repo to the local-only project to prevent it.
- `git fetch`, which reads from origin and changes nothing there.
