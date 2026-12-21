-- Keys that arrive whole and right (docs/e2ee.md).

-- Made with the channel key over who it is for, so clients can check who was let in.
ALTER TABLE channel_keys ADD COLUMN proof TEXT;
-- The device said this is not the channel's key: another device may replace it.
ALTER TABLE channel_keys ADD COLUMN rejected INTEGER NOT NULL DEFAULT 0;

-- What the maker of a key said it is: a signed hash. NULL for epochs of older clients.
ALTER TABLE channel_key_epochs ADD COLUMN check_device TEXT;
ALTER TABLE channel_key_epochs ADD COLUMN check_hash TEXT;
ALTER TABLE channel_key_epochs ADD COLUMN check_sig TEXT;

-- The epochs a waiting device has from elsewhere (its other devices, a backup), as a JSON list.
ALTER TABLE channel_key_requests ADD COLUMN held TEXT NOT NULL DEFAULT '[]';
