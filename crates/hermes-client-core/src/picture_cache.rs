//! Small pictures (avatars, icons, banners, previews) kept on the disk, so a start does not
//! download them all again. A stored picture never changes: a new one has a new ID.
//!
//! What is written is what the server sent, so the preview of an encrypted picture stays
//! encrypted; its key is only in the message. Each account has a folder of its own, removed when
//! it signs out. Pictures of messages seen deleted go too, and anything not looked at for a month.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use sha2::{Digest as _, Sha256};

use crate::core::{Core, Result};
use crate::proto::id::Id;
use crate::sync::LockAny as _;

/// What all accounts may keep together.
const MAX_BYTES: u64 = 200 * 1024 * 1024;
/// A bigger picture is not kept: it is an animation, and would push out many small ones.
const MAX_ONE: usize = 4 * 1024 * 1024;
/// So much written, and what is too much is looked for again.
const TRIM_EVERY: u64 = 32 * 1024 * 1024;
const UNUSED: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Reading a picture notes that it is in use, but not more often than this.
const TOUCH_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Which of a file's two forms is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// The server's small still.
    Small,
    /// The file itself.
    File,
}

#[derive(Debug, Default)]
pub(crate) struct PictureCache {
    /// Written since the last look at how much there is.
    written: AtomicU64,
    /// The folder was looked through once since the start.
    looked: AtomicBool,
    /// One writer or cleaner at a time, so nothing is written into a folder being removed.
    changing: Mutex<()>,
}

fn file_name(id: Id, form: Form) -> String {
    match form {
        Form::Small => format!("{id}.s"),
        Form::File => format!("{id}.f"),
    }
}

/// An account's folder: its name tells nothing about the server or who it is.
fn account_folder(inst: &str, username: &str) -> String {
    let hash = Sha256::digest(format!("{inst}\0{username}"));
    hash[..12].iter().map(|b| format!("{b:02x}")).collect()
}

fn read(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let old = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > TOUCH_EVERY));
    if old && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
    Some(bytes)
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Renamed into place, so a half-written picture is never read.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Removes the folders of accounts not in `accounts`, what was not used for a month, and the
/// longest unused beyond `max` bytes.
fn trim(root: &Path, accounts: &[String], max: u64) {
    let Ok(folders) = std::fs::read_dir(root) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for folder in folders.flatten() {
        let name = folder.file_name();
        if !accounts.iter().any(|a| name.to_str() == Some(a)) {
            let _ = std::fs::remove_dir_all(folder.path());
            continue;
        }
        let entries = std::fs::read_dir(folder.path());
        files.extend(entries.into_iter().flatten().flatten().filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        }));
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut kept = 0;
    for (used, size, path) in files {
        kept += size;
        let unused = used.elapsed().is_ok_and(|age| age > UNUSED);
        if unused || kept > max || path.extension().is_some_and(|e| e == "tmp") {
            kept -= size;
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Core {
    fn picture_folder(&self, inst: &str) -> Option<PathBuf> {
        let username = self.connected_accounts().remove(inst)?;
        Some((self.paths()?.pictures()).join(account_folder(inst, &username)))
    }

    /// `load`s a file from the server, unless it is on the disk already.
    pub(crate) async fn kept_picture(
        &self,
        inst: &str,
        id: Id,
        form: Form,
        load: impl Future<Output = Result<Vec<u8>>>,
    ) -> Result<Vec<u8>> {
        let Some(path) = (self.picture_folder(inst)).map(|dir| dir.join(file_name(id, form)))
        else {
            return load.await;
        };
        let from = path.clone();
        if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || read(&from)).await {
            return Ok(bytes);
        }
        let bytes = load.await?;
        if bytes.len() <= MAX_ONE {
            let (core, inst, copy) = (self.clone(), inst.to_owned(), bytes.clone());
            tokio::task::spawn_blocking(move || core.keep_picture(&inst, &path, &copy));
        }
        Ok(bytes)
    }

    fn keep_picture(&self, inst: &str, path: &Path, bytes: &[u8]) {
        let cache = &self.inner.pictures;
        let _one = cache.changing.lock_any();
        // Signed out meanwhile: the folder stays gone.
        if (self.picture_folder(inst)).is_none_or(|dir| path.parent() != Some(dir.as_path())) {
            return;
        }
        if let Err(err) = write(path, bytes) {
            tracing::debug!("a picture could not be kept: {err}");
            return;
        }
        let size = bytes.len() as u64;
        let written = cache.written.fetch_add(size, Ordering::Relaxed) + size;
        if written < TRIM_EVERY && cache.looked.swap(true, Ordering::Relaxed) {
            return;
        }
        cache.written.store(0, Ordering::Relaxed);
        let accounts: Vec<String> = self.with_config(|c| {
            (c.instances.iter())
                .map(|i| account_folder(&i.id, &i.username))
                .collect()
        });
        if let Some(paths) = self.paths() {
            trim(&paths.pictures(), &accounts, MAX_BYTES);
        }
    }

    /// Forgets a picture: it could not be read, or its message is gone.
    pub fn forget_picture(&self, inst: &str, id: Id) {
        if let Some(dir) = self.picture_folder(inst) {
            for form in [Form::Small, Form::File] {
                let _ = std::fs::remove_file(dir.join(file_name(id, form)));
            }
        }
    }

    /// Forgets the previews of a message that is being deleted.
    pub(crate) fn forget_message_pictures(&self, inst: &str, channel: Id, message: Id) {
        let ids: Vec<Id> = {
            let store = self.store();
            let window = store.instance(inst).and_then(|s| s.window(channel));
            let message = window.and_then(|w| w.messages.iter().find(|m| m.id == message));
            let files = message.into_iter().flat_map(|m| &m.attachments);
            files.flat_map(preview_ids).collect()
        };
        for id in ids {
            self.forget_picture(inst, id);
        }
    }

    /// Removes everything kept for an account that signs out.
    pub(crate) fn wipe_pictures(&self, inst: &str, username: &str) {
        if let Some(paths) = self.paths() {
            let _one = self.inner.pictures.changing.lock_any();
            let dir = paths.pictures().join(account_folder(inst, username));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Someone's avatar or banner, or a server's icon: the file itself if it `moves`.
    pub async fn profile_picture(
        &self,
        inst: &str,
        id: Id,
        filename: &str,
        moves: bool,
    ) -> Result<Vec<u8>> {
        let rest = self.rest(inst)?;
        if moves {
            let load = async { Ok(rest.download(id, filename).await?) };
            self.kept_picture(inst, id, Form::File, load).await
        } else {
            let load = async { Ok(rest.thumbnail(id).await?) };
            self.kept_picture(inst, id, Form::Small, load).await
        }
    }
}

/// The files an attachment's preview is kept under.
fn preview_ids(a: &crate::proto::models::Attachment) -> impl Iterator<Item = Id> {
    let sealed = a.sealed.as_ref().and_then(|s| s.thumb.as_ref());
    [Some(a.id), sealed.map(|t| t.id)].into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_other_accounts_old_files_and_what_is_too_much() {
        let root = std::env::temp_dir().join(format!("hermes-pictures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mine = account_folder("home", "ann");
        assert_ne!(mine, account_folder("home", "bob"));
        let at = |name: &str| root.join(&mine).join(name);
        let gone = root.join(account_folder("home", "bob")).join("1.s");
        write(&gone, b"x").unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        for (name, days) in [("1.s", 0), ("2.s", 1), ("3.s", 2), ("4.s", 40)] {
            write(&at(name), &[0; 10]).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(at(name));
            file.unwrap()
                .set_modified(SystemTime::now() - day * days)
                .unwrap();
        }
        trim(&root, std::slice::from_ref(&mine), 1000);
        assert!(!gone.exists(), "an account that is not here any more");
        assert!(!at("4.s").exists(), "not used for a month");
        assert!(at("3.s").exists());

        // Looking at one keeps it: it is now the newest.
        assert_eq!(read(&at("3.s")).unwrap().len(), 10);
        trim(&root, std::slice::from_ref(&mine), 20);
        assert!(at("3.s").exists() && at("1.s").exists());
        assert!(!at("2.s").exists(), "the longest unused goes first");
        let _ = std::fs::remove_dir_all(&root);
    }
}
