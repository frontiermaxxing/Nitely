# Build lanes

How one machine runs dozens of agents across several projects: agents edit in light worktrees, and
builds and tests run as requests in a few warm checkouts per project, the build lanes. This is the
design for goal 3, "Many agents per machine", measured before anything in the product changes.
Back to the [README](../README.md); the crew that starts agents is in [crew.md](crew.md).

The constraints: Windows, Mac and Linux alike; nothing to set up (no Dev Drive, no admin rights, no
filesystem drivers); plain git and ordinary files; and when something goes wrong, the worst case is
slower, never corrupted work.

## Why

Today every issue gets a full worktree with its own setup and build output. On 2026-10-17, seven
agents on one PC filled C: by about 16 GB every 40 minutes, Defender held 4 cores, and the disk sat
at 99% busy. The task worktrees on that disk were 6.5 to 16 GB each. Almost all of it is build output
that every worktree builds again from nothing.

## What it costs today, and with lanes

Measured on this repo on 2026-10-17 (32 logical cores, 64 GB, NVMe), on an idle second disk so the
other lanes building on C: did not skew it, with cargo held to 8 jobs. The scripts are not kept; the
method is at the end.

| | Today: a new worktree | A light worktree | A warm lane |
|---|---|---|---|
| Disk per agent | 6.5 GB, 9,775 files | 7 MB, 288 files (sparse: 1.7 MB, 72 files) | none |
| Disk per project | agents × 6.5 to 16 GB | | 1 to 2 lanes × 8.3 GB |
| Ready to edit | after setup | 0.2 s | |
| First passing gate | 244 s (npm ci 2 s, cargo test 185 s, clippy 50 s, npm test 2 s, build 5 s) | | 85.5 s (cargo test 72 s, clippy 6 s, npm test 2 s, build 5 s) |

A warm lane, one request after another (seconds; compile is `cargo test -p nitely-core --no-run`,
run is the test suite itself):

```
request              files switched  switch  compile  test run  npm test  cli build
the same snapshot    0               0.1     0.4      42-45     2         0.4-3.4
a nitely-core diff   2               0.1     5.0      63        2.5       6.6
a frontend diff      6               0.1     5.6      55        2.3       9.1
the two alternating  6 each          0.1     5.8-6.6  50-53     2         5.4-6.4
one line in lib.rs   5               0.1     3.6      42        2.1       5.4
```

What the numbers say:

- Disk per agent drops from gigabytes to megabytes. A project's disk is bounded by its lanes, not
  its agents: 20 agents on this repo would be about 20 × 7 MB plus two lanes of 8.3 GB, against 130
  to 320 GB today.
- A warm lane makes a gate about 3 times faster (85 s against 244 s). Nearly all of what is left is
  this repo's own test suite (42 to 63 s), not compiling.
- Thrash between unrelated diffs is real but small here: switching from one snapshot to another
  rewrites the files both touched, so the crate they live in compiles again, about 5 s. A frontend
  diff after a core diff still recompiles nitely-core, because the switch put the core files back.
  Switching changed at most 6 files and took 0.1 to 0.6 s.
- Touching `lib.rs` costs what any other file in the crate costs: cargo rebuilds per crate.
- A lane's `target/` grows as it alternates (6.4 GB after the cold gate, 8.3 GB after 17 requests,
  2.3 GB of it incremental caches), so lanes need a size cap (below). Those sizes are with full
  debuginfo; this repo's lighter `[profile.dev]` (line tables for its own code, none for
  dependencies, NIT-224) halves them: `cargo test --workspace --no-run` leaves 3.0 GB instead of
  6.6, builds cold in 66 s instead of 81 to 92, and rebuilds after a nitely-core change in 5.5 s
  instead of 8.2.

For a browser-engine-sized C++ repo on this machine (measured read-only from git's objects, never
touching that checkout): 503,779 files and 4.35 GB of source in its main repository, plus separately
fetched dependencies. Its build output is 20 to 55 GB per configuration. A cone-mode sparse worktree
for a typical feature directory is 742 to 1,621 files and 9 to 21 MB (0.2 to 0.5% of the source); a
whole UI subtree is 14,876 files and 127 MB. One warm checkout per machine is all such a repo can
afford, and light worktrees make that enough.

## The model

**Edit worktrees.** An agent's worktree holds source only: `git worktree add` with no setup that
builds or installs anything, sharing the repo's `.git`. A playbook can make them sparse (cone mode,
`git sparse-checkout`), seeded with the directories the issue names and widened on demand. For
reading code outside its sparse set, an agent has the **reference tree**: one full source-only
checkout of the project's base commit, read-only by convention, moved with the base.

**Build lanes.** A lane is a full checkout that keeps its build output: one or two per project,
`.nitely-lanes/<repo>/lane-<n>` beside the repo's worktree folder, with the reference tree at
`.nitely-lanes/<repo>/ref`; no listing of agents' worktrees shows them. Only one request runs in a
lane at a time, under an OS file lock (`lane-<n>.lock`) that a crashed process lets go of.

**Requests.** A request is (snapshot, command). The snapshot is a commit in the repo's own object
store: for committed work the branch head; for uncommitted work, a commit Nitely builds from the
agent's worktree in a scratch index (`git status` lists what changed, honoring sparse-checkout; the
changes are added to an index read from `HEAD`; `write-tree` and `commit-tree` make the commit),
without touching the agent's files, index or branch. The commit is kept alive by
`refs/nitely/runs/<id>` until the run's record expires.

A lane serves a request in four steps, the same whether or not the last one finished:

1. `git checkout --force --detach <snapshot>`: only files that differ from what the lane holds are
   written.
2. `git clean -ffdx` keeping only the playbook's build directories (`target`, `node_modules`, ...;
   a name at any depth, so a monorepo's every `node_modules`, a path only from the root; NIT-268):
   anything else untracked or ignored, which a previous request may have left, goes.
3. The playbook's setup again when a dependency file differs from the last setup (the fingerprint
   worktrees already keep, `setup_when_changed`).
4. The command, with a timeout, its output in the run's log.

There is no "base plus diff" to apply locally, so there is no failed apply: a local lane and the
agent's worktree share the objects, and a forced checkout cannot conflict. Base plus diff
(`git diff --binary`) is only how a request travels to another machine or to CI.

**Machine scheduler.** One budget for the whole machine across all projects: build slots from cores
and memory (one slot per 6 logical cores and per 8 GB above the memory floor, at least 1: 5 slots of
6 jobs on 32 threads and 64 GB, NIT-291), or `build_slots` in Nitely's config (the app's Settings,
NIT-205), or `NITELY_BUILD_SLOTS` for one shell; a waiting request reads the budget again every few
seconds, so a change counts for what already waits. Builds share all the cores but 2, or 75%, whichever is more, so
the person's own apps always have some; each request gets its slot's share of those: `{jobs}` in a
command, and `NITELY_JOBS`, `CARGO_BUILD_JOBS`, `RUST_TEST_THREADS` and `MAKEFLAGS=-j` in its
environment, and `--test-concurrency=<jobs>` after a `node --test` that sets none (node takes no such
setting from the environment; this repo's `npm test` reads `NITELY_JOBS`). A slot is an OS file lock beside the database, so a crashed requester frees its slot as
it frees its lane. Order: land, then submit's gate, then `run`, each request one step up for every 5
minutes it has waited (a `run` waiting 5 minutes goes as a gate, 10 as a land), so a busy team's
gates and lands never keep an agent's run waiting for good; within each, round-robin across
projects (each project's first waiting request before any project's second, and among those the
project served longest ago first, so one project's backlog never holds up the rest), then the
oldest. A request starts when no request of its own repo is ahead of it and there is a free slot
after the requests ahead of it that could start; a repo whose lanes are all busy holds up no other
repo. On a machine with 3 slots or more, a gate or land leaves the last free slot to an agent's
`run` that could start, so a minute of clippy never waits out two half-hour gates (NIT-291). A quick
run (a `run` whose command's last runs took under two minutes at the median, or, with none,
one that names a test filter) takes its repo's quick lane, `lane-quick`, ahead of the repo's queued
gates, even when every numbered lane is busy: one more checkout, made on its first quick run, for
one quick run at a time. The numbered lanes stay the queue's, so gates are never starved. With
every machine slot busy it may take the machine's one quick slot (one in all, never one per repo,
and only for a quick run); memory admission still decides when it starts, so the RAM floor holds.
The quick lane keeps to the size cap like any lane, shows in `nitely lanes`, and `slim` leaves it
alone like the rest. It is off in large-repo mode (a lane of a Chromium-sized repo is too much
disk) and with `quick = false`; there a quick run may take a free lane ahead of its repo's gates,
one lane at most and never ahead of a waiting land or in a one-lane repo. One that runs past three
times its usual time is just a run (NIT-347). Each
queued request says why it waits (`waiting_why` in `nitely lanes`, on the strip): "waiting: 3 of 3
machine slots in use (AND-302 gate 24 m, …)", "behind request 41 of the same repo", "all 2 of its
repo's lanes are busy", the person's checkout, or memory. Each request records the scheduler it waits
under: one an older nitely queued keeps its own place in its own view but holds no newer request
up, since the two orders can each put the other's request first (on 2026-10-18 NIT's queue stood
still for 18 minutes after an install that way, NIT-325). (The person's own requests do not yet go
first.)

**Executors.** Where a request runs, per project in the playbook: a local lane (the default),
another of the person's machines over the existing relay (`nitely serve`), or CI, for the gate only,
by pushing `nitely/run/<id>` and reading the code host's checks for it.

**Large-repo mode.** For a repo too big for a second checkout, the lane is the person's own main
checkout. Nitely runs a request there only while it is clean (no changes to tracked files, nothing
untracked outside the build directories) and on the integration branch, under the lane lock, and
the app says what is building. After the request it checks out the integration branch again. The
person can also edit in a light worktree like an agent, and then the main checkout is only a lane.

As built (NIT-201), `large_repo = true` under `[lanes]`:

- **When it runs.** A request waits its turn like any other, then waits for the checkout: on the
  integration branch, no merge, rebase, cherry-pick or revert under way, and `git status` showing
  nothing outside `keep`. Ignored files are the person's and do not count. The reason it waits
  ("your checkout has a change: notes.txt", "your checkout is on spike, not main") is on the
  request (`lane_run.waiting_for`) and on the app's chip. It is checked again under the lane lock
  right before use. A checkout that stays busy past `timeout_minutes` ends the request as a lane
  problem with that reason.
- **What it does to the checkout.** It notes the branch (git folder, `nitely-lane-return`), then
  `git checkout --detach <snapshot>`: never forced, so git refuses rather than overwrite. The
  exception is a file git counts as expendable: an ignored file at a path the snapshot tracks, or
  where the snapshot needs a folder. The request refuses that case itself before switching. Setup
  runs when its fingerprint changed, then the command. Afterwards, whatever the command did, a plain
  `git checkout <branch>`, with the same check first: a file that appeared during the request where
  the branch tracks one keeps the checkout detached, and the request says so, rather than overwrite
  it. Nothing is stashed, committed, cleaned or force-checked-out, and only the request's own
  recorded command is ever stopped, never another process using the folder.
  Lane hygiene (the size cap) never runs there: the person's build directories are theirs to trim.
- **The rules while it is lent.** While a request has the checkout, the files in it are a snapshot
  of an agent's work, playbook included. `Playbook::load` then reads the playbook from the branch
  the checkout goes back to, so a submit or land meanwhile never runs on an agent's rules. One file
  in the git folder (`nitely-lane-lends`, replaced whole) holds a count, the branch and "lent" or
  "back": it says "lent", with the count moved, before the checkout goes to a snapshot, and "back",
  with the count moved again, once it has returned. A read that began while it said "lent", or that
  sees the count moved when it looks again, reads the branch's playbook instead, or, when the branch
  has none committed, the person's own untracked one when the request's commit has no playbook (the
  lend leaves it alone), else the one Nitely keeps for the repo.
- **The queue.** A request waiting for the checkout holds up no other project's request for a
  machine slot.
- **After a crash.** A checkout left detached with the return note is put back on its branch by the
  next request, by `land`, or by `nitely lanes reset`, but only while nothing in it changed. If the
  person started working there, it is left as it is.
- **Land.** Land holds the checkout lock while it checks the branch, fast-forwards and runs its
  after steps, so a request never has the checkout detached under it.
- **Tests** use throwaway repos in the temp folder. Every step that touches the checkout asserts
  that it is in the temp folder when built for tests, so a test cannot reach a real checkout.

**Copy-on-write.** A newly registered lane can seed its kept build directories from another idle
lane using native APFS `clonefile`, Linux `FICLONE` (for example btrfs/XFS), or ReFS block cloning.
It never hard-links cache files or falls back to copying a cache after a clone operation fails.
The ReFS adapter clones full clusters in requests of at most 1 GiB and copies only the final
partial cluster (less than 64 KiB, including small files). It requires the same ReFS volume,
creates a new destination, and denies source writers during the operation. Integrity/sparse
attribute incompatibilities fail cold. NTFS remains cold, with no volume conversion or setup.
These boundaries follow [Microsoft's block-cloning requirements](https://learn.microsoft.com/en-us/windows-server/storage/refs/block-cloning).
Each lane keeps its own source checkout, Git index and setup stamp; normal dependency setup still
runs, so non-relocatable setup outputs are not assumed valid. A donor's lane lock is held while
cloning; busy donors are skipped without waiting. Linked/special files, unsupported filesystems
and the 30-second traversal budget fall back to a cold cache, removing partial copies. Clone
counts and elapsed time are written to the run log. Windows reparse points are excluded, and
read-only files created during a failed attempt are removed without changing the donor.
Clones are optional and all measurements above are
without them. Actual APFS time/physical-space savings still need measurement on a Mac; logical
file lengths or `du` totals alone do not establish physical blocks shared by reflinks.

Native ReFS acceptance is opt-in on a disposable directory on a real ReFS volume:
set `NITELY_REFS_TEST_ROOT` in the lane executor's environment, then run the exact ignored
test `lane_clone_windows::tests::refs_clone_preserves_tail_and_source_after_destination_write`.
It checks empty, small, aligned and unaligned files and destination-write independence.
It fails if the supplied volume is not ReFS. The ordinary Windows regression instead checks
unsupported-volume cold fallback and donor preservation. Local NTFS validation does not establish
native ReFS correctness or APFS/ReFS time and physical-space savings.

## Decisions

### The request and its record

```json
{ "id": 42, "project": "NIT", "repo": "C:/Code/nitely", "issue": "NIT-12", "by": "codex:c:/.../nit-12",
  "kind": "run | gate | land", "snapshot": "<sha>", "tree": "<tree sha>", "base": "<sha>",
  "command": "cargo test -p nitely-core", "state": "queued | running | done | lane_error | abandoned",
  "lane": 1, "executor": "local", "queued_at": 0, "started_at": 0, "ended_at": 0,
  "exit_code": 0, "timed_out": false, "setup_ran": false, "files_switched": 2,
  "log": "<data>/lanes/NIT/42.log", "output": "<the end of it>", "error": null }
```

This is `lanes::Run`, the `lane_run` row. `exit_code` is the command's (none when it was stopped
at the timeout); `lane_error` means the lane could not run it at all (`error` says why), which is
never a verdict on the code. A queued or running row whose process is gone reads as `abandoned`.
Logs live beside the database, in the data folder (`lanes/<project>/<id>.log`; logs and snapshot
refs are kept 7 days),
and each run with an issue goes on its timeline as `lane_run`.

A gate request whose tree and gate commands already passed is answered from its record. The retro
found 31 of 418 gate passes repeated a commit that had passed already, and a land whose rebase
changed nothing is one of them.

### `run`

- MCP `run { command, key?, worktree? }`. It snapshots the caller's worktree, waits for a free lane
  and for the command (bounded by `[lanes] timeout_minutes`), and returns the record. A call can be
  forwarded to a newer build in a process of its own, so the wait happens in the call, not in a
  thread that could die with it. `run_status { id?, wait_seconds? }` reads a run (and waits up to
  600 s for an open one); without an id, the caller's last runs.
- CLI `nitely run [--issue] -- <words>` from a worktree (each word passed on as one word), or
  `nitely run --shell "<line>"` for a line meant for the lane's shell, printing the log as it grows
  and exiting with the command's exit code. `nitely lanes [status]` shows the lanes, the queue and the last
  runs; `nitely lanes reset` puts every free lane back to a clean checkout of what it holds (its
  build output stays); `nitely lanes show <id>` prints a run and its log.
- `step` names a playbook gate command, so an agent can ask for "the gate's tests" without spelling
  the command out.
- Commands run with the agent's own trust: an agent that could run them in its worktree can run them
  in a lane. Lanes belong to one person, as the agents do.

### The gate and land

`submit` and `land` keep their meaning. Their gate becomes a lane request (kind `gate` or `land`)
for the branch head, not a run in the agent's worktree, so no edit worktree ever builds. Land's
rebase still happens in the agent's worktree (git only), then the rebased head's gate runs in a
lane, all while land holds its lock. `land` asks for the highest priority, so the land lock is held
for one lane run, not a cold build. `[gate] retries` (NIT-160) applies in lanes as before.

The whole gate is one request: one switch to the snapshot, then each command that is not skipped,
in order, each run again on failure up to `[gate] retries` (a pass after a failure is recorded as a
flake), stopping at the first that keeps failing. The record's `command` is the gate's commands, one
per line, as the playbook writes them; a later gate of the same tree with the same commands is
answered from it. The worktree is never set up, made whole (a sparse one) or built for its gate. A
repo without `[lanes]` gates in the worktree as before (`playbook::run_gate_as`).

### When a request cannot run

- The snapshot is gone (expired, or the repo was cleaned): the requester gets "snapshot missing",
  not a failure of their code, and `run` makes a new snapshot.
- Switching fails (on Windows, a file the last request's leftover process still holds): the lane
  stops what that request started, by process tree, and tries once more. Then the lane marks itself
  unhealthy and the request goes to another lane, or waits, reported as a lane problem, not a test
  failure. An unhealthy lane is rebuilt from a fresh checkout in the background (its build output
  kept when it can be).
- A lane left mid-request by a crash needs nothing special: every request starts with the forced
  checkout and clean.
- Remote executors: a diff that does not apply on the base there, or a base the remote cannot
  fetch, falls back to a local lane.

### Opt-in executors

`[lanes] executor = "local"` remains the default. `"machine:<name>"` sends runs
and gates to another connected checkout; `"ci"` sends gates to GitHub and keeps
ordinary `run` commands local. A machine-local `executors.json`, beside
`config.json`, must separately authorize the project. A repository's playbook
cannot grant itself permission to publish source or start an arbitrary transport.
No executor is enabled by installing Nitely. Existing LAN backlog tokens do not
authorize execution.

On the sender, an example `executors.json` is:

```json
{
  "machines": {
    "builder": {
      "projects": ["APP"],
      "project": "APP",
      "command": ["ssh", "-oBatchMode=yes", "-oConnectTimeout=10",
        "build-host", "nitely", "executor", "receive", "--project", "APP"]
    }
  }
}
```

The command is an argv array, launched without a local shell. Configure and
verify SSH authentication and the remote command yourself first; Nitely does not
install software, create keys, accept host keys, or modify SSH settings. Use a
dedicated account or restricted SSH command when appropriate. On the receiver,
connect exactly one repository to `APP`, configure its ordinary local lane setup
and limits, and explicitly opt in with `{"receive_projects":["APP"]}`. This
permission allows received source and commands to execute as that account.
Protect this configuration as you would the account's shell access.

The request carries the integration merge-base, a binary Git diff, expected tree,
commands and a unique ID. The receiver fetches that base if needed and applies
the diff in a temporary index; it never modifies the main checkout's index or
files. A matching tree is required before execution. Each selected command runs
in the receiver's ordinary warm lanes, subject to its admission and memory caps;
remote gates currently acquire a lane separately for each command and retry,
with up to three configured retries. Skipped commands and flakes remain in the
reply. Local records identify the executor and do not reserve local build slots
or memory. Remote evidence never fills the local gate-result cache.

Only an unavailable base or rejected patch permits a reported local fallback.
Authentication errors, disconnects, malformed replies, mismatched trees and test
failures do not trigger a second execution locally. The wire request is limited
to 12 MiB and the response to 4 MiB; command transport waits for the project's
lane timeout, clamped to 1–120 minutes. Git transport operations have a 60-second
deadline. This client deadline cannot promise remote cancellation: a receiver
already running may finish, or remain queued on that machine.

Before execution, the receiver reserves the request ID and content digest in a
FULL-synchronous SQLite receipt ledger. Repeating that same request returns its
completed result; an unfinished receipt reports an unknown outcome and never
re-executes. A changed request cannot reuse an ID. The sender's run record retains
the request ID while pending or failed. Read a completed result on the receiver
with `nitely executor result --project APP <request-id>`. The ledger refuses new
requests at 5,000 entries or 128 MiB (plus the last bounded result). Archive it
only after diagnosing unfinished requests, and never reuse archived request IDs.
There is no automatic reconnect or replay.

For CI, set `{"ci_projects":["APP"]}` locally and configure the playbook:

```toml
[lanes]
executor = "ci"
timeout_minutes = 30
ci_checks = [{ name = "test", app_id = 15368 }]
```

Use the exact check names and issuing GitHub App IDs for your workflow. Configure
the workflow to run on `nitely/run/**` push branches; a PR-only workflow will not
run for these requests. Nitely pushes the exact committed SHA to a unique
temporary branch, waits for fresh successful checks at that SHA, records a
checks URL, and deletes its branch using an expected-SHA lease. Missing checks,
skipped/neutral conclusions, old runs, wrong issuers or branches, and incomplete responses
with more than 100 check runs cannot pass. An unconfirmed dispatch or cleanup
reports the exact branch to inspect. CI permission covers source publication;
remote secrets and workflow policy remain the repository owner's responsibility.

### Full suites in GitHub Actions

`executor = "ci"` sends a whole gate to CI and reads checks. To send only the full suites, and keep
quick checks on the person's PC, name them instead (NIT-493):

```toml
[lanes]
ci_commands = ["cargo test --workspace -- --test-threads=12", "cargo clippy --workspace -- -D warnings"]
ci_workflow = "ci.yml"   # the default
# ci_ref = "main"        # the branch whose copy of the workflow runs; unset, the integration branch
```

A gate whose steps include one of those commands, spelled exactly as the gate spells it, pushes
the gate's commit to `refs/nitely/ci/<request>` (a ref of its own: no branch, so no push workflow
fires), and dispatches the workflow with `gh workflow run`, using the gh CLI as the person signed it
in: no token is stored anywhere. The run's inputs are that ref, the commit, its tree and the
commands as JSON; this repo's `ci.yml` shows the job that takes them: one Linux job per command,
in parallel, each failing unless its checkout is exactly that commit and tree. The gate's other
commands run in a lane meanwhile. A local failure ends the gate at once and cancels the run. When the
run completes, each command's result is its job's (time, page, the end of a failed job's log), the
CI request is a `lane_run` row with executor `ci` at that tree, its output the run's address and
how long it queued and ran, and the ref is deleted.

A project that keeps its changes on this computer (docs/local-only.md) sends no ref and no suite:
the commands run in its lanes here.

The approved playbook's `ci_commands` are the opt-in (NIT-515): the ref goes to the repo's own
origin, which submit pushes to anyway. Any request whose command is one of them goes to CI,
whatever its kind: a submit's gate, a land's or a queue batch's, the backstop, or a `run` of
exactly that command. A machine keeps a project local with `{"no_ci_projects":["APP"]}` in its
`executors.json`. With that, without a GitHub origin, without a signed-in gh, or when the push or
the dispatch is refused
(a workflow on that branch without Nitely's inputs, say), the commands run in a lane as before, one
full suite at a time, and the issue says why. Unlike a machine executor, a CI run that dispatched
but cannot report (gh failing five times in a row, or past `timeout_minutes` plus 30 minutes, when
it is cancelled) also falls back to a lane: a second run of a test suite on a throwaway runner
has no side effect to fear. Failed tests in CI are the gate's result and never run again locally.
When a command falls back, the reason heads that command's output in the gate's result or the run's.

Two more go to CI once a playbook has any `ci_commands` (NIT-514). A `run` of a whole Rust suite
with no test filter (`cargo test -p nitely-core`, `cargo test --workspace --lib`) goes there too; a
filtered one (`cargo test -p nitely-core lanes::`), one test target (`--test x`) or a joined command
(`a && b`) stays local. And in a mode whose lands batch (Fast, Careful), a submit that runs the
whole gate (a change that is Full by path) skips its `ci_commands` steps, saying they run when it
lands: the land always gates in full, so the full suite runs once, in CI, and never at submit.

GitHub runs a dispatched workflow only when the file is on the default branch, and runs the copy on
the branch it is dispatched on: a new input works once that branch has it. For other callers
(checkpoint lands, the backstop on main) `executor::suite` takes a `SuiteRequest` (the snapshot, the
commands, and the branch whose workflow runs) and returns the `SuiteEvidence`, or why CI is
unavailable; `dispatch` and `wait` split it, to run something else meanwhile.

Validation so far covers isolated local receiver execution, binary snapshot
reconstruction, request replay/refusal, and CI evidence classification. Real SSH
execution on a second machine and a hosted CI gate require configured hosts and
workflows; these are not established by the local tests.

### The base commit

Each project has one base commit that agents' worktrees are cut from, lanes rest at between
requests, and the reference tree shows. By default it is the integration branch's tip, moved on
every land: switching is cheap for a repo like this one. A playbook can move it on a schedule
instead (`base = "every 4h"`) for repos where moving costs a dependency sync, so syncs happen a few
times a day, not per agent. Agents still rebase onto the real tip at land; the base only decides
how far snapshots are from what the lanes have built.

As built (NIT-201): `base = "every <n>h"` keeps the base in `<lanes dir>/base` (commit and time) and
moves it to the tip once `n` hours have passed. New branches (`start_task`, full or light) and the
reference tree start from it; a branch that already exists is never moved. Lanes still rest at their
last request's snapshot rather than at the base. Without the key, or with `base = "tip"`, nothing
changes.

### Steering agents to `run`

- Instructions: a light worktree's session instructions say that builds and tests go through `run`,
  and why (the worktree has no build output on purpose).
- A hook nudges: the playbook lists heavy commands (`[lanes] heavy = ["^cargo (build|test|clippy)",
  "^npm (ci|install|test|run build)"]`). A PreToolUse hook that sees one run in a light worktree
  answers with a reminder to use `run`. Hooks never block, so the command still runs. The worst case
  is today's behavior: slower, and the build output lands in that worktree. The cleanup below reclaims
  it.
- The crew's brief says the same, and crew workers always start in light worktrees.

### The machine's memory (NIT-266)

On 2026-10-18 the person's PC froze: two lanes each running a full gate, another project's gates
outside lanes, reviews and about 14 agent sessions filled its 63 GB, and nothing ran at lower
priority. So Nitely holds what it starts to the machine:

- **Admission.** A lane request, a gate outside lanes, a review and a new crew worker start only while
  the machine's free memory is above a floor: 20% of memory or 8 GB, whichever is larger, never more
  than half (`memory_floor_gb` in Settings, `NITELY_MEMORY_FLOOR_GB` for one shell; 0 turns it off).
  Within a run's cap of the floor, a request also waits until the last run to start has had 20 s to
  grow, so two requests never both take the same free memory. Free memory is read through the OS
  (`GlobalMemoryStatusEx`, `/proc/meminfo`, `kern.memorystatus_level`), never a shell. A request
  that waits says so (`waiting_memory`: "waiting for memory: 6.2 GB free, new work starts above
  12.8 GB"), in `nitely lanes` and on the strip; it lets its slot and lane go while it waits.
- **A cap per run.** Each lane command, gate command outside lanes, review and crew worker runs in a
  job object (Windows) whose memory is capped: 25% of memory or 16 GB, whichever is smaller
  (`memory_cap_gb`, `NITELY_MEMORY_CAP_GB`). A run that reaches it is stopped and ends as "out of
  memory in the lane", a lane problem and not the code's failure, never the machine's. Elsewhere the
  run's tree is measured every second or two and stopped the same way. Each lane run records its peak
  (`peak_memory`, and a line at the end of its log).
  A run's cap is also at most the memory above the floor shared by the slots (5 slots on 64 GB: 10.2
  GB each), and each run records the cap it started with (`memory_cap`). Admission sets aside what a
  run is expected to take (`memory_reserved`, in `nitely lanes`): the p90 of the peaks its command
  reached in its last 20 runs in its repo, plus a quarter, at least 2 GB, and its full cap for a
  command with no history. A new run starts only while what is set aside for the running runs and
  its own fit above the floor (NIT-323). Setting the caps aside instead left the machine's quick slot
  standing empty with 5 runs going, though real peaks were well under the caps (NIT-363). A run also
  starts only while its own expected peak is free above the floor now, so taking it never brings the
  machine under the floor; on the quick slot, which is past what the slots set aside by design, that
  check of the memory free now decides alone. Each run is still stopped at its cap.
- **Priority.** All of them run at below-normal CPU priority with low I/O and memory priority on
  Windows (the job holds the priority of everything in it; what a command starts inherits the I/O
  priority), and at nice 10 elsewhere. Below normal costs nothing on an idle machine.
- **Gates outside lanes** (a project with no `[lanes]`) hold a machine slot too, as a `lane_run` row
  with executor `worktree`: the scheduler orders them with the rest and "builds N of M" counts them.
- A command a review or a crew worker runs through `nitely run` leaves the review's or worker's job
  for one of its own, so only the lane's cap counts for it.
- A lane command gets a Nitely data folder of the request's own (`NITELY_HOME` in its temporary
  folder; `NITELY_LANE_REAL_HOME=1` on the requester's side keeps theirs), and a build that is not
  installed (a cargo `target/<profile>` program) refuses to upgrade the person's own database, so a
  branch's nitely run by hand never applies its migrations there and locks every installed nitely
  out (NIT-330; `NITELY_UPGRADE_REAL_DATA=1` lets it).

### What each OS gets

The same design everywhere; only lane creation differs.

- **Windows (NTFS):** lanes start cold; light worktrees do the rest (288 files to scan instead of
  9,775 per issue). Defender exclusions help but need admin, so they are only advice in the docs
  ([setup.md](setup.md#faster-builds-on-windows-optional)).
  ReFS block cloning is used where a lane sits on a ReFS volume.
- **macOS (APFS):** a second lane is a `clonefile` copy of the first, build output included, in
  seconds and at almost no disk.
- **Linux:** `cp --reflink=auto` on btrfs or XFS, a cold start elsewhere.

### What the app shows

- **Now** and **Overview:** a lanes strip, one chip per lane: its project, idle or what it is
  running (command, issue, for how long), and the queue length, with the machine's slots ("builds 3
  of 4").
- **Issue timeline:** each run with command, exit, seconds and "Open log", like crew logs.
- **Settings** (NIT-168): the machine budget and each project's lanes (count, size cap, executor,
  base policy). Large-repo mode says, in the project header, when the person's own checkout is
  building. As built (NIT-201): the chip is named "<project> main checkout" and says "building in
  your checkout: …" or "waiting: <why>"; Settings explains the mode and the base schedule.

As built (NIT-205): `lanes_overview` (src-tauri) reads `lanes::status` for every connected repo with
`[lanes]`; `src/lanes.ts` turns it into chips. A lane is unhealthy when its last finished request
there ended in a lane problem (`lane_error`), until a request runs in it again. The strip's "builds N
of M" shows once `lanes_overview` returns `slots` (the scheduler). The timeline's "Open log" opens the
log by run id (`open_lane_log`), which reads the path from the run's record and opens only `.log`
files in the lanes folder. Settings shows what the playbook sets today (count, keep, timeout) and
where the lanes live.

### Moving over

Nothing changes until a project's playbook asks for it (`[lanes]`). Per project:

1. The playbook gets `[lanes]` (count, keep, heavy, executor, base) and `[worktree] mode =
   "light"`. Without them, worktrees and gates work as today.
2. New issues start light. Existing worktrees keep working as full worktrees until they land.
3. `nitely lanes slim` deletes the build directories (the playbook's `keep` list) of worktrees that
   have none of the agent's work in them, after asking, to reclaim the disk at once.
4. A worktree land had to keep because a process still used it (the landing agent's own shell, a
   dev server) is logged on its issue (`worktree_held`). Each later land of the repo removes, under
   its lock, the worktrees of closed issues (Done, Duplicate, Canceled; landed or not) that nothing
   keeps any more: no land kept it on purpose (`--keep`, `land_kept`), the branch is in the
   integration branch, nothing uncommitted or untracked, no crew worker and no process in it. A
   folder git no longer lists, which a land could not finish deleting, goes the same way while its
   `.git` file still names this repo's record of it, or while it is empty (NIT-370); any other is
   listed for a person. Each
   removal is `worktree_removed` on the issue. `nitely lanes leftovers` lists them with
   why each stays, and `--remove` removes the ones that go at once (NIT-340).

### Lane hygiene

A lane over its size cap has its incremental caches (`target/*/incremental`) emptied between
requests. Over twice the cap, its build directories are removed and it builds cold once. The cap is
`[lanes] size_cap_gb`, else twice the lane's baseline and at least 4 GB: the largest build output
(incremental caches aside) over its first 10 requests. So a lane whose first request was small (a
`cargo check` of one crate) does not wipe the full builds after it (NIT-231). Nothing a lane holds is
anyone's work: a lane can be deleted at any moment and rebuilt. As built (NIT-223): the check runs
after each request while the lane is still held, measures only the `keep` directories, keeps the
sizes in the lane's git folder (`nitely-lane-size`: after the last request, the baseline, the
requests served), and says what it trimmed in the run's log. Settings shows each lane's size against
its cap.

What a lane command starts ends with it: on Windows it runs in a job object that kills its whole tree
when the command ends or the requesting process dies, so a crash leaves nothing running in the lane
and a background process (a build daemon, say) does not outlive the request. Elsewhere it runs in its
own process group. A leftover found at the next request is stopped only when both its command and
its start time match what the lane recorded, so a reused pid is never stopped.

## The playbook

```toml
[worktree]
mode = "light"                       # "full" (today) or "light"
sparse = ["crates/nitely-core"]      # optional: cone-mode directories every worktree starts with

[lanes]                              # no [lanes]: no lanes, everything works as before
count = 2                            # lanes for this project on this machine
keep = ["target", "node_modules"]    # build directories a lane keeps between requests (the default):
                                     # a name keeps it at any depth (every package's node_modules),
                                     # a path ("/node_modules", "web/dist") only from the repo's root
timeout_minutes = 30                 # a command running longer is stopped with what it started
heavy = ["^cargo (build|test|clippy)", "^npm (ci|install|test|run build)"]
executor = "local"                   # "local", "machine:<name>" or "ci" (the gate only)
ci_commands = []                     # gate commands that run in GitHub Actions instead (NIT-493)
base = "tip"                         # or "every 4h"
large_repo = false                   # true: the main checkout is the only lane
quick = true                         # false: no quick lane for short runs (off in large-repo mode)
```

## Risks

| Risk | What it costs | Mitigation |
|---|---|---|
| Thrash between unrelated diffs | ~5 s here per switch; a big crate or a C++ target with many dependents pays more | requests from the same issue go to the lane that ran its last one; a shared base keeps snapshots close; a second lane per project when the queue grows |
| Latency: requests queue behind each other | one lane serves about 40 full gates an hour here (85 s each); the retro's busiest day was about 21 an hour | priorities (land first), gates answered from records, two lanes, remote executors |
| Agents build locally out of habit | today's cost for that worktree | instructions, the nudging hook, `nitely lanes slim` |
| A false pass from leftovers in a lane | a change lands that a clean build would reject | the clean keeps only the named build directories; land can ask for a clean lane (`[lanes] land_clean = true`); CI as the executor for land |
| A long test suite dominates | lanes cannot speed this repo's 42 to 63 s suite | run only what a diff needs (`step`, `-p`), and test the suite's own slowness as its own issue |
| Large-repo mode touches the person's checkout | the person's work disturbed | only clean and on the integration branch, under a lock; it never commits, never stashes, never deletes untracked files outside the build directories |

## How it was measured

On 2026-10-17, base `56f6f45` of this repo, on an idle NVMe disk, cargo at 8 jobs:

- (a) `git worktree add`, `npm ci`, then the gate's four commands, timed, and `find`/`du` after each.
- (b) `git worktree add` with no setup; and `--no-checkout`, `sparse-checkout set --cone
  crates/nitely-core`, checkout.
- (c) the cold worktree after its gate as the lane. Three snapshot commits: the revert of a two-file
  nitely-core change, the revert of a four-file frontend change, and a one-line edit at the top of
  `crates/nitely-core/src/lib.rs`. Each request did the forced checkout and clean, then
  `cargo test -p nitely-core --no-run`, the test run, `npm test` and `cargo build -p nitely-cli`. A
  first pass without `--no-run` showed the suite's run time dominating; the second pass timed compile
  and run apart. Then one full gate as a single request.
- (d) `git ls-tree -r -l HEAD` in the large checkout's main repository, which reads objects only;
  cone-mode sets computed from that listing; build output sizes with `du`, which only reads.

### Process-holder path preparation

Cleanup checks which processes hold each worktree before removing it. On Windows, expanding long
and 8.3 path spellings for every directory/process/field pair repeated native filesystem queries.
The scan now prepares directory spellings and process fields once, with no cache across scans.
Parent exclusion, incomplete-list handling, and path component boundaries remain the same.

For [NIT-288](http://127.0.0.1:7423/i/NIT-288), lane 1174 on 2026-10-19 compared both approaches
on the same synthetic snapshot: eight directories, 96 processes, three fields per process, mixed
long/short Windows paths. Three debug-profile runs had median matching times of 2312.8 ms with
per-pair preparation and 94.2 ms with preparation per scan (24.6×), returning identical holders.
The measurement excludes process enumeration and does not establish the cause of a full-gate
timeout. Thread caps, process priorities, memory admission and timeouts are unchanged; the earlier
idle-machine thread/priority matrix remains unmeasured. Reproduce through a build lane with
`cargo test -p nitely-core procs::tests::holder_path_preparation_measurement -- --ignored --nocapture`.

### Submit to landed (NIT-500)

For [NIT-500](http://127.0.0.1:7423/i/NIT-500), measured on 2026-10-22 from the database, read-only.
For each change that landed (`land_queue` reaching `landed`):
- submit is the last finished `submit_job` before the land;
- landed is that `land_queue` row's end;
- full suites are `lane_run` rows whose command is `cargo test --workspace`;
- runs per land come from `land_run.gates`.

Earlier rounds that a review sent back are not counted, so the time starts at the submit that passed.

| Window (UTC) | Agents submitting | Landed | Submit to landed, median / p90 | Full suites per land run | Local full suites at once | Full-suite minutes |
| --- | --- | --- | --- | --- | --- | --- |
| 10-20 00:00 to 10-21 12:00 | 24 | 70 | 5.7 / 69.3 min | 0.3 (max 1) | 3 | 1362 local, 0 CI |
| 10-21 21:17 to 10-22 00:17 | 4 | 16 | 10.9 / 19.1 min | 1.0 (max 1) | 0 | 0 local, 58 CI |
| 10-21 23:17 to 10-22 00:17 | 4 | 6 | 9.6 / 11.8 min | 1.0 (max 1) | 0 | 0 local, 22 CI |

In the last hour, the submit-to-landed time breaks down as follows (medians):
- 0.9 min: the submit job. Gate steps are deferred to the land, and the review takes about 2.5 min.
- 0.2 min: In Review until the agent asks to land.
- 6.3 min: the land, most of it the CI full suite (median 3.1 min) plus rebase, push and the
  queue.

The p90 over three hours (19 min) comes from changes that waited behind another land, or whose
agent asked to land late (In Review to land asked: p90 11 min).

The baseline's low median is misleading. That window includes the post-reboot catch-up, which
landed waiting work without a gate (0.3 gates per land run). Changes that were gated locally waited
behind 22-minute full suites, three at once, which gives the 69-minute p90.

Against the done-when:
- one full run per batch: met;
- never two local full suites at once: met, since full suites now run only in CI;
- median under 10 minutes: met in the last hour (9.6 min), but over three hours it was 10.9 min.

The run had four agents, not the five or more the measurement asks for, and batches seldom held
more than one change (mean 1.07, max 2). So the batching under load is not measured yet. Measure
again during a run with five or more agents.
