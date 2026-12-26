//! `user_volumes.toml`: per-user voice volumes, by instance (PLAN.md section 17), and the
//! volumes of their screen shares' sound under `"share:<instance>"`.
//!
//! ```toml
//! ["hermes.senko.tools"]
//! "1234567890" = 1.5
//!
//! ["share:hermes.senko.tools"]
//! "1234567890" = 0.5
//!
//! # Muted for me.
//! ["muted:hermes.senko.tools"]
//! "1234567890" = 0.0
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hermes_proto::id::Id;

use crate::config::{ConfigError, write_atomic};

pub const USER_VOLUMES_FILE: &str = "user_volumes.toml";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserVolumes {
    /// `None`: kept in memory only (tests).
    path: Option<PathBuf>,
    volumes: BTreeMap<String, BTreeMap<String, f32>>,
}

impl UserVolumes {
    pub fn in_memory() -> Self {
        UserVolumes::default()
    }

    /// Loads `path`; a missing or broken file is an empty list (volumes are not worth failing
    /// over).
    pub fn load(path: &Path) -> Self {
        let volumes = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        UserVolumes {
            path: Some(path.to_owned()),
            volumes,
        }
    }

    /// 0–2; 1 when not set.
    pub fn get(&self, inst: &str, user: Id) -> f32 {
        self.get_in(inst, user)
    }

    /// Sets (1.0 removes the entry) and saves.
    pub fn set(&mut self, inst: &str, user: Id, volume: f32) -> Result<(), ConfigError> {
        self.set_unsaved(inst, user, volume);
        self.save()
    }

    /// Sets (1.0 removes the entry) without saving; returns the volume as stored (clamped).
    pub(crate) fn set_unsaved(&mut self, inst: &str, user: Id, volume: f32) -> f32 {
        self.set_in(inst.to_owned(), user, volume)
    }

    /// The volume of `user`'s screen share sound (a slider position); 1 when not set.
    pub fn get_share(&self, inst: &str, user: Id) -> f32 {
        self.get_in(&share_key(inst), user)
    }

    /// Sets the volume of `user`'s screen share sound (1.0 removes the entry) and saves.
    pub fn set_share(&mut self, inst: &str, user: Id, volume: f32) -> Result<(), ConfigError> {
        self.set_share_unsaved(inst, user, volume);
        self.save()
    }

    /// [`set_share`](Self::set_share) without saving; returns the volume as stored (clamped).
    pub(crate) fn set_share_unsaved(&mut self, inst: &str, user: Id, volume: f32) -> f32 {
        self.set_in(share_key(inst), user, volume)
    }

    /// Whether I muted `user` for myself.
    pub fn muted(&self, inst: &str, user: Id) -> bool {
        self.get_in(&mute_key(inst), user) == 0.0
    }

    /// Mutes `user` for myself, without saving.
    pub(crate) fn set_muted_unsaved(&mut self, inst: &str, user: Id, muted: bool) {
        self.set_in(mute_key(inst), user, if muted { 0.0 } else { 1.0 });
    }

    fn get_in(&self, table: &str, user: Id) -> f32 {
        self.volumes
            .get(table)
            .and_then(|users| users.get(&user.to_string()))
            .copied()
            .unwrap_or(1.0)
    }

    fn set_in(&mut self, table: String, user: Id, volume: f32) -> f32 {
        let volume = volume.clamp(0.0, hermes_audio::MAX_VOLUME);
        let users = self.volumes.entry(table).or_default();
        if (volume - 1.0).abs() < f32::EPSILON {
            users.remove(&user.to_string());
        } else {
            users.insert(user.to_string(), volume);
        }
        self.volumes.retain(|_, users| !users.is_empty());
        volume
    }

    pub(crate) fn save(&self) -> Result<(), ConfigError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = toml::to_string(&self.volumes).expect("volumes serialize");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| ConfigError::Io(parent.to_owned(), e))?;
        }
        let text = format!("# Per-user voice volumes, managed by Hermes.\n{text}");
        write_atomic(path, text.as_bytes()).map_err(|e| ConfigError::Io(path.to_owned(), e))
    }
}

/// The table of an instance's share volumes (an address never contains `:` before a host).
fn share_key(inst: &str) -> String {
    format!("share:{inst}")
}

/// The table of the people I muted for myself: 0 for each.
fn mute_key(inst: &str) -> String {
    format!("muted:{inst}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_round_trip() {
        let dir = std::env::temp_dir().join(format!("hermes-volumes-{}", std::process::id()));
        let path = dir.join(USER_VOLUMES_FILE);
        let mut volumes = UserVolumes::load(&path);
        assert_eq!(volumes.get("a", Id(1)), 1.0);
        volumes.set("a", Id(1), 1.5).unwrap();
        volumes.set("a", Id(2), 9.0).unwrap();
        let loaded = UserVolumes::load(&path);
        assert_eq!(loaded.get("a", Id(1)), 1.5);
        assert_eq!(loaded.get("a", Id(2)), 3.0);
        assert_eq!(loaded.get("b", Id(1)), 1.0);
        // Share volumes are separate.
        volumes.set_share("a", Id(1), 0.25).unwrap();
        let loaded = UserVolumes::load(&path);
        assert_eq!(loaded.get_share("a", Id(1)), 0.25);
        assert_eq!(loaded.get("a", Id(1)), 1.5);
        assert_eq!(loaded.get_share("a", Id(2)), 1.0);
        volumes.set_muted_unsaved("a", Id(2), true);
        volumes.save().unwrap();
        let loaded = UserVolumes::load(&path);
        assert!(loaded.muted("a", Id(2)) && !loaded.muted("a", Id(1)));
        volumes.set_muted_unsaved("a", Id(2), false);
        assert!(!volumes.muted("a", Id(2)));
        volumes.set_share("a", Id(1), 1.0).unwrap();
        volumes.set("a", Id(1), 1.0).unwrap();
        volumes.set("a", Id(2), 1.0).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().lines().count() <= 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unsaved_changes_are_clamped_and_wait_for_save() {
        let dir =
            std::env::temp_dir().join(format!("hermes-volumes-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(USER_VOLUMES_FILE);
        let mut volumes = UserVolumes::load(&path);
        assert_eq!(volumes.set_unsaved("a", Id(1), -1.0), 0.0);
        assert_eq!(
            volumes.set_unsaved("a", Id(2), 9.0),
            hermes_audio::MAX_VOLUME
        );
        assert_eq!(volumes.set_share_unsaved("a", Id(1), 0.5), 0.5);
        assert_eq!(volumes.get("a", Id(1)), 0.0);
        assert!(!path.exists());
        volumes.save().unwrap();
        assert_eq!(UserVolumes::load(&path), volumes);
        let _ = std::fs::remove_dir_all(dir);
    }
}
