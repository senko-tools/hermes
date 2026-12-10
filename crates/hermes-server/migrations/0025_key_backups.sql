-- An account's keys sealed with its recovery key, which the server never sees (docs/e2ee.md,
-- "Recovery key"). One per account; deleted with it.
CREATE TABLE key_backups (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    data TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
