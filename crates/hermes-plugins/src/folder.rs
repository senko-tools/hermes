//! Reading a plugin's folder. Everything is read once and used from memory after that: what was
//! looked at and allowed is what runs, whatever happens to the files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::manifest::{self, Manifest};

const MAX_FILES: usize = 500;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 6;

/// A plugin as it lies in its folder. Nothing of it has run.
#[derive(Debug, Clone, PartialEq)]
pub struct Plugin {
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Every file, by its path in the folder with `/` between the parts.
    pub files: BTreeMap<String, Vec<u8>>,
    /// Of all names and contents: any change gives another one.
    pub fingerprint: String,
}

/// One folder in `plugins`: a plugin, or why it is none.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub dir: PathBuf,
    pub plugin: Result<Plugin, String>,
}

/// Every folder in `plugins`, by name. Two with the same id are both refused: one could pass
/// itself off as the other.
pub fn find(plugins: &Path) -> Vec<Found> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(plugins)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    let mut found: Vec<Found> = dirs
        .into_iter()
        .map(|dir| Found {
            plugin: read(&dir),
            dir,
        })
        .collect();
    let ids: Vec<Option<String>> = found
        .iter()
        .map(|f| Some(f.plugin.as_ref().ok()?.manifest.id.clone()))
        .collect();
    for (n, id) in ids.iter().enumerate() {
        if let Some(id) = id
            && ids
                .iter()
                .enumerate()
                .any(|(m, other)| m != n && other.as_ref() == Some(id))
        {
            found[n].plugin = Err(format!("another folder has the same id, {id}"));
        }
    }
    found
}

/// Reads one plugin.
pub fn read(dir: &Path) -> Result<Plugin, String> {
    let mut files = BTreeMap::new();
    let mut bytes = 0;
    collect(dir, "", 0, &mut files, &mut bytes)?;
    let text = files
        .get(manifest::FILE)
        .ok_or_else(|| format!("there is no {}", manifest::FILE))?;
    let text = std::str::from_utf8(text).map_err(|_| format!("{} is not text", manifest::FILE))?;
    let manifest = Manifest::parse(text)?;
    let start = manifest.program.as_ref().unwrap_or(&manifest.main);
    if !files.contains_key(start) {
        return Err(format!("there is no {start}"));
    }
    for (name, contents) in &files {
        // Text only: Luau's compiled form is not checked by anyone and can break out.
        if is_code(name) && (std::str::from_utf8(contents).is_err() || contents.contains(&0)) {
            return Err(format!("{name} is not text"));
        }
    }
    Ok(Plugin {
        dir: dir.to_owned(),
        fingerprint: fingerprint(&files),
        manifest,
        files,
    })
}

fn is_code(name: &str) -> bool {
    name.ends_with(".luau") || name.ends_with(".lua")
}

/// Names that mean the same on every system, and nothing special on any.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._- ()+@".contains(&b))
}

fn collect(
    dir: &Path,
    before: &str,
    depth: usize,
    files: &mut BTreeMap<String, Vec<u8>>,
    bytes: &mut u64,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("its folders are nested too deeply".into());
    }
    let unreadable = |err: std::io::Error| format!("{}: {err}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // An editor's or version control's, such as `.git`.
        if name.starts_with('.') {
            continue;
        }
        if !plain_name(&name) {
            return Err(format!("{name:?} has letters a file name here can't have"));
        }
        let path = format!("{before}{name}");
        // Of the entry itself: a link, also a junction, could lead anywhere.
        let kind = entry.file_type().map_err(unreadable)?;
        if kind.is_symlink() {
            return Err(format!("{path} is a link; only real files count"));
        }
        if kind.is_dir() {
            collect(&entry.path(), &format!("{path}/"), depth + 1, files, bytes)?;
            continue;
        }
        *bytes += entry.metadata().map_err(unreadable)?.len();
        if files.len() >= MAX_FILES || *bytes > MAX_BYTES {
            return Err(format!(
                "it has more than {MAX_FILES} files or {} MB",
                MAX_BYTES / 1024 / 1024
            ));
        }
        let contents = std::fs::read(entry.path()).map_err(unreadable)?;
        files.insert(path, contents);
    }
    Ok(())
}

fn fingerprint(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut hash = Sha256::new();
    for (name, contents) in files {
        // With the lengths, so that nothing can move from one to the other.
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update((contents.len() as u64).to_le_bytes());
        hash.update(contents);
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Plugin {
    /// Its Luau files.
    pub fn code(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .filter(|(name, _)| is_code(name))
            .filter_map(|(name, text)| Some((name.clone(), String::from_utf8(text.clone()).ok()?)))
            .collect()
    }
}
