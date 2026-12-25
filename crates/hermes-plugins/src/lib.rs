//! Plugins of the desktop client.
//!
//! A plugin is a folder with a `metadata.json` ([`manifest`]) and Luau text. Reading the folder
//! ([`folder`]) runs nothing. Once turned on it runs in a process of its own ([`host`], started
//! by [`run`]) that has no files, no network and no keys: it asks Hermes for things in the
//! messages of [`protocol`], and Hermes checks each against what its person allowed
//! ([`grants`]).

pub mod folder;
pub mod grants;
pub mod host;
mod lock;
pub mod manifest;
pub mod protocol;
pub mod run;

#[doc(hidden)]
pub use lock::down as lock_down;

/// The first argument of the process a plugin runs in.
pub const HOST_FLAG: &str = "--plugin-host";
/// Of the plugin interface; a plugin says which one it was made for.
pub const API: u32 = 1;
