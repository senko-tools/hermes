-- Who says that the account's own key pair belongs to it: a device of the account, by signing it.
-- The people it writes to can check that, so they need no warning about a new device.
ALTER TABLE devices ADD COLUMN vouch_by TEXT;
ALTER TABLE devices ADD COLUMN vouch_sig TEXT;
