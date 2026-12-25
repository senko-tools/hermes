//! Changing `hermes.toml` while its comments and layout stay: settings a newer version brought
//! (`hermes-server config update`) and the answers of `hermes-server setup`.

use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Table, Value};

use crate::config::DEFAULT_TEMPLATE;

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse()
        .map_err(|err: toml_edit::TomlError| err.to_string())
}

fn template() -> DocumentMut {
    parse(DEFAULT_TEMPLATE).expect("the template is TOML")
}

/// The settings of the template that `text` does not have, as `section.key`.
pub fn missing(text: &str) -> Result<Vec<String>, String> {
    let doc = parse(text)?;
    let mut out = Vec::new();
    for (section, items) in template().iter() {
        let there = doc.get(section).and_then(Item::as_table_like);
        for (key, _) in items.as_table_like().into_iter().flat_map(|t| t.iter()) {
            if there.is_none_or(|t| !t.contains_key(key)) {
                out.push(format!("{section}.{key}"));
            }
        }
    }
    Ok(out)
}

/// `text` with the settings it does not have, at their defaults and with their comments. What is
/// there stays as it is.
pub fn completed(text: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        return Ok(DEFAULT_TEMPLATE.to_owned());
    }
    let mut doc = parse(text)?;
    for (section, items) in template().iter() {
        let Some(items) = items.as_table() else {
            continue;
        };
        let table = section_of(&mut doc, section)?;
        for (key, item) in items.iter() {
            if !table.contains_key(key)
                && let Some((model, _)) = items.get_key_value(key)
            {
                table.insert_formatted(model, item.clone());
            }
        }
    }
    Ok(doc.to_string())
}

fn section_of<'a>(doc: &'a mut DocumentMut, section: &str) -> Result<&'a mut Table, String> {
    if !doc.contains_key(section) {
        let mut table = Table::new();
        table.decor_mut().set_prefix("\n");
        doc.insert(section, Item::Table(table));
    }
    doc[section]
        .as_table_mut()
        .ok_or_else(|| format!("write `{section}` as a [{section}] section"))
}

/// `text` with these settings (`section.key`) changed; the comments beside them stay.
pub fn with(text: &str, changes: &[(&str, Value)]) -> Result<String, String> {
    let mut doc = parse(text)?;
    for (path, value) in changes {
        let (section, key) = path.split_once('.').expect("section.key");
        let table = section_of(&mut doc, section)?;
        match table.get_mut(key).and_then(Item::as_value_mut) {
            Some(old) => {
                let decor = old.decor().clone();
                *old = value.clone();
                *old.decor_mut() = decor;
            }
            None => {
                table.insert(key, Item::Value(value.clone()));
            }
        }
    }
    Ok(doc.to_string())
}

/// Writes `text` to `path` in place, so who may read it stays. What was there is kept beside it;
/// returns where.
pub fn replace(path: &Path, text: &str) -> std::io::Result<Option<PathBuf>> {
    let kept = if path.exists() {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".before-{}", crate::time::now_ms()));
        let kept = path.with_file_name(name);
        std::fs::copy(path, &kept)?;
        Some(kept)
    } else {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        None
    };
    std::fs::write(path, text)?;
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn the_template_has_every_setting() {
        let all = toml::Table::try_from(Config::default()).unwrap();
        let there: toml::Table = toml::from_str(DEFAULT_TEMPLATE).unwrap();
        for (section, keys) in &all {
            for key in keys.as_table().unwrap().keys() {
                assert!(there[section].get(key).is_some(), "{section}.{key}");
            }
        }
    }

    /// `docs/settings-server.md` is made from the template: `UPDATE_DOCS=1 cargo test` writes it.
    #[test]
    fn the_documentation_lists_these_settings() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/settings-server.md");
        let page = format!(
            "# Settings of the server\n\n\
             <!-- Made from crates/hermes-server/src/default-config.toml by \
             `UPDATE_DOCS=1 cargo test -p hermes-server`; don't edit it here. -->\n\n\
             `hermes.toml` with every setting, its default and what it is for. `hermes-server setup` \
             or `run` writes it, and `hermes-server config update` adds what a newer version brings.\n\n\
             ```toml\n{DEFAULT_TEMPLATE}```\n"
        );
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(path, &page).unwrap();
        }
        let there = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        assert_eq!(there, page, "run it once with UPDATE_DOCS=1");
    }

    #[test]
    fn new_settings_are_added_and_the_rest_stays() {
        assert_eq!(missing(DEFAULT_TEMPLATE).unwrap(), [""; 0]);
        assert_eq!(completed(DEFAULT_TEMPLATE).unwrap(), DEFAULT_TEMPLATE);
        assert_eq!(completed("\n").unwrap(), DEFAULT_TEMPLATE);

        let old = "# ours\n[network]\nport = 7800   # the router maps this\n\n\
                   [instance]\nname = \"Den\"\n";
        let new = missing(old).unwrap();
        assert!(new.contains(&"network.bind".into()) && new.contains(&"voice.public_port".into()));
        assert!(!new.contains(&"network.port".into()));
        let text = completed(old).unwrap();
        assert!(
            text.starts_with("# ours\n[network]\nport = 7800   # the router maps this\n"),
            "{text}"
        );
        assert!(text.contains("# all addresses, IPv4 and IPv6"), "{text}");
        assert_eq!(missing(&text).unwrap(), [""; 0]);
        assert_eq!(completed(&text).unwrap(), text, "nothing to add twice");
        let config: Config = toml::from_str(&text).unwrap();
        let mut expected = Config::default();
        expected.network.port = 7800;
        expected.instance.name = "Den".into();
        assert_eq!(config, expected);
    }

    #[test]
    fn answers_keep_the_comments() {
        let text = with(
            DEFAULT_TEMPLATE,
            &[
                ("instance.name", "Den".into()),
                ("network.port", 7800.into()),
            ],
        )
        .unwrap();
        assert!(text.contains("# shown in clients"), "{text}");
        let config: Config = toml::from_str(&text).unwrap();
        assert_eq!(
            (config.instance.name.as_str(), config.network.port),
            ("Den", 7800)
        );
        assert!(with("instance = 1", &[("instance.name", "x".into())]).is_err());
    }
}
