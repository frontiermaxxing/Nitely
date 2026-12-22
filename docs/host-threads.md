# T3 Code threads

An issue can be linked to the [T3 Code](https://t3.codes) thread that works on it, so you get from
one to the other, the thread hears when you answer its question, and work whose thread stopped does
not sit In Progress for good. The link is local: nothing is made in a remote tracker, the issue
[mirror](mirror.md) does not publish it, and Nitely opens no new listener. Back to the
[README](../README.md).

## The link

An agent in a T3 thread that calls `start_task`, `next_task`, `quick_start` or `ask` links the issue
to its thread. Nitely knows the thread from `T3CODE_THREAD_ID` and the installation from
`userdata/environment-id` in T3's folder (`T3CODE_HOME`, else `~/.t3`). The issue's timeline gets a
link back to the thread; `get_issue` lists its `threads`.

When Nitely cannot tell the thread, link it by hand:

- MCP: `link_thread { key, thread }`, with the id from `T3CODE_THREAD_ID` in the agent's shell
- Terminal: `nitely threads link APP-12`, in the thread's own shell, or with `--thread` and `--session`

`link_thread` returns `[APP-12](http://127.0.0.1:7423/i/APP-12)` for the agent's reply. T3's own
`link_issue` may refuse a loopback address. The agent then says so once (`native_link: "rejected"`),
and every later agent in that installation is told not to try. A badge in T3's own interface needs
T3 to support local trackers; Nitely cannot add one.

`unlink` removes a link, and an automatic link never brings it back.

## What a thread is told

| Event | When |
| --- | --- |
| `decision` | its question still waits for you |
| `answer` | you answered, and its agent has not read the answer |
| `stopped` | its run ended and the issue it holds is still In Progress |

Each is recorded once. The decision itself stays with the ask, and an approval stays an approval:
an event only says whether the thread was told (`sent_at`), whether the agent read the answer
(`acknowledged_at`), and how the run that followed ended (`outcome`).

With no setting, nothing is sent. `ask` gives the agent a link to show in the thread, and a Claude
Code session that starts or resumes in the thread is told what is open. Any agent also gets answers
as notices on its next Nitely call. Sessions the same thread had before count as the same asker.

### Letting the app look at threads, or write to them

`thread_delivery` in `config.json` (in the folder `nitely where` prints) is your choice for this
machine; agents have no tool that changes it:

```json
{ "thread_delivery": "observe" }
```

- `"observe"`: once a minute the app looks at threads that are owed something or went quiet, and puts
  what needs you in the Inbox under updates.
- `"send"`: it also tells an idle thread that its question is answered. **This starts a turn in the
  thread**, which uses your agent's subscription. The message holds links, not your words.

`nitely threads tick` does one round by hand, under the same setting (without one, it only looks).

### When it does not send

A message goes only to a thread whose last run completed. A busy or snoozed thread, or one waiting
on a question of its own, is looked at again later: T3 would take the message as the answer to that
question. A canceled, archived, settled or deleted thread is never woken, not even by a retry; you
get one Inbox notice with a link. Nothing is sent while the project is archived or its crew paused,
while a submit, land or crew worker runs for the issue, or while the issue waits for you, and nothing
once another agent holds it.

## After a crash or a restart

Everything is in the database, so the next round goes on from there, also when T3 was closed.

- A send is recorded before it starts. If its process dies, Nitely waits ten minutes and looks for
  the message in the thread. It sends again only when the thread has not run since, and at most twice
  in all. When it cannot tell, it hands over to you.
- A linked thread that was quiet for ten minutes is asked for its state. If its run failed, was
  interrupted or canceled, its session ends on the board, so another agent can take the issue, and
  you get a notice. A run that completed with the issue still In Progress is reported after six hours.
- A stopped run is not restarted by itself. With `"send"`, `nitely threads retry <id>` or
  `thread_events { action: "retry", id }` asks for one more turn, only for the agent that still holds
  the issue. The message tells it to check what already took effect before it repeats anything.

`nitely threads list` shows links and events; `dismiss <id>` and `snooze <id> <minutes>` quiet one.

## Limits

- Between Nitely's look and its send there is a moment (about a second) in which a thread can ask a
  question; T3 has no way to send only when idle. The message could then answer that question.
- Only Claude Code has a session-start hook that adds to the session. Other agents hear what is open
  on their next Nitely call. An agent that does not pass `T3CODE_THREAD_ID` on to its MCP servers
  links with `link_thread`.
- Only threads of T3 Code on this machine: a thread in a linked environment is not reached.
- Crew workers are not linked: the [crew](crew.md) watches them itself.
