-- Polls: a message with options to vote on. The message's text is the question.
CREATE TABLE polls (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  count      INTEGER NOT NULL,             -- how many options there are
  options    TEXT NOT NULL,                -- JSON array of them; empty when they are sealed
  multiple   INTEGER NOT NULL,
  closes_at  INTEGER                       -- unix ms
);

CREATE TABLE poll_votes (
  message_id INTEGER NOT NULL REFERENCES polls(message_id) ON DELETE CASCADE,
  user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  choice     INTEGER NOT NULL,             -- from 0
  PRIMARY KEY (message_id, user_id, choice)
) WITHOUT ROWID;
CREATE INDEX poll_votes_user ON poll_votes(user_id);
