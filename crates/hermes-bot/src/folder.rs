//! A bot's folder: `bot.json` with what it may reach, its Luau, its key, and what it keeps in
//! `data`. Reading it runs nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hermes_client_core::bot_key::BotKey;
use hermes_client_core::disk::{WriteOptions, write_atomic_with};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SETTINGS: &str = "bot.json";
pub const KEY: &str = "bot.key";
const DATA: &str = "data";
/// All of a bot's Luau.
const MAX_CODE: u64 = 4 * 1024 * 1024;
const MAX_STORAGE: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default = "main_file")]
    pub main: String,
    /// The websites it may use, by name: `"api.example.org"`.
    #[serde(default)]
    pub websites: BTreeSet<String>,
    /// Addresses on this computer or network it may use, each with its port:
    /// `"192.168.1.5:8080"`.
    #[serde(default)]
    pub home_network: BTreeSet<String>,
}

fn main_file() -> String {
    "main.luau".to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            main: main_file(),
            websites: BTreeSet::new(),
            home_network: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Folder {
    pub dir: PathBuf,
    pub settings: Settings,
    /// Its Luau files by their path in the folder, with `/`.
    pub code: BTreeMap<String, String>,
}

fn collect(
    dir: &Path,
    under: &str,
    left: &mut u64,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let list = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in list.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Links are not followed: what is in the folder is what the bot is.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let (path, inside) = (entry.path(), format!("{under}{name}"));
        if kind.is_dir() && !name.starts_with('.') && inside != DATA {
            collect(&path, &format!("{inside}/"), left, out)?;
        } else if kind.is_file()
            && !name.ends_with(".d.luau")
            && (name.ends_with(".luau") || name.ends_with(".lua"))
        {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{inside}: {e}"))?;
            *left = (left.checked_sub(text.len() as u64))
                .ok_or("the bot's Luau files are larger than 4 MB together")?;
            out.insert(inside, text);
        }
    }
    Ok(())
}

impl Folder {
    pub fn read(dir: &Path) -> Result<Folder, String> {
        let path = dir.join(SETTINGS);
        let settings = match std::fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut code = BTreeMap::new();
        let mut left = MAX_CODE;
        collect(dir, "", &mut left, &mut code)?;
        Ok(Folder {
            dir: dir.to_owned(),
            settings,
            code,
        })
    }

    pub fn has_main(&self) -> Result<(), String> {
        if self.code.contains_key(&self.settings.main) {
            return Ok(());
        }
        let missing = self.dir.join(&self.settings.main);
        Err(format!(
            "there is no {}. `hermes-bot new <folder>` makes a bot to start from.",
            missing.display()
        ))
    }

    /// The bot key: from `HERMES_BOT_KEY`, or else `bot.key` in the folder.
    pub fn key(&self) -> Result<BotKey, String> {
        let path = self.dir.join(KEY);
        let (line, from) = match std::env::var("HERMES_BOT_KEY") {
            Ok(line) => (line, "HERMES_BOT_KEY".to_owned()),
            Err(_) => match std::fs::read_to_string(&path) {
                Ok(line) => (line, path.display().to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(format!(
                        "this bot has no key yet. Hermes gives you one in Settings, Bots; put it \
                         in {} or in HERMES_BOT_KEY.",
                        path.display()
                    ));
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            },
        };
        BotKey::parse(&line)
            .ok_or_else(|| format!("what is in {from} is not a whole bot key: copy it again"))
    }

    pub fn write_key(&self, line: &str) -> Result<(), String> {
        if BotKey::parse(line).is_none() {
            return Err("that is not a whole bot key: copy it again".into());
        }
        self.write(&self.dir.join(KEY), format!("{}\n", line.trim()).as_bytes())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let options = WriteOptions {
            durable: true,
            private: true,
        };
        write_atomic_with(path, bytes, options).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Where it keeps the keys it has seen people use.
    pub fn devices(&self) -> PathBuf {
        self.dir.join(DATA).join("devices.json")
    }

    fn storage_path(&self) -> PathBuf {
        self.dir.join(DATA).join("storage.json")
    }

    /// What the script kept. A file that can't be read stops the bot rather than being
    /// overwritten.
    pub fn storage(&self) -> Result<Value, String> {
        let path = self.storage_path();
        match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(Value::Object(serde_json::Map::new()))
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn store(&self, data: &Value) -> Result<(), String> {
        let bytes = serde_json::to_vec(data).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_STORAGE {
            return Err("it keeps at most 1 MB".into());
        }
        self.write(&self.storage_path(), &bytes)
    }

    pub fn make_data(&self) -> Result<(), String> {
        let dir = self.dir.join(DATA);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))
    }
}

/// Makes a folder with a bot that works, to change from there.
pub fn new(dir: &Path) -> Result<Folder, String> {
    if dir.join(main_file()).exists() || dir.join(SETTINGS).exists() {
        return Err(format!("there is a bot in {} already", dir.display()));
    }
    let types = dir.join("types");
    std::fs::create_dir_all(&types).map_err(|e| format!("{}: {e}", types.display()))?;
    let settings = serde_json::to_string_pretty(&Settings::default()).map_err(|e| e.to_string())?;
    for (name, text) in [
        (main_file().as_str(), include_str!("starter.luau")),
        (SETTINGS, format!("{settings}\n").as_str()),
        ("types/bot.d.luau", include_str!("bot.d.luau")),
        // The key and what the bot keeps are nobody else's.
        (".gitignore", "bot.key\ndata/\n"),
    ] {
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Folder::read(dir)
}
