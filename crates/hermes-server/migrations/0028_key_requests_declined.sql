-- Someone who may approve turned the request down: it is no longer shown to them, and the device
-- is told instead of waiting for good. Asking again clears it.
ALTER TABLE channel_key_requests ADD COLUMN declined INTEGER NOT NULL DEFAULT 0;
