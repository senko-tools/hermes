-- A deleted account first waits out a grace period, during which signing in can restore it
-- (#87): when it was asked for, and whether its messages go too when it is purged.
ALTER TABLE users ADD COLUMN deletion_requested_at INTEGER;
ALTER TABLE users ADD COLUMN delete_messages_on_purge INTEGER NOT NULL DEFAULT 0;
-- Instance owners (#89): made and unmade only with the server's command line. The oldest admin,
-- who could not be demoted by other admins until now, becomes the first owner.
ALTER TABLE users ADD COLUMN instance_owner INTEGER NOT NULL DEFAULT 0;
UPDATE users SET instance_owner = 1
WHERE id = (SELECT MIN(id) FROM users WHERE instance_admin = 1);
