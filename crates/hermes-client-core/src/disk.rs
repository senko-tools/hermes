//! Writing files so that a crash never leaves half of one.

use std::path::Path;
use std::time::Duration;

/// The bytes of a file this app keeps; `None` when there is none. An error means there is one that
/// can't be read (another program holds it for a moment), which must not be taken for an empty one:
/// saving would lose what it holds.
pub(crate) fn read_kept(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut tries = 0;
    loop {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) if tries == 5 => return Err(err),
            Err(_) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
        }
    }
}

/// Moves a file whose content makes no sense out of the way, beside the ones set aside before, so
/// that nothing is written over it.
pub(crate) fn set_aside(path: &Path) -> std::io::Result<()> {
    let to = (1..)
        .map(|n| match n {
            1 => path.with_extension("damaged"),
            n => path.with_extension(format!("damaged{n}")),
        })
        .find(|to| !to.exists())
        .expect("some name is free");
    std::fs::rename(path, to)
}

/// How [`write_atomic_with`] writes a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteOptions {
    /// Flushed to the disk before it replaces the old file, so even a power cut leaves the old
    /// or the new contents. Costs a disk flush; [`write_atomic`] always pays it.
    pub durable: bool,
    /// Readable by this user only (Unix; on Windows the per-user config directory is private).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub private: bool,
}

/// Writes through a temporary file and a rename, so a crash never leaves half a file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // What is renamed has reached the disk.
    write_atomic_with(
        path,
        bytes,
        WriteOptions {
            durable: true,
            private: false,
        },
    )
}

/// [`write_atomic`] with options. The temporary file has a name of its own (process and
/// counter), so two writers of the same file, here or in the other client, never write into
/// each other's half-written copy, and one left over by a crash is never read.
pub fn write_atomic_with(path: &Path, bytes: &[u8], options: WriteOptions) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file path"))?;
    let mut tmp_name = name.to_owned();
    tmp_name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(tmp_name);
    let result = write_new(&tmp, bytes, options).and_then(|()| replace(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return result;
    }
    if options.durable {
        sync_dir(path);
    }
    remove_stale(path, name);
    result
}

/// Makes the rename itself survive a power cut (Unix; NTFS journals it).
fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent()
        && let Ok(dir) = std::fs::File::open(if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        })
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Temporary files of `path` left by a crash in the middle of a write (they may hold tokens), and
/// the ones older versions used (`<stem>.tmp` and `<stem>.<pid>.<n>.tmp`). Only old ones: a fresh
/// one may be another process's write in progress.
fn remove_stale(path: &Path, name: &std::ffi::OsStr) {
    const STALE: Duration = Duration::from_secs(60);
    let Some(dir) = path.parent() else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let (prefix, legacy) = (
        format!("{}.", name.to_string_lossy()),
        path.with_extension("tmp"),
    );
    let stem_prefix = path
        .file_stem()
        .map(|stem| format!("{}.", stem.to_string_lossy()));
    // `<stem>.<pid>.<n>.tmp`
    let numbered = |entry_name: &str| {
        stem_prefix
            .as_deref()
            .and_then(|p| entry_name.strip_prefix(p))
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .and_then(|rest| rest.split_once('.'))
            .is_some_and(|(pid, n)| {
                [pid, n]
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
    };
    for entry in entries.flatten() {
        let entry_name = entry.file_name();
        let entry_name = entry_name.to_string_lossy();
        let ours = (entry_name.starts_with(&prefix) && entry_name.ends_with(".tmp"))
            || numbered(&entry_name);
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STALE);
        if (ours || entry.path() == legacy) && old && entry.path() != path {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn write_new(tmp: &Path, bytes: &[u8], options: WriteOptions) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if options.private {
        use std::os::unix::fs::OpenOptionsExt as _;
        open.mode(0o600);
    }
    let mut file = open.open(tmp)?;
    // `mode` only applies to a new file; a stale one of the same name keeps its own.
    #[cfg(unix)]
    if options.private {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    if options.durable {
        file.sync_all()?;
    }
    Ok(())
}

/// Renames `from` over `to`. On Windows a virus scanner or indexer that has `to` open for a moment
/// makes the rename fail, so it is tried again a few times.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::io::ErrorKind;
        let mut tries: u64 = 0;
        loop {
            match std::fs::rename(from, to) {
                // Errors that waiting does not mend are returned at once.
                Err(err)
                    if tries < 5
                        && !matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) =>
                {
                    tracing::debug!("{} not replaced yet ({err}), trying again", to.display());
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(25 * tries));
                }
                result => return result,
            }
        }
    }
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}
