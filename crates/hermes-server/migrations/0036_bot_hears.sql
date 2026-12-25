-- What a bot is told of a server beyond what people send it: 1 joins and leaves, 2 moderation.
ALTER TABLE space_bots ADD COLUMN hears INTEGER NOT NULL DEFAULT 0;
