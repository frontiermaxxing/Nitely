-- The failures behind each repair card Nitely files when a goal branch cannot take main (NIT-810):
-- which heads failed to merge, so the card closes only once the goal branch holds both of them. A
-- card has one row per failure it stands for.
CREATE TABLE goal_repair (
 id INTEGER PRIMARY KEY,
 goal_id INTEGER NOT NULL,
 branch TEXT NOT NULL,
 issue_key TEXT NOT NULL,
 -- The goal branch's head and the main commit whose merge failed.
 goal_head TEXT NOT NULL,
 main_head TEXT NOT NULL,
 reason TEXT NOT NULL,
 -- What failed, without the commits, to tell the same failure again from another; null when unknown.
 signature TEXT,
 -- The card's last event when it was filed: any later one that is not Nitely's own is someone's.
 -- 0 for a card filed before this table.
 filed_event INTEGER NOT NULL,
 -- A head whose merge passed, written before the goal branch moves to it, so a run that stopped
 -- between the two is finished by the next.
 passed_head TEXT,
 -- open, resolved (the card closed) or kept (the goal recovered; the card is left for review).
 state TEXT NOT NULL DEFAULT 'open' CHECK(state IN ('open','resolved','kept')),
 recovered_head TEXT,
 note TEXT,
 failed_at INTEGER NOT NULL,
 ended_at INTEGER,
 UNIQUE (issue_key, goal_head, main_head)
);
CREATE INDEX goal_repair_goal ON goal_repair(goal_id, state);
