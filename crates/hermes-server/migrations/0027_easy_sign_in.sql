-- Easy sign-in (docs/e2ee.md): the password stays on the device, which sends a secret made from
-- it. NULL: an account from before, whose password itself is sent.
ALTER TABLE users ADD COLUMN password_kdf TEXT;

-- The locks of a backup's key. Both NULL and relock 0: a backup sealed with a recovery key itself.
ALTER TABLE key_backups ADD COLUMN password_lock TEXT;
ALTER TABLE key_backups ADD COLUMN recovery_lock TEXT;
-- The password was changed without renewing its lock.
ALTER TABLE key_backups ADD COLUMN relock INTEGER NOT NULL DEFAULT 0;

-- The key pair of the account itself: no session's, at most one in use.
ALTER TABLE devices ADD COLUMN account INTEGER NOT NULL DEFAULT 0;

-- Makes the salts given out for names nobody has, so they stay the same.
INSERT INTO instance_settings (key, value) VALUES ('prelogin_secret', lower(hex(randomblob(32))));
