-- A server's own emoji. The emoji's ID is its picture's.
CREATE TABLE custom_emojis (
  id         INTEGER PRIMARY KEY REFERENCES attachments(id) ON DELETE CASCADE,
  space_id   INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  name       TEXT NOT NULL,
  created_by INTEGER NOT NULL REFERENCES users(id),
  UNIQUE (space_id, name)
);
