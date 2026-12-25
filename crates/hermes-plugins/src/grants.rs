//! What each plugin was allowed, its settings and its own data. All of it lies outside the
//! `plugins` folder, so a plugin that is unpacked there can't bring its own permission along.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::folder::Plugin;
use crate::manifest::{Manifest, Permission};

/// Beside `config.toml`.
const FILE: &str = "plugin-grants.json";
const DATA: &str = "plugin-data";
/// What a plugin may store.
pub const MAX_STORAGE: usize = 1024 * 1024;

/// What one plugin was allowed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    pub on: bool,
    /// Of the files as they were when it was allowed ([`Plugin::fingerprint`]).
    pub fingerprint: String,
    pub permissions: BTreeSet<Permission>,
    pub sites: BTreeSet<String>,
    /// It was allowed as a program with every right.
    pub program: bool,
    /// The chats picked for it.
    pub chats: BTreeSet<String>,
    /// Its settings, as far as they were changed.
    pub settings: Map<String, Value>,
}

/// Every plugin's, by id.
#[derive(Debug, Default)]
pub struct Grants {
    dir: Option<PathBuf>,
    all: BTreeMap<String, Grant>,
}

/// Written beside and moved over, so that it is never half there.
fn write(path: &Path, text: &[u8]) -> io::Result<()> {
    let beside = path.with_extension("new");
    std::fs::write(&beside, text)?;
    std::fs::rename(&beside, path)
}

impl Grants {
    /// Of the config folder `dir`. An unreadable file counts as nothing allowed.
    pub fn load(dir: &Path) -> Grants {
        let all = match std::fs::read(dir.join(FILE)) {
            Ok(text) => serde_json::from_slice(&text).unwrap_or_else(|err| {
                tracing::warn!("{FILE} is not readable, no plugin is on: {err}");
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        Grants {
            dir: Some(dir.to_owned()),
            all,
        }
    }

    pub fn get(&self, id: &str) -> Option<&Grant> {
        self.all.get(id)
    }

    /// Changes what is kept for `id` and saves it.
    pub fn change(&mut self, id: &str, change: impl FnOnce(&mut Grant)) -> io::Result<()> {
        change(self.all.entry(id.to_owned()).or_default());
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        match &self.dir {
            Some(dir) => write(&dir.join(FILE), &serde_json::to_vec_pretty(&self.all)?),
            None => Ok(()),
        }
    }

    /// Allows `plugin` everything it asks for, as it is now, and turns it on.
    pub fn allow(&mut self, plugin: &Plugin) -> io::Result<()> {
        let manifest = &plugin.manifest;
        self.change(&manifest.id, |grant| {
            grant.on = true;
            grant.fingerprint = plugin.fingerprint.clone();
            grant.permissions = manifest.permissions.keys().copied().collect();
            grant.sites = manifest.sites().iter().cloned().collect();
            grant.program = manifest.program.is_some();
            if !grant.permissions.iter().any(|p| p.needs_chats()) {
                grant.chats.clear();
            }
        })
    }

    /// Whether `plugin` may run: it is on, and nothing in it changed since.
    pub fn may_run(&self, plugin: &Plugin) -> bool {
        self.get(&plugin.manifest.id)
            .is_some_and(|g| g.on && g.fingerprint == plugin.fingerprint)
    }

    /// It is on, but was changed since: it has to be allowed again.
    pub fn changed(&self, plugin: &Plugin) -> bool {
        self.get(&plugin.manifest.id)
            .is_some_and(|g| g.on && g.fingerprint != plugin.fingerprint)
    }

    /// What `manifest` asks for is no more than what was allowed.
    pub fn covers(&self, manifest: &Manifest) -> bool {
        self.get(&manifest.id).is_some_and(|g| {
            manifest
                .permissions
                .keys()
                .all(|p| g.permissions.contains(p))
                && manifest.sites().iter().all(|s| g.sites.contains(s))
                && (manifest.program.is_none() || g.program)
        })
    }

    /// The plugin's settings, with defaults for what was not set or no longer fits.
    pub fn settings(&self, manifest: &Manifest) -> Value {
        let set = self.get(&manifest.id).map(|g| &g.settings);
        manifest
            .settings
            .iter()
            .map(|setting| {
                let value = set
                    .and_then(|s| s.get(&setting.key))
                    .filter(|v| setting.takes(v))
                    .cloned()
                    .unwrap_or_else(|| setting.default_value());
                (setting.key.clone(), value)
            })
            .collect::<Map<_, _>>()
            .into()
    }

    /// Ids are checked by [`Manifest::parse`]: nothing in them leads out of the folder.
    fn data_file(&self, id: &str) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(DATA).join(format!("{id}.json")))
    }

    /// What the plugin stored.
    pub fn storage(&self, id: &str) -> Value {
        self.data_file(id)
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|text| serde_json::from_slice(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Map::new()))
    }

    pub fn store(&self, id: &str, data: &Value) -> Result<(), String> {
        let text = serde_json::to_vec(data).map_err(|e| e.to_string())?;
        if text.len() > MAX_STORAGE {
            return Err("it stored more than 1 MB; the last change was not kept".into());
        }
        let Some(path) = self.data_file(id) else {
            return Ok(());
        };
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| write(&path, &text))
            .map_err(|e| format!("its data could not be saved: {e}"))
    }

    /// Forgets the plugin: what it was allowed, its settings and its data.
    pub fn forget(&mut self, id: &str) -> io::Result<()> {
        self.all.remove(id);
        if let Some(path) = self.data_file(id) {
            let _ = std::fs::remove_file(path);
        }
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plugin(text: &str, fingerprint: &str) -> Plugin {
        Plugin {
            dir: PathBuf::new(),
            manifest: Manifest::parse(text).unwrap(),
            files: BTreeMap::new(),
            fingerprint: fingerprint.into(),
        }
    }

    #[test]
    fn what_was_allowed_counts_only_for_the_same_files() {
        let dir = std::env::temp_dir().join(format!("hermes-grants-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = r#"{"id": "org.example.a", "name": "A", "version": "1", "api": 1,
            "permissions": {"storage": {}},
            "settings": [{"key": "n", "type": "number", "label": "N", "default": 3}]}"#;
        let old = plugin(text, "1");
        let mut grants = Grants::load(&dir);
        assert!(!grants.may_run(&old) && !grants.changed(&old));
        grants.allow(&old).unwrap();
        grants
            .change("org.example.a", |g| {
                g.settings.insert("n".into(), "not a number".into());
            })
            .unwrap();
        grants.store("org.example.a", &json!({"a": 1})).unwrap();
        assert!(
            grants
                .store("org.example.a", &json!("x".repeat(MAX_STORAGE)))
                .is_err()
        );

        let mut grants = Grants::load(&dir);
        assert!(grants.may_run(&old));
        assert_eq!(grants.settings(&old.manifest), json!({"n": 3}));
        assert_eq!(grants.storage("org.example.a"), json!({"a": 1}));
        let new = plugin(text, "2");
        assert!(!grants.may_run(&new) && grants.changed(&new) && grants.covers(&new.manifest));
        let more = plugin(
            &text.replace("\"storage\": {}", "\"storage\": {}, \"notify\": {}"),
            "3",
        );
        assert!(!grants.covers(&more.manifest));
        grants.forget("org.example.a").unwrap();
        assert!(!Grants::load(&dir).may_run(&old));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
