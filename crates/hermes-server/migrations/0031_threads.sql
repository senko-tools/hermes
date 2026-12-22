-- Threads: a channel of kind 'text' inside the channel `parent_id`, with the ID of the message it
-- starts from. It has its messages and read marks; permissions and keys are its parent's.
ALTER TABLE channels ADD COLUMN thread INTEGER NOT NULL DEFAULT 0;
CREATE INDEX channels_threads ON channels(parent_id) WHERE thread = 1;
