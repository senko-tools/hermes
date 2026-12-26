//! Shared client logic used by the GUI and TUI clients (PLAN.md section 14): instances,
//! certificate pinning, tokens, the REST and gateway clients, the store, optimistic sending,
//! notifications, slash commands, view helpers, the client config, and voice with the audio
//! engine.
//!
//! Without the feature `app` only what a bot needs is there: the encryption and the REST and
//! gateway clients (`hermes-bot`).
#![cfg_attr(not(feature = "app"), allow(dead_code))]

pub mod address;
pub mod bot_key;
#[cfg(feature = "app")]
pub mod bots;
#[cfg(feature = "app")]
pub mod channel_keys;
#[cfg(feature = "app")]
pub mod commands;
#[cfg(feature = "app")]
pub mod compress;
#[cfg(feature = "app")]
pub mod config;
#[cfg(feature = "app")]
mod core;
#[cfg(feature = "app")]
pub mod crash;
#[cfg(feature = "app")]
pub mod device;
#[cfg(feature = "app")]
pub mod diagnostics;
pub mod disk;
pub mod e2ee;
#[cfg(feature = "app")]
pub mod email;
#[cfg(feature = "app")]
pub mod files;
pub mod gateway;
#[cfg(feature = "app")]
pub mod key_backup;
#[cfg(feature = "app")]
pub mod key_recovery;
#[cfg(feature = "app")]
pub mod key_transfer;
#[cfg(feature = "app")]
pub mod known_hosts;
#[cfg(feature = "app")]
pub mod link_preview;
#[cfg(feature = "app")]
pub mod logs;
#[cfg(feature = "app")]
pub mod menus;
pub mod net;
#[cfg(feature = "app")]
pub mod notify;
#[cfg(feature = "app")]
pub mod os_open;
#[cfg(feature = "app")]
pub mod password;
#[cfg(feature = "app")]
pub mod picture;
#[cfg(feature = "app")]
mod picture_cache;
pub mod plugin_net;
#[cfg(feature = "app")]
pub mod profile;
pub mod progress;
#[cfg(feature = "app")]
pub mod read_marks;
#[cfg(feature = "app")]
pub mod readable_export;
#[cfg(feature = "app")]
pub mod remote_file;
pub mod rest;
pub(crate) mod retry;
#[cfg(feature = "app")]
pub mod search_index;
#[cfg(feature = "app")]
pub mod secure;
#[cfg(feature = "app")]
pub mod servers;
#[cfg(feature = "app")]
pub mod store;
pub(crate) mod sync;
#[cfg(all(feature = "app", any(test, feature = "testing")))]
pub mod testing;
#[cfg(feature = "app")]
pub mod time;
pub mod tls;
#[cfg(feature = "app")]
pub mod tokens;
#[cfg(feature = "app")]
pub mod update;
#[cfg(feature = "app")]
pub mod update_full;
#[cfg(feature = "app")]
pub mod update_store;
#[cfg(feature = "app")]
pub mod updater;
#[cfg(feature = "app")]
pub mod view;
#[cfg(feature = "app")]
pub mod voice;
#[cfg(feature = "app")]
pub mod volumes;
#[cfg(feature = "app")]
pub mod window_state;

#[cfg(feature = "app")]
pub use crate::core::{
    CertStatus, Core, CoreError, CoreEvent, CoreEvents, CoreOptions, DEFAULT_CHANNEL_STATE_MAX_AGE,
    Draft, InstanceId, MAX_QUEUED, Probe, Store, StoreRef, content_type, now_ms, uuid_v4,
};
#[cfg(feature = "app")]
pub use hermes_audio as audio;
pub use hermes_proto as proto;
#[cfg(feature = "app")]
pub use voice::VoiceStatus;
