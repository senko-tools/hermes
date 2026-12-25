//! Runs a bot for Hermes (docs/bots.md). This program has the bot's key: it signs in, opens what
//! is sent to the bot and seals what it answers. The bot's script runs in a process of its own
//! that has no files, no network and no key ([`hermes_plugins::host`]), and asks this one.

pub mod folder;
pub mod link;
pub mod run;
