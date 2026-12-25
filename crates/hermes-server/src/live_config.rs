//! Settings an instance admin can change in the app while the server runs. They go over the
//! config file, are kept in the database, and follow the same rules ([`Config::check`]).
//!
//! Left to the file: the network, TLS, where data is, the limits that protect the machine, and
//! whether messages have to be encrypted, which nobody should turn off by a slip.

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::Config;

/// One setting: its key as in the config file.
struct Setting {
    key: &'static str,
    /// The largest number, or the most characters.
    max: u64,
    /// Deletes what people have, now or later: for instance owners only.
    owner: bool,
}

const fn setting(key: &'static str, max: u64) -> Setting {
    Setting {
        key,
        max,
        owner: false,
    }
}

const fn owner(key: &'static str, max: u64) -> Setting {
    Setting {
        key,
        max,
        owner: true,
    }
}

const SETTINGS: &[Setting] = &[
    setting("instance.name", 64),
    setting("instance.description", 500),
    setting("storage.max_upload_mb", 10_240),
    setting("storage.max_total_storage_gb", 1_000_000),
    setting("storage.max_user_storage_mb", 100_000_000),
    setting("storage.limit_includes_messages", 0),
    setting("storage.thumbnails", 0),
    setting("limits.max_spaces_per_user", 10_000),
    setting("limits.max_message_length", 20_000),
    setting("limits.max_group_dm_size", 100),
    setting("limits.messages_per_5s", 1000),
    setting("limits.session_idle_days", 3650),
    setting("limits.max_sessions_per_user", 10_000),
    setting("limits.max_mentions_per_message", 1000),
    setting("limits.invite_default_days", 3650),
    setting("limits.invite_max_days", 3650),
    setting("limits.max_files_per_message", 100),
    setting("limits.max_reactions_per_message", 200),
    setting("limits.max_slowmode_minutes", 10_080),
    setting("limits.max_pins_per_channel", 10_000),
    setting("privacy.dm_policy", 32),
    setting("email.mode", 32),
    owner("privacy.message_retention_days", 36_500),
    owner("privacy.deleted_message_retention_days", 36_500),
    owner("privacy.audit_retention_days", 36_500),
    owner("accounts.deletion_grace_days", 3650),
    owner("accounts.delete_messages_on_removal", 0),
    setting("bots.enabled", 0),
    setting("bots.who_can_create", 32),
    setting("bots.max_per_user", 1000),
    setting("voice.default_bitrate", 510_000),
    setting("voice.max_bitrate", 510_000),
    setting("voice.max_users_per_room", 1000),
];

/// Before the key of a setting in the `instance_settings` table.
pub const PREFIX: &str = "config.";

pub type Values = BTreeMap<String, Value>;
/// What is wrong, by key.
pub type Problems = BTreeMap<String, String>;

/// The keys only an instance owner may change.
pub fn owner_only() -> impl Iterator<Item = &'static str> {
    SETTINGS.iter().filter(|s| s.owner).map(|s| s.key)
}

/// Every setting as it is in `config`.
pub fn values(config: &Config) -> Values {
    SETTINGS
        .iter()
        .filter_map(|s| Some((s.key.to_owned(), get(config, s.key)?)))
        .collect()
}

fn get(config: &Config, key: &str) -> Option<Value> {
    fn of(section: &impl Serialize, name: &str) -> Option<Value> {
        serde_json::to_value(section).ok()?.get(name).cloned()
    }
    let (section, name) = key.split_once('.')?;
    match section {
        "instance" => of(&config.instance, name),
        "storage" => of(&config.storage, name),
        "limits" => of(&config.limits, name),
        "privacy" => of(&config.privacy, name),
        "accounts" => of(&config.accounts, name),
        "bots" => of(&config.bots, name),
        "voice" => of(&config.voice, name),
        "email" => of(&config.email, name),
        _ => None,
    }
}

fn set(config: &mut Config, key: &str, value: Value) -> Result<(), String> {
    fn of<T: Serialize + DeserializeOwned>(
        section: &mut T,
        name: &str,
        value: Value,
    ) -> Result<(), String> {
        let mut all = serde_json::to_value(&*section).map_err(|err| err.to_string())?;
        all[name] = value;
        *section = serde_json::from_value(all).map_err(|err| err.to_string())?;
        Ok(())
    }
    let unknown = || "cannot be changed here".to_owned();
    let rule = (SETTINGS.iter().find(|s| s.key == key)).ok_or_else(unknown)?;
    let too_much = match &value {
        Value::Number(n) => n.as_u64().is_none_or(|n| n > rule.max),
        Value::String(text) => text.chars().count() as u64 > rule.max,
        _ => false,
    };
    if too_much {
        return Err(format!("must be at most {}", rule.max));
    }
    let (section, name) = key.split_once('.').ok_or_else(unknown)?;
    match section {
        "instance" => of(&mut config.instance, name, value),
        "storage" => of(&mut config.storage, name, value),
        "limits" => of(&mut config.limits, name, value),
        "privacy" => of(&mut config.privacy, name, value),
        "accounts" => of(&mut config.accounts, name, value),
        "bots" => of(&mut config.bots, name, value),
        "voice" => of(&mut config.voice, name, value),
        "email" => of(&mut config.email, name, value),
        _ => Err(unknown()),
    }
}

/// `config` with `changes`, where null means what `file` says. Refused with the problems, by
/// key, unless the whole still makes sense.
pub fn change(config: &Config, file: &Config, changes: &Values) -> Result<Config, Problems> {
    let mut problems = Problems::new();
    let mut changed = config.clone();
    for (key, value) in changes {
        let value = match value {
            Value::Null => get(file, key).unwrap_or_default(),
            value => value.clone(),
        };
        if let Err(problem) = set(&mut changed, key, value) {
            problems.insert(key.clone(), problem);
        }
    }
    let already = config.check().0;
    for problem in changed.check().0 {
        if !already.contains(&problem) {
            let key = problem.split(' ').next().unwrap_or_default().to_owned();
            problems.entry(key).or_insert(problem);
        }
    }
    if problems.is_empty() {
        Ok(changed)
    } else {
        Err(problems)
    }
}

/// The config at the start: the file's, with what admins changed. If those do not go together
/// (the file changed since), the ones that still fit are kept.
pub fn at_start(file: &Config, stored: Values) -> Config {
    if let Ok(config) = change(file, file, &stored) {
        return config;
    }
    let mut config = file.clone();
    for (key, value) in stored {
        match change(&config, file, &Values::from([(key.clone(), value)])) {
            Ok(next) => config = next,
            Err(_) => tracing::warn!(
                "{key} was changed in the app, but does not fit the config file any more: \
                 using the file's"
            ),
        }
    }
    config
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn one(key: &str, value: Value) -> Values {
        Values::from([(key.to_owned(), value)])
    }

    #[test]
    fn every_setting_exists_and_can_be_set_to_itself() {
        let config = Config::default();
        let all = values(&config);
        assert_eq!(all.len(), SETTINGS.len());
        assert_eq!(change(&config, &config, &all), Ok(config));
    }

    #[test]
    fn changes_follow_the_rules_of_the_config_file() {
        let file = Config::default();
        let changed = change(&file, &file, &one("limits.max_files_per_message", json!(3))).unwrap();
        assert_eq!(changed.limits.max_files_per_message, 3);
        let back = change(
            &changed,
            &file,
            &one("limits.max_files_per_message", json!(null)),
        );
        assert_eq!(back.unwrap(), file);
        for (key, value) in [
            ("limits.max_files_per_message", json!(0)),
            ("limits.max_files_per_message", json!(101)),
            ("limits.max_files_per_message", json!(-1)),
            ("limits.max_files_per_message", json!("many")),
            ("limits.invite_max_days", json!(1)),
            ("instance.name", json!("  ")),
            ("privacy.dm_policy", json!("nobody")),
            ("privacy.require_channel_encryption", json!(false)),
            ("storage.data_dir", json!("/")),
            ("network.port", json!(1)),
        ] {
            assert!(change(&file, &file, &one(key, value)).is_err(), "{key}");
        }
    }

    #[test]
    fn what_no_longer_fits_the_file_is_left_out() {
        let mut file = Config::default();
        file.limits.invite_max_days = 5;
        file.limits.invite_default_days = 5;
        let stored = Values::from([
            ("limits.invite_default_days".to_owned(), json!(20)),
            ("limits.max_pins_per_channel".to_owned(), json!(7)),
        ]);
        let config = at_start(&file, stored);
        assert_eq!(config.limits.invite_default_days, 5);
        assert_eq!(config.limits.max_pins_per_channel, 7);
    }
}
