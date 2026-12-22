-- Issues linked to the agent host threads that work on them (host_threads.rs, NIT-805). Local only:
-- never mirrored. The project is the issue's own, so a project's new key needs no change here.
CREATE TABLE host_thread (
  id          INTEGER PRIMARY KEY,
  host        TEXT NOT NULL,             -- 't3'
  environment TEXT NOT NULL,             -- the host's id for this machine's installation
  thread      TEXT NOT NULL,
  issue_key   TEXT NOT NULL,
  session_id  TEXT NOT NULL,             -- the thread's latest agent session: the owner
  return_url  TEXT NOT NULL,
  native_link TEXT,                      -- accepted | rejected: whether the host's own tracker takes a loopback link
  run_id      TEXT,                      -- the thread's run when last looked at
  host_state  TEXT,
  observed_at INTEGER,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL,
  unlinked_at INTEGER,
  UNIQUE (host, environment, thread, issue_key)
);
CREATE INDEX host_thread_issue ON host_thread (issue_key COLLATE NOCASE);
-- Every agent session a thread has had: a reconnect can start a new one.
CREATE TABLE host_thread_session (
  environment TEXT NOT NULL,
  thread      TEXT NOT NULL,
  session_id  TEXT NOT NULL,
  seen_at     INTEGER NOT NULL,
  PRIMARY KEY (environment, thread, session_id)
);
-- What a thread is to be told (NIT-804, NIT-809), one row per event. The decision stays in `ask`
-- and the approval in `approval`; here are only the delivery, its pickup and the run that followed.
CREATE TABLE host_delivery (
  id              INTEGER PRIMARY KEY,
  link_id         INTEGER NOT NULL,
  issue_key       TEXT NOT NULL,
  kind            TEXT NOT NULL,         -- decision | answer | stopped
  ask_id          INTEGER,
  dedupe          TEXT NOT NULL UNIQUE,
  state           TEXT NOT NULL,         -- waiting | sending | sent | handed_off | done | dismissed
  detail          TEXT NOT NULL DEFAULT '',
  requested       INTEGER NOT NULL DEFAULT 0, -- 1: someone asked for this retry
  attempts        INTEGER NOT NULL DEFAULT 0,
  checks          INTEGER NOT NULL DEFAULT 0,
  next_at         INTEGER NOT NULL DEFAULT 0,
  snoozed_until   INTEGER NOT NULL DEFAULT 0,
  run_before      TEXT,                  -- the thread's run before the send: unchanged means nothing arrived
  claimed_at      INTEGER,               -- when a send began
  sent_at         INTEGER,
  acknowledged_at INTEGER,
  run_id          TEXT,                  -- the run the message started
  outcome         TEXT,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
);
CREATE INDEX host_delivery_open ON host_delivery (state, next_at);
CREATE INDEX host_delivery_issue ON host_delivery (issue_key COLLATE NOCASE);
