-- What agents recorded about a question that no longer waits (NIT-802): a decision the person gave
-- elsewhere, or a withdrawal. Never an answer: `ask.answer` stays the person's own. Rows are kept;
-- one that no longer stands says how it ended, who ended it and why.
CREATE TABLE ask_reconciliation (
  id               INTEGER PRIMARY KEY,
  ask_id           INTEGER NOT NULL,
  outcome          TEXT NOT NULL CHECK(outcome IN ('decision', 'withdrawn')),
  decision         TEXT NOT NULL,     -- what was decided, or why the question is obsolete
  scope            TEXT NOT NULL,     -- what the decision covers, and what it does not
  source_thread    TEXT NOT NULL,     -- the chat it comes from
  said_at          INTEGER,           -- when the person said it
  original_wording TEXT,              -- the person's words, as quoted by the agent
  evidence         TEXT NOT NULL,
  recorded_by      TEXT NOT NULL,     -- the agent, never the person
  recorded_at      INTEGER NOT NULL,
  replaces         INTEGER,           -- the record it was knowingly recorded over
  state            TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active', 'replaced', 'reopened', 'answered')),
  ended_by         TEXT,
  ended_at         INTEGER,
  ended_reason     TEXT
);
CREATE INDEX ask_reconciliation_ask ON ask_reconciliation(ask_id);
CREATE UNIQUE INDEX ask_reconciliation_active ON ask_reconciliation(ask_id) WHERE state = 'active';
