-- The voice channel for members who are away from their computer, and after how many minutes.
ALTER TABLE spaces ADD COLUMN afk_channel_id INTEGER REFERENCES channels (id) ON DELETE SET NULL;
ALTER TABLE spaces ADD COLUMN afk_minutes INTEGER NOT NULL DEFAULT 10;
