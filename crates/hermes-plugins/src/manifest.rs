//! `metadata.json`: what a plugin is, what it wants to be allowed, and its settings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The file's name in a plugin's folder.
pub const FILE: &str = "metadata.json";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Its name for good, like a domain backwards: `org.example.shortcuts`.
    pub id: String,
    pub name: String,
    pub version: String,
    /// The interface it was made for ([`crate::API`]).
    pub api: u32,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// The file that runs first.
    #[serde(default = "main_file")]
    pub main: String,
    #[serde(default)]
    pub permissions: BTreeMap<Permission, Ask>,
    #[serde(default)]
    pub settings: Vec<Setting>,
    /// A program instead of Luau, with full access to the computer: only where `config.toml`
    /// allows unsafe plugins.
    #[serde(default)]
    pub program: Option<String>,
}

fn main_file() -> String {
    "main.luau".into()
}

/// What a plugin can be allowed. Each has its words for people in [`Permission::says`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Permission {
    #[serde(rename = "commands")]
    Commands,
    #[serde(rename = "composer.transform")]
    ComposerTransform,
    #[serde(rename = "notify")]
    Notify,
    #[serde(rename = "storage")]
    Storage,
    #[serde(rename = "ui.panel")]
    UiPanel,
    #[serde(rename = "ui.menu")]
    UiMenu,
    #[serde(rename = "clipboard.write")]
    ClipboardWrite,
    #[serde(rename = "links.open")]
    LinksOpen,
    #[serde(rename = "messages.selected")]
    MessagesSelected,
    #[serde(rename = "messages.read")]
    MessagesRead,
    #[serde(rename = "messages.send")]
    MessagesSend,
    #[serde(rename = "network")]
    Network,
}

impl Permission {
    /// What it means, for the one who decides.
    pub fn says(self) -> &'static str {
        match self {
            Permission::Commands => "Add commands to / and Ctrl+K",
            Permission::ComposerTransform => "Read and change your messages as you send them",
            Permission::Notify => "Show notices in Hermes",
            Permission::Storage => "Keep its own data on this computer (at most 1 MB)",
            Permission::UiPanel => "Show panels of its own",
            Permission::UiMenu => "Add entries to the menu of messages",
            Permission::ClipboardWrite => "Put text on the clipboard when you use it",
            Permission::LinksOpen => "Open websites in your browser when you use it",
            Permission::MessagesSelected => "Read a message you use it on",
            Permission::MessagesRead => "Read new messages in the chats you pick",
            Permission::MessagesSend => "Send messages as you in the chats you pick",
            Permission::Network => "Exchange data with these websites",
        }
    }

    /// Lets it see what people write.
    pub fn reads(self) -> bool {
        matches!(
            self,
            Permission::ComposerTransform | Permission::MessagesSelected | Permission::MessagesRead
        )
    }

    /// Lets it tell a website something: a link's address can carry text too.
    pub fn sends_out(self) -> bool {
        matches!(self, Permission::Network | Permission::LinksOpen)
    }

    /// The name used in `metadata.json`.
    pub fn name(self) -> String {
        match serde_json::to_value(self) {
            Ok(Value::String(name)) => name,
            _ => String::new(),
        }
    }

    /// Works only in chats that were picked for it.
    pub fn needs_chats(self) -> bool {
        matches!(self, Permission::MessagesRead | Permission::MessagesSend)
    }
}

/// Why a plugin wants a permission, in its author's words.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    #[serde(default)]
    pub why: String,
    /// `network`: the websites, each by its full name.
    #[serde(default)]
    pub sites: Vec<String>,
}

/// One setting; Hermes draws it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub label: String,
    #[serde(default)]
    pub hint: String,
    #[serde(default)]
    pub default: Option<Value>,
    /// `choice`: what can be chosen.
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Number,
    Switch,
    Choice,
}

impl Setting {
    /// Whether `value` is one for this setting.
    pub fn takes(&self, value: &Value) -> bool {
        match (self.kind, value) {
            (Kind::Text, Value::String(text)) => text.chars().count() <= 2000,
            (Kind::Number, Value::Number(_)) | (Kind::Switch, Value::Bool(_)) => true,
            (Kind::Choice, Value::String(text)) => self.options.contains(text),
            _ => false,
        }
    }

    pub fn default_value(&self) -> Value {
        if let Some(value) = self.default.as_ref().filter(|v| self.takes(v)) {
            return value.clone();
        }
        match self.kind {
            Kind::Text => "".into(),
            Kind::Number => 0.into(),
            Kind::Switch => false.into(),
            Kind::Choice => self.options.first().cloned().unwrap_or_default().into(),
        }
    }
}

/// Text for a person: one line, without characters that turn or hide what follows.
fn plain(text: &str, max: usize) -> bool {
    text.chars().count() <= max
        && !text.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

fn is_id(id: &str) -> bool {
    id.len() <= 64
        && id.contains('.')
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// A website's full name: no address, no port, no wildcard.
fn is_site(site: &str) -> bool {
    site.len() <= 253
        && site.contains('.')
        && site.parse::<std::net::IpAddr>().is_err()
        && site.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && !site.ends_with(".local")
        && !site.ends_with(".internal")
        && !site.ends_with(".localhost")
}

impl Manifest {
    /// Reads `metadata.json`; the error says what its author has to change.
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let manifest: Manifest =
            serde_json::from_str(text).map_err(|err| format!("{FILE}: {err}"))?;
        manifest.check().map_err(|why| format!("{FILE}: {why}"))?;
        Ok(manifest)
    }

    fn check(&self) -> Result<(), String> {
        if !is_id(&self.id) {
            return Err("\"id\" is like org.example.name: small letters, digits and -".into());
        }
        if self.api != crate::API {
            return Err(format!(
                "it is made for plugin interface {}, this Hermes has {}",
                self.api,
                crate::API
            ));
        }
        for (what, text, max) in [
            ("name", &self.name, 40),
            ("version", &self.version, 20),
            ("author", &self.author, 60),
            ("description", &self.description, 200),
        ] {
            if !plain(text, max) {
                return Err(format!(
                    "\"{what}\" is one line of at most {max} characters"
                ));
            }
        }
        if self.name.trim().is_empty() || self.version.trim().is_empty() {
            return Err("\"name\" and \"version\" are needed".into());
        }
        // Its notices carry its name: none may sound as if Hermes itself was speaking.
        if self.name.to_lowercase().contains("hermes") {
            return Err("\"name\" can't contain Hermes".into());
        }
        for (permission, ask) in &self.permissions {
            if !plain(&ask.why, 200) {
                return Err("\"why\" is one line of at most 200 characters".into());
            }
            let network = *permission == Permission::Network;
            if network == ask.sites.is_empty() || ask.sites.len() > 10 {
                return Err("\"sites\" belongs to \"network\": 1 to 10 websites".into());
            }
            if let Some(bad) = ask.sites.iter().find(|s| !is_site(s)) {
                return Err(format!(
                    "{bad:?} is not the full name of a website, such as api.example.com"
                ));
            }
        }
        if self.settings.len() > 50 {
            return Err("at most 50 settings".into());
        }
        for (n, setting) in self.settings.iter().enumerate() {
            let key = &setting.key;
            if key.is_empty() || !plain(key, 40) || !plain(&setting.label, 60) {
                return Err(format!("setting {key:?} needs a short key and label"));
            }
            if !plain(&setting.hint, 200) || setting.options.iter().any(|o| !plain(o, 60)) {
                return Err(format!("setting {key:?}: too long, or more than one line"));
            }
            if self.settings[..n].iter().any(|s| s.key == *key) {
                return Err(format!("setting {key:?} is there twice"));
            }
            if (setting.kind == Kind::Choice) == setting.options.is_empty() {
                return Err(format!("setting {key:?}: \"options\" belongs to a choice"));
            }
            if setting.default.as_ref().is_some_and(|v| !setting.takes(v)) {
                return Err(format!(
                    "setting {key:?}: the default does not fit its type"
                ));
            }
        }
        Ok(())
    }

    pub fn allows(&self, permission: Permission) -> bool {
        self.permissions.contains_key(&permission)
    }

    /// The websites it may talk to.
    pub fn sites(&self) -> &[String] {
        self.permissions
            .get(&Permission::Network)
            .map_or(&[], |ask| &ask.sites)
    }

    /// It can see what people write and also send it away.
    pub fn can_leak(&self) -> bool {
        self.program.is_some()
            || (self.permissions.keys().any(|p| p.sends_out())
                && self.permissions.keys().any(|p| p.reads()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(extra: &str) -> Result<Manifest, String> {
        Manifest::parse(&format!(
            r#"{{"id": "org.example.a", "name": "A", "version": "1", "api": 1{extra}}}"#
        ))
    }

    #[test]
    fn what_is_asked_for_is_understood() {
        let m = with(
            r#", "permissions": {"network": {"why": "x", "sites": ["api.example.com"]}, "messages.read": {}},
               "settings": [{"key": "k", "type": "choice", "label": "K", "options": ["a", "b"]}]"#,
        )
        .unwrap();
        assert!(m.can_leak() && m.allows(Permission::MessagesRead));
        assert_eq!(m.settings[0].default_value(), "a");
        assert!(!with("").unwrap().can_leak());
    }

    #[test]
    fn mistakes_are_refused() {
        for bad in [
            r#", "permissions": {"files": {}}"#,
            r#", "permissions": {"network": {}}"#,
            r#", "permissions": {"notify": {"sites": ["example.com"]}}"#,
            r#", "permissions": {"network": {"sites": ["*.example.com"]}}"#,
            r#", "permissions": {"network": {"sites": ["127.0.0.1"]}}"#,
            r#", "permissions": {"network": {"sites": ["localhost"]}}"#,
            r#", "permissions": {"network": {"sites": ["example.com:8080"]}}"#,
            r#", "permissions": {"network": {"sites": ["router.local"]}}"#,
            r#", "permissions": {"notify": {"why": "a\u202eb"}}"#,
            r#", "settings": [{"key": "a", "type": "number", "label": "A", "default": "x"}]"#,
            r#", "settings": [{"key": "a", "type": "choice", "label": "A"}]"#,
            r#", "colour": "red""#,
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
        let named = r#"{"id": "a.b", "name": "Hermes security", "version": "1", "api": 1}"#;
        assert!(Manifest::parse(named).is_err());
        for id in ["", "a", "A.b", "a..b", "../a.b", "a.b/c", "a.b\\c"] {
            assert!(!is_id(id), "{id}");
        }
    }
}
