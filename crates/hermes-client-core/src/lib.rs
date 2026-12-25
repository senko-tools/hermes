//! Shared client logic used by the GUI and TUI clients (PLAN.md section 14): instances,
//! certificate pinning, tokens, the REST and gateway clients, the store, optimistic sending,
//! notifications, slash commands, view helpers, the client config, and voice with the audio
//! engine.

pub mod address;
pub mod channel_keys;
pub mod commands;
pub mod compress;
pub mod config;
mod core;
pub mod crash;
pub mod device;
pub mod diagnostics;
pub mod e2ee;
pub mod email;
pub mod files;
pub mod gateway;
pub mod key_backup;
pub mod key_recovery;
pub mod key_transfer;
pub mod known_hosts;
pub mod link_preview;
pub mod logs;
pub mod menus;
pub mod net;
pub mod notify;
pub mod os_open;
pub mod password;
pub mod picture;
mod picture_cache;
pub mod plugin_net;
pub mod profile;
pub mod read_marks;
pub mod remote_file;
pub mod rest;
pub(crate) mod retry;
pub mod search_index;
pub mod secure;
pub mod servers;
pub mod store;
pub(crate) mod sync;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod time;
pub mod tls;
pub mod tokens;
pub mod update;
pub mod update_full;
pub mod update_store;
pub mod updater;
pub mod view;
pub mod voice;
pub mod volumes;
pub mod window_state;

pub use crate::core::{
    CertStatus, Core, CoreError, CoreEvent, CoreEvents, CoreOptions, DEFAULT_CHANNEL_STATE_MAX_AGE,
    Draft, InstanceId, MAX_QUEUED, Probe, Store, StoreRef, content_type, now_ms, uuid_v4,
};
pub use hermes_audio as audio;
pub use hermes_proto as proto;
pub use voice::VoiceStatus;
