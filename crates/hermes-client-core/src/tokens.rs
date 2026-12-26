//! Session token storage (PLAN.md section 13): the OS credential store through `keyring`, with a
//! user-only file as the fallback when no credential store is available.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::disk::{WriteOptions, read_kept, set_aside, write_atomic_with};
use crate::sync::LockAny;

/// Keyring service name, one per build profile (`hermes` for the official build); the account
/// is `<username>@<instance id>`.
const SERVICE: &str = crate::profile::PROFILE.service;

#[derive(Debug)]
pub enum TokenStore {
    /// OS credential store, falling back to the file when it fails.
    Keyring { fallback: PathBuf },
    /// Only the file (`tokens.toml`, user-only permissions).
    File(PathBuf),
    /// A portable folder that keeps its own sign-ins (`sign_ins_in_folder`): the file, which
    /// takes over what the credential store still has (kept there before the setting was on).
    Folder(PathBuf),
    /// In memory, for tests.
    Memory(Mutex<BTreeMap<String, String>>),
    /// A credential store that cannot be read, for tests.
    #[cfg(test)]
    Failing,
}

/// Secrets went to the file because there is no credential store.
static FALLBACK_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the user still has to be told that secrets are in a file.
pub(crate) fn take_fallback_warning() -> bool {
    FALLBACK_USED.swap(false, std::sync::atomic::Ordering::Relaxed)
}

/// The file with secrets made no sense and was set aside.
static DAMAGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the user still has to be told that the file was damaged.
pub(crate) fn take_damaged_warning() -> bool {
    DAMAGED.swap(false, std::sync::atomic::Ordering::Relaxed)
}

fn account(instance: &str, username: &str) -> String {
    format!("{username}@{instance}")
}

impl TokenStore {
    pub fn memory() -> Self {
        TokenStore::Memory(Mutex::new(BTreeMap::new()))
    }

    pub fn get(&self, instance: &str, username: &str) -> Option<String> {
        self.read(instance, username).ok().flatten()
    }

    /// What is kept under this name. `Ok(None)` means nothing is; an error means the credential
    /// store could not say, so something may well be there. What cannot be replaced must not be
    /// made anew on an error.
    pub fn read(&self, instance: &str, username: &str) -> Result<Option<String>, String> {
        let account = account(instance, username);
        match self {
            TokenStore::Keyring { fallback } => {
                match keyring::Entry::new(SERVICE, &account).and_then(|e| e.get_password()) {
                    Ok(secret) => Ok(Some(secret)),
                    Err(err) => match (from_file(fallback, &account)?, err) {
                        (Some(secret), _) => Ok(Some(secret)),
                        (None, keyring::Error::NoEntry) => Ok(None),
                        (None, err) => Err(err.to_string()),
                    },
                }
            }
            TokenStore::File(path) => from_file(path, &account),
            TokenStore::Folder(path) => {
                if let Some(secret) = from_file(path, &account)? {
                    return Ok(Some(secret));
                }
                // Copied, not moved: another Hermes on this computer may use it too.
                match keyring::Entry::new(SERVICE, &account).and_then(|e| e.get_password()) {
                    Ok(secret) => {
                        write_to_file(path, &account, &secret).map_err(|e| e.to_string())?;
                        Ok(Some(secret))
                    }
                    Err(_) => Ok(None),
                }
            }
            TokenStore::Memory(map) => Ok(map.lock_any().get(&account).cloned()),
            #[cfg(test)]
            TokenStore::Failing => Err("the credential store is locked".to_owned()),
        }
    }

    pub fn set(&self, instance: &str, username: &str, token: &str) -> std::io::Result<()> {
        let account = account(instance, username);
        match self {
            TokenStore::Keyring { fallback } => {
                match keyring::Entry::new(SERVICE, &account).and_then(|e| e.set_password(token)) {
                    Ok(()) => {
                        // Never leave an older copy in the file.
                        remove_from_file(fallback, &account)
                    }
                    Err(err) => {
                        tracing::warn!(
                            "credential store unavailable ({err}); using the token file"
                        );
                        FALLBACK_USED.store(true, std::sync::atomic::Ordering::Relaxed);
                        write_to_file(fallback, &account, token)
                    }
                }
            }
            TokenStore::File(path) | TokenStore::Folder(path) => {
                write_to_file(path, &account, token)
            }
            TokenStore::Memory(map) => {
                map.lock()
                    .expect("token lock")
                    .insert(account, token.to_owned());
                Ok(())
            }
            #[cfg(test)]
            TokenStore::Failing => Err(std::io::Error::other("locked")),
        }
    }

    pub fn delete(&self, instance: &str, username: &str) -> std::io::Result<()> {
        let account = account(instance, username);
        match self {
            TokenStore::Keyring { fallback } => {
                if let Ok(entry) = keyring::Entry::new(SERVICE, &account) {
                    let _ = entry.delete_credential();
                }
                remove_from_file(fallback, &account)
            }
            TokenStore::File(path) => remove_from_file(path, &account),
            TokenStore::Folder(path) => {
                // A copy left in the credential store would be taken over again on the next read.
                if let Ok(entry) = keyring::Entry::new(SERVICE, &account) {
                    let _ = entry.delete_credential();
                }
                remove_from_file(path, &account)
            }
            TokenStore::Memory(map) => {
                map.lock_any().remove(&account);
                Ok(())
            }
            #[cfg(test)]
            TokenStore::Failing => Err(std::io::Error::other("locked")),
        }
    }
}

/// Deletes every secret Hermes keeps in the system's credential store, of every account and of
/// every copy of Hermes on this computer: sign-ins and encryption keys. The uninstaller runs this
/// (`hermes --forget-secrets`) when the user deletes their data. Returns how many were deleted.
#[cfg(windows)]
pub fn forget_all() -> std::io::Result<usize> {
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredEnumerateW, CredFree,
    };
    use windows::core::HSTRING;

    // keyring names its credentials `<account>.<service>`, with the account as the user name.
    let filter = HSTRING::from(format!("*.{SERVICE}"));
    let mut count = 0u32;
    let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: valid out pointers; the list is freed with CredFree below.
    #[allow(unsafe_code)]
    let found = unsafe { CredEnumerateW(&filter, None, &mut count, &mut list) };
    if let Err(err) = found {
        return if err.code() == ERROR_NOT_FOUND.to_hresult() {
            Ok(0)
        } else {
            Err(std::io::Error::other(err))
        };
    }
    let mut accounts = Vec::new();
    // SAFETY: CredEnumerateW returned `count` valid credentials in `list`; their strings are
    // copied out before the list is freed.
    #[allow(unsafe_code)]
    unsafe {
        for &cred in std::slice::from_raw_parts(list, count as usize) {
            let cred = &*cred;
            if cred.Type != CRED_TYPE_GENERIC {
                continue;
            }
            let (Ok(target), Ok(user)) = (cred.TargetName.to_string(), cred.UserName.to_string())
            else {
                continue;
            };
            if target == format!("{user}.{SERVICE}") {
                accounts.push(user);
            }
        }
        CredFree(list as *const std::ffi::c_void);
    }
    let mut deleted = 0;
    for account in accounts {
        if keyring::Entry::new(SERVICE, &account)
            .and_then(|e| e.delete_credential())
            .is_ok()
        {
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Elsewhere the store cannot be listed; nothing is deleted.
#[cfg(not(windows))]
pub fn forget_all() -> std::io::Result<usize> {
    Ok(0)
}

/// The secrets in the file. One that makes no sense is set aside, and there are none; one that
/// can't be read is an error, as it may well hold some.
fn read_file(path: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let Some(bytes) = read_kept(path)? else {
        return Ok(BTreeMap::new());
    };
    let secrets = (std::str::from_utf8(&bytes).ok()).and_then(|text| toml::from_str(text).ok());
    if let Some(secrets) = secrets {
        return Ok(secrets);
    }
    tracing::error!("{} is damaged and is set aside", path.display());
    set_aside(path)?;
    DAMAGED.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(BTreeMap::new())
}

fn from_file(path: &Path, account: &str) -> Result<Option<String>, String> {
    let _lock = FILE_LOCK.lock_any();
    let mut secrets = read_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(secrets.remove(account))
}

/// Every change of the file reads, changes and writes it whole: two at once (signing in to two
/// instances, a device key made meanwhile) would lose one of them.
static FILE_LOCK: Mutex<()> = Mutex::new(());

fn write_file(path: &Path, tokens: &BTreeMap<String, String>) -> std::io::Result<()> {
    if tokens.is_empty() {
        return match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string(tokens).map_err(std::io::Error::other)?;
    // Private from its first byte: a file restricted only after its rename could be read by others
    // in between.
    write_atomic_with(
        path,
        text.as_bytes(),
        WriteOptions {
            durable: true,
            private: true,
        },
    )?;
    #[cfg(windows)]
    restrict(path)?;
    Ok(())
}

fn write_to_file(path: &Path, account: &str, token: &str) -> std::io::Result<()> {
    let _lock = FILE_LOCK.lock_any();
    let mut tokens = read_file(path)?;
    tokens.insert(account.to_owned(), token.to_owned());
    write_file(path, &tokens)
}

fn remove_from_file(path: &Path, account: &str) -> std::io::Result<()> {
    let _lock = FILE_LOCK.lock_any();
    let mut tokens = read_file(path)?;
    if tokens.remove(account).is_some() {
        write_file(path, &tokens)?;
    }
    Ok(())
}

/// Only the current user, also where the folder is not private (portable mode). On Unix the
/// file is written owner-only from its first byte.
#[cfg(windows)]
fn restrict(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(user) = std::env::var("USERNAME") else {
        return Ok(());
    };
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("{user}:F"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    if !status.is_ok_and(|s| s.success()) {
        tracing::warn!("could not restrict {} to this user", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_that_cannot_be_read_is_not_an_empty_one() {
        let store = TokenStore::Failing;
        assert!(store.read("example.com", "alice").is_err());
        let store = TokenStore::memory();
        assert_eq!(store.read("example.com", "alice"), Ok(None));
    }

    #[test]
    fn file_store() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = TokenStore::File(dir.join("tokens.toml"));
        assert_eq!(store.get("example.com", "alice"), None);
        store.set("example.com", "alice", "hms_a").unwrap();
        store.set("example.com:9000", "alice", "hms_b").unwrap();
        assert_eq!(store.get("example.com", "alice").as_deref(), Some("hms_a"));
        assert_eq!(
            store.get("example.com:9000", "alice").as_deref(),
            Some("hms_b")
        );
        store.delete("example.com", "alice").unwrap();
        assert_eq!(store.get("example.com", "alice"), None);
        store.delete("example.com:9000", "alice").unwrap();
        assert!(!dir.join("tokens.toml").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_is_private_and_takes_writers_at_once() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-tokens2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("tokens.toml");
        let store = std::sync::Arc::new(TokenStore::File(path.clone()));
        let writers: Vec<_> = (0..8)
            .map(|i| {
                let store = store.clone();
                std::thread::spawn(move || {
                    store
                        .set(&format!("host{i}"), "alice", &format!("hms_{i}"))
                        .unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        for i in 0..8 {
            let expected = format!("hms_{i}");
            assert_eq!(
                store.read(&format!("host{i}"), "alice"),
                Ok(Some(expected)),
                "no write is lost"
            );
        }
        assert_eq!(store.read("nowhere", "alice"), Ok(None));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Nothing half-written is left next to it.
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["tokens.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_store_keeps_its_secrets_in_the_file() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("tokens.toml");
        let store = TokenStore::Folder(path.clone());
        // No such credential anywhere: the store says so instead of failing.
        let host = format!("no-such-host-{}.invalid", std::process::id());
        assert_eq!(store.read(&host, "nobody"), Ok(None));
        store.set(&host, "alice", "hms_folder").unwrap();
        assert!(
            read_file(&path)
                .unwrap()
                .contains_key(&account(&host, "alice"))
        );
        assert_eq!(store.get(&host, "alice").as_deref(), Some("hms_folder"));
        store.delete(&host, "alice").unwrap();
        assert_eq!(store.get(&host, "alice"), None);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What can't be read is not empty, and nothing is written over it.
    #[test]
    fn an_unreadable_or_damaged_file_is_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // A folder in its place: there, and not readable as a file.
        let path = dir.join("tokens.toml");
        std::fs::create_dir_all(&path).unwrap();
        let store = TokenStore::File(path.clone());
        assert!(store.read("a", "b").is_err());
        assert!(store.set("a", "b", "t").is_err());
        std::fs::remove_dir(&path).unwrap();
        for n in ["damaged", "damaged2"] {
            std::fs::write(&path, n).unwrap();
            assert_eq!(store.read("a", "b"), Ok(None));
            let kept = std::fs::read(path.with_extension(n)).unwrap();
            assert_eq!(kept, n.as_bytes());
        }
        assert!(take_damaged_warning());
        store.set("a", "b", "t").unwrap();
        assert_eq!(store.get("a", "b").as_deref(), Some("t"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_store() {
        let store = TokenStore::memory();
        store.set("a", "b", "t").unwrap();
        assert_eq!(store.get("a", "b").as_deref(), Some("t"));
        store.delete("a", "b").unwrap();
        assert_eq!(store.get("a", "b"), None);
    }
}
