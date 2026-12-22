-- Email addresses, for servers that use email ([email] in the config): only confirmed ones.
ALTER TABLE users ADD COLUMN email TEXT;
CREATE INDEX users_email ON users (email) WHERE email IS NOT NULL;

-- Codes that were mailed and not used yet, as hashes.
CREATE TABLE email_codes (
    code_hash  BLOB PRIMARY KEY,
    purpose    TEXT NOT NULL CHECK (purpose IN ('register', 'confirm', 'reset')),
    -- Nobody yet when registering.
    user_id    INTEGER REFERENCES users (id) ON DELETE CASCADE,
    email      TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;
CREATE INDEX email_codes_user ON email_codes (user_id);
