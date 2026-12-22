//! The integration tests, in one binary so it links once.

mod common;

mod attachments;
mod auth;
mod channel_keys;
mod channels;
mod cli;
mod consistency;
mod deletion;
mod devices_query;
mod dms;
mod e2ee;
mod emojis;
mod endpoints;
mod events;
mod friends;
mod gateway;
mod invites;
mod key_recovery;
mod lifecycle;
mod limits;
mod live_settings;
mod members;
mod mentions_inbox;
mod messages;
mod pages;
mod polls;
mod reactions;
mod roles;
mod spaces;
mod threads;
mod updates;
mod users;
mod voice;
mod voice_lifecycle;
mod webhooks;
