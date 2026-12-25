-- The channels a bot reads, and who let it. It gets no key older than `from_epoch`, the one that was
-- made when it was let in.
CREATE TABLE bot_reads (
  channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  space_id   INTEGER NOT NULL,
  bot_id     INTEGER NOT NULL,
  allowed_by INTEGER NOT NULL REFERENCES users(id),
  from_epoch INTEGER NOT NULL,
  allowed_at INTEGER NOT NULL,
  PRIMARY KEY (channel_id, bot_id),
  FOREIGN KEY (space_id, bot_id) REFERENCES space_bots(space_id, bot_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX bot_reads_bot ON bot_reads(space_id, bot_id);
