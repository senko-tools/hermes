-- Feed channels: kind 'text', where only webhooks post. Never encrypted, as the server gets the
-- posts from outside.
ALTER TABLE channels ADD COLUMN feed INTEGER NOT NULL DEFAULT 0;

CREATE TABLE webhooks (
  id           INTEGER PRIMARY KEY,
  channel_id   INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  name         TEXT NOT NULL,
  token_hash   BLOB NOT NULL,              -- SHA-256; whoever has the token can post
  created_by   INTEGER NOT NULL REFERENCES users(id),
  created_at   INTEGER NOT NULL,           -- unix ms
  last_used_at INTEGER
);
CREATE INDEX webhooks_channel ON webhooks(channel_id);

-- Which messages webhooks posted, and as whom. `messages.author_id` is who made the webhook.
CREATE TABLE webhook_posts (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  webhook_id INTEGER NOT NULL,             -- it may be gone
  name       TEXT NOT NULL
);
