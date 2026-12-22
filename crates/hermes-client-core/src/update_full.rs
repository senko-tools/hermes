//! An update without an update store: the whole app, as the release page has it for everyone.
//!
//! The release's `SHA256SUMS` is signed like updates in a store are (`SHA256SUMS.sig`), and the
//! archive has to be the one it names. The archive's own name holds the version, so an old release
//! can't pass for a new one. Only files that differ from the installed ones are taken.

use std::path::{Path, PathBuf};

use ed25519_dalek::VerifyingKey;
use hermes_proto::updates::FileEntry;

use crate::updater::{
    Fault, How, Plan, Stage, fetch_from, file_sha256, get_all, keep_permissions, sha256_hex, signed,
};

/// The release's list of its files' hashes, as `sha256sum` writes it, and the signature.
pub const SUMS: &str = "SHA256SUMS";
pub const SUMS_SIGNATURE: &str = "SHA256SUMS.sig";

/// The app's folder for this system in one file. Windows' is the portable one: it has the same
/// files as an install, and needs no installer to run.
fn archive_name(version: &str) -> String {
    if cfg!(target_os = "linux") {
        format!("Hermes-{version}-x86_64-linux.tar.gz")
    } else {
        format!("Hermes-{version}-portable.zip")
    }
}

/// Where a file of the archive goes in the app's folder; `None` for what an update leaves alone.
fn place(path: &str) -> Option<&str> {
    if cfg!(target_os = "linux") {
        // Beside install.sh and the icons, in a folder named after the version.
        return path
            .split_once('/')
            .map(|(_, f)| f)
            .filter(|f| *f == "hermes");
    }
    // It makes the zip portable. In an update it would make an install portable, or replace the
    // settings of a portable one.
    (path != crate::config::CONFIG_FILE).then_some(path)
}

/// Fetches and checks the archive of the release at `release`, and puts what is new in it into
/// `staging`.
pub(crate) async fn get(
    http: &reqwest::Client,
    release: &str,
    version: &str,
    keys: &[VerifyingKey],
    install: &Path,
    staging: &Path,
    progress: &(impl Fn(Stage) + Send + Sync),
) -> Result<Plan, Fault> {
    let sums = get_all(http, &format!("{release}/{SUMS}")).await;
    let sums = sums.map_err(Fault::Source)?;
    let signature = get_all(http, &format!("{release}/{SUMS_SIGNATURE}")).await;
    let signature = signature.map_err(Fault::Source)?;
    if !signed(&sums, &String::from_utf8_lossy(&signature), keys) {
        return Err(Fault::Source(
            "the update is not signed by Hermes' release key".into(),
        ));
    }
    let name = archive_name(version);
    let hash = hash_of(&String::from_utf8_lossy(&sums), &name)
        .ok_or_else(|| Fault::Source(format!("the release has no {name}")))?;

    let work = staging.join("full");
    std::fs::create_dir_all(&work).map_err(|e| Fault::Here(format!("{}: {e}", work.display())))?;
    let url = format!("{release}/{name}");
    let total = size_of(http, &url).await?;
    let archive = work.join(&name);
    fetch_from(http, &url, total, &archive, &|done| {
        progress(Stage::Downloading {
            done,
            total,
            full: true,
        });
    })
    .await?;

    progress(Stage::Unpacking { done: 0, total: 0 });
    let (install, staging) = (install.to_owned(), staging.to_owned());
    let steps = tokio::task::spawn_blocking(move || {
        if file_sha256(&archive).as_deref() != Some(hash.as_str()) {
            let _ = std::fs::remove_file(&archive);
            return Err(Fault::Source(format!("{name} is not the one signed")));
        }
        take(&work, &name, &install, &staging).map_err(Fault::Here)
    })
    .await
    .map_err(|e| Fault::Here(e.to_string()))??;
    Ok(Plan {
        version: version.to_owned(),
        sources: vec![release.to_owned()],
        steps,
    })
}

/// The hash `sums` has for `name`.
fn hash_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(' ')?;
        // `*` marks a file that was read as binary.
        let file = file.trim_start().trim_start_matches('*').trim_end();
        (file == name && hermes_proto::updates::is_hash(hash)).then(|| hash.to_owned())
    })
}

/// How large the file at `url` is, from asking for its first byte.
async fn size_of(http: &reqwest::Client, url: &str) -> Result<u64, Fault> {
    let res = (http.get(url).header("Range", "bytes=0-0").send().await)
        .map_err(|e| Fault::Source(e.to_string()))?;
    if !res.status().is_success() {
        return Err(Fault::Source(format!("{url} answered {}", res.status())));
    }
    let range = res.headers().get("content-range");
    let size = match range.and_then(|range| range.to_str().ok()) {
        Some(range) => range.rsplit('/').next().and_then(|size| size.parse().ok()),
        // The server gives whole files only.
        None => res.content_length(),
    };
    size.filter(|size| (1..=MAX_SIZE).contains(size))
        .ok_or_else(|| Fault::Source(format!("{url} does not say how large it is")))
}

/// Larger than any release: a wrong answer must not fill the disk.
const MAX_SIZE: u64 = 2 << 30;

/// Unpacks the archive `name` in `work`, and moves what is new in it to `staging`.
fn take(
    work: &Path,
    name: &str,
    install: &Path,
    staging: &Path,
) -> Result<Vec<(FileEntry, How)>, String> {
    let unpacked = work.join("unpacked");
    let _ = std::fs::remove_dir_all(&unpacked);
    std::fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
    unpack(work, name, "unpacked")?;
    let mut steps = Vec::new();
    for path in files(&unpacked).map_err(|e| e.to_string())? {
        let Some(place) = place(&path) else { continue };
        let source = unpacked.join(&path);
        let bytes = std::fs::read(&source).map_err(|e| format!("{path}: {e}"))?;
        let sha256 = sha256_hex(&bytes);
        let old = install.join(place);
        if file_sha256(&old).as_deref() == Some(sha256.as_str()) {
            continue;
        }
        let target = staging.join(place);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&source, &target).map_err(|e| format!("{path}: {e}"))?;
        keep_permissions(&old, &target);
        let file = FileEntry {
            path: place.to_owned(),
            size: bytes.len() as u64,
            sha256,
            full: name.to_owned(),
            full_size: 0,
        };
        let asset = name.to_owned();
        steps.push((file, How::Full { asset, size: 0 }));
    }
    let _ = std::fs::remove_dir_all(work);
    Ok(steps)
}

/// The system's own `tar`, by its full path: Windows has one since 2018, which opens zips too.
fn tar() -> Option<PathBuf> {
    if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let tar = Path::new(&windows).join("System32").join("tar.exe");
        return tar.is_file().then_some(tar);
    }
    ["/usr/bin/tar", "/bin/tar", "/run/current-system/sw/bin/tar"]
        .iter()
        .map(PathBuf::from)
        .find(|tar| tar.is_file())
}

/// Unpacks `archive` into `into`, both in `work`: with short names, whatever the folder's path has
/// in it.
fn unpack(work: &Path, archive: &str, into: &str) -> Result<(), String> {
    let tar =
        tar().ok_or("this system has no tar to unpack it with; get it from the release page")?;
    let mut command = std::process::Command::new(tar);
    command
        .args(["-xf", archive, "-C", into])
        .current_dir(work)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{archive} could not be unpacked: {}", why.trim()));
    }
    Ok(())
}

/// Every file under `dir`, as `/`-separated relative paths.
fn files(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut open = vec![(dir.to_owned(), String::new())];
    while let Some((dir, before)) = open.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = format!("{before}{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                open.push((entry.path(), format!("{path}/")));
            } else if kind.is_file() {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use base64::Engine as _;
    use ed25519_dalek::{Signer as _, SigningKey};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    const PROGRAM: &str = if cfg!(target_os = "linux") {
        "hermes"
    } else {
        "hermes.exe"
    };

    type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    /// A release page: these files, and parts of them, over HTTP.
    async fn serve(files: Files) -> String {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", tcp.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = tcp.accept().await {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    if stream.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    request.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&request).to_lowercase();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let file = (files.lock().unwrap().iter())
                    .find(|(name, _)| path == format!("/v2.0.0/{}", name.to_lowercase()))
                    .map(|(_, bytes)| bytes.clone());
                let Some(file) = file else {
                    let none = "HTTP/1.1 404 No\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                    let _ = stream.write_all(none.as_bytes()).await;
                    continue;
                };
                let range = request
                    .split("range: bytes=")
                    .nth(1)
                    .and_then(|r| r.lines().next()?.split_once('-'));
                let from = range.map_or(0, |(from, _)| from.parse().unwrap());
                let to = range
                    .and_then(|(_, to)| to.trim().parse::<usize>().ok())
                    .map_or(file.len(), |to| to + 1);
                let head = format!(
                    "HTTP/1.1 206 Part\r\ncontent-length: {}\r\n\
                     content-range: bytes {from}-{}/{}\r\nconnection: close\r\n\r\n",
                    to - from,
                    to - 1,
                    file.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&file[from..to]).await;
            }
        });
        address
    }

    /// The archive for this system with these files in it.
    fn pack(dir: &Path, files: &[(&str, &[u8])]) -> Vec<u8> {
        let name = archive_name("2.0.0");
        let top = if cfg!(target_os = "linux") {
            dir.join("Hermes-2.0.0-x86_64-linux")
        } else {
            dir.join("top")
        };
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(&top).unwrap();
        for (path, bytes) in files {
            std::fs::write(top.join(path), bytes).unwrap();
        }
        let mut tar = std::process::Command::new(tar().unwrap());
        if cfg!(target_os = "linux") {
            tar.args(["-czf", &name, "Hermes-2.0.0-x86_64-linux"])
                .current_dir(dir);
        } else {
            tar.args(["-a", "-cf", &format!("../{name}")])
                .args(files.iter().map(|(path, _)| *path))
                .current_dir(&top);
        }
        assert!(tar.status().unwrap().success());
        std::fs::read(dir.join(name)).unwrap()
    }

    #[tokio::test]
    async fn the_whole_app_replaces_only_what_differs() {
        // A folder as awkward as people's names.
        let dir = std::env::temp_dir().join(format!("hermes full ä日本-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (install, staging) = (dir.join("app"), dir.join("staging"));
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(PROGRAM), b"old program").unwrap();
        std::fs::write(install.join("same.dll"), b"same").unwrap();
        std::fs::write(install.join("config.toml"), b"my settings").unwrap();

        let new = b"new program".repeat(1000);
        let packed: Vec<(&str, &[u8])> = vec![
            (PROGRAM, &new),
            ("same.dll", b"same"),
            ("config.toml", b"# makes it portable"),
            ("new.dll", b"added"),
        ];
        let archive = pack(&dir.join("pack"), &packed);
        let key = SigningKey::from_bytes(&[7; 32]);
        let sign = |bytes: &[u8], key: &SigningKey| {
            let signature = key.sign(bytes).to_bytes();
            base64::engine::general_purpose::STANDARD
                .encode(signature)
                .into_bytes()
        };
        let sums = |name: &str| format!("{}  {name}\n", sha256_hex(&archive)).into_bytes();
        let files = Files::default();
        let base = serve(files.clone()).await;
        let release = format!("{base}/v2.0.0");
        let http = reqwest::Client::new();
        let keys = [key.verifying_key()];
        let stages = Mutex::new(Vec::new());
        let progress = |stage| stages.lock().unwrap().push(stage);
        let attempt = async || {
            let got = get(
                &http, &release, "2.0.0", &keys, &install, &staging, &progress,
            )
            .await;
            got.map_err(|fault| match fault {
                Fault::Source(why) => why,
                Fault::Here(why) => format!("here: {why}"),
            })
        };
        let put = |name: &str, bytes: Vec<u8>| {
            files.lock().unwrap().insert(name.to_owned(), bytes);
        };
        let name = archive_name("2.0.0");

        // Not signed by the key, an old release under a new number, and another archive.
        assert!(attempt().await.is_err(), "nothing there");
        put(&name, archive.clone());
        put(SUMS, sums(&name));
        let other = SigningKey::from_bytes(&[8; 32]);
        put(SUMS_SIGNATURE, sign(&sums(&name), &other));
        assert!(attempt().await.unwrap_err().contains("not signed"));
        let old = sums(&archive_name("1.0.0"));
        put(SUMS_SIGNATURE, sign(&old, &key));
        put(SUMS, old);
        assert!(attempt().await.unwrap_err().contains("has no"));
        put(SUMS_SIGNATURE, sign(&sums(&name), &key));
        put(SUMS, sums(&name));
        let mut spoiled = archive.clone();
        spoiled[40] ^= 1;
        put(&name, spoiled);
        assert!(attempt().await.unwrap_err().contains("not the one signed"));

        // The first half is there from an earlier try.
        put(&name, archive.clone());
        let part = staging.join("full").join(&name);
        std::fs::write(&part, &archive[..archive.len() / 2]).unwrap();
        stages.lock().unwrap().clear();
        let plan = attempt().await.unwrap();
        let first = stages.lock().unwrap()[0].clone();
        let (half, total) = (archive.len() as u64 / 2, archive.len() as u64);
        assert_eq!(
            first,
            Stage::Downloading {
                done: half,
                total,
                full: true
            }
        );
        let changed: Vec<_> = plan.steps.iter().map(|(f, _)| f.path.as_str()).collect();
        if cfg!(target_os = "linux") {
            assert_eq!(changed, [PROGRAM]);
        } else {
            assert_eq!(changed, [PROGRAM, "new.dll"]);
        }
        assert_eq!(std::fs::read(staging.join(PROGRAM)).unwrap(), new);
        assert!(!staging.join("config.toml").exists());
        assert!(!staging.join("full").exists(), "nothing is left over");
        assert_eq!(
            std::fs::read(install.join("config.toml")).unwrap(),
            b"my settings"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hashes_are_found_by_the_whole_name() {
        let hash = "0f".repeat(32);
        let sums = format!("{hash} *a.zip\n{hash}  b.zip\nshort  c.zip\n");
        assert_eq!(hash_of(&sums, "a.zip"), Some(hash.clone()));
        assert_eq!(hash_of(&sums, "b.zip"), Some(hash));
        for none in ["c.zip", ".zip", "zip"] {
            assert_eq!(hash_of(&sums, none), None, "{none}");
        }
    }
}
