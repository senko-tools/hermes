-- Bots (docs/bots.md): accounts that programs run. They sign in with a token (a row in `sessions`)
-- and have no password.
CREATE TABLE bots (
  user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  owner_id   INTEGER NOT NULL REFERENCES users(id),
  public     INTEGER NOT NULL DEFAULT 0,   -- others may add it to their servers
  commands   TEXT NOT NULL DEFAULT '[]',   -- JSON, as the bot said
  created_at INTEGER NOT NULL
);
CREATE INDEX bots_owner ON bots(owner_id);

-- What a bot may do in a server, and who said so: it never has more rights than they do.
CREATE TABLE space_bots (
  space_id    INTEGER NOT NULL,
  bot_id      INTEGER NOT NULL,
  added_by    INTEGER NOT NULL REFERENCES users(id),
  permissions INTEGER NOT NULL,
  added_at    INTEGER NOT NULL,
  PRIMARY KEY (space_id, bot_id),
  FOREIGN KEY (space_id, bot_id) REFERENCES space_members(space_id, user_id) ON DELETE CASCADE
) WITHOUT ROWID;

-- The public half of a channel's letterbox, for each of its keys: bots seal messages to it that
-- only those who hold the channel's key can open. Signed by the member whose app said so.
CREATE TABLE channel_letterboxes (
  channel_id INTEGER NOT NULL,
  epoch      INTEGER NOT NULL,
  key        TEXT NOT NULL,
  user_id    INTEGER NOT NULL,
  device_id  TEXT NOT NULL,
  sig        TEXT NOT NULL,
  PRIMARY KEY (channel_id, epoch),
  FOREIGN KEY (channel_id, epoch) REFERENCES channel_key_epochs(channel_id, epoch) ON DELETE CASCADE
) WITHOUT ROWID;
