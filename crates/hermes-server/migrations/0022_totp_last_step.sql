-- The time step of the last two-factor code a login used. A code is refused at or below it, so
-- one seen over someone's shoulder (or in a log) cannot sign in a second time.
ALTER TABLE users ADD COLUMN totp_last_step INTEGER;
