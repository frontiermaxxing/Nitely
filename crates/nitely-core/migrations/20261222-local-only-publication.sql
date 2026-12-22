-- Local only (NIT-806): a project whose changes land here and are never pushed. No row: it pushes
-- to origin, as before.
CREATE TABLE project_publication (
 project TEXT PRIMARY KEY REFERENCES project(key) DEFERRABLE INITIALLY DEFERRED,
 local_only INTEGER NOT NULL DEFAULT 0 CHECK(local_only IN (0, 1)),
 revision INTEGER NOT NULL DEFAULT 0,
 updated_at INTEGER NOT NULL,
 updated_by TEXT NOT NULL
);
-- A land handed in to wait stays local when it was handed in as local.
ALTER TABLE land_job ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0;
-- The issue's latest submit asked to stay local: its land after an approval pushes nothing either.
ALTER TABLE issue ADD COLUMN submitted_local INTEGER NOT NULL DEFAULT 0;
