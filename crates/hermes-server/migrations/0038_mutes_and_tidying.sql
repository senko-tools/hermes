-- A moderator's mute or deafen lasts until it is taken back, not until the member rejoins.
ALTER TABLE space_members ADD COLUMN voice_mute INTEGER NOT NULL DEFAULT 0;
ALTER TABLE space_members ADD COLUMN voice_deaf INTEGER NOT NULL DEFAULT 0;

-- "About me" stayed when an account was deleted for good.
UPDATE users SET bio = '' WHERE bio <> '' AND disabled = 1 AND password_hash = '!'
  AND username = 'deleted-' || id;

-- Those deleted people also stayed in their group DMs, which kept an owner who is gone.
DELETE FROM dm_recipients
  WHERE channel_id IN (SELECT id FROM channels WHERE kind = 'group_dm')
    AND user_id IN (SELECT id FROM users WHERE disabled = 1 AND password_hash = '!'
                      AND username = 'deleted-' || id);
UPDATE channels SET owner_id =
    (SELECT MIN(r.user_id) FROM dm_recipients r WHERE r.channel_id = channels.id)
  WHERE kind = 'group_dm' AND owner_id IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM dm_recipients r
                    WHERE r.channel_id = channels.id AND r.user_id = channels.owner_id);
DELETE FROM channels WHERE kind = 'group_dm'
  AND NOT EXISTS (SELECT 1 FROM dm_recipients r WHERE r.channel_id = channels.id);

-- What the hourly clean-up looks for.
CREATE INDEX messages_deleted ON messages(id) WHERE deleted = 1;
