-- What a device says about itself, so its person can tell their sessions apart (#81), and the
-- name they gave it. `last_ip` already exists; it is now filled in and kept current.
ALTER TABLE sessions ADD COLUMN client_version TEXT;
ALTER TABLE sessions ADD COLUMN os TEXT;
ALTER TABLE sessions ADD COLUMN hostname TEXT;
ALTER TABLE sessions ADD COLUMN label TEXT;
