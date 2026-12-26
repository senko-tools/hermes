//! Updating the desktop app in place, with as little downloaded as possible.
//!
//! Update stores (`hermes_proto::updates`) hold a manifest for each system, signed with Ed25519.
//! It lists every file of the app with its size and SHA-256, where to get each one whole
//! (compressed), and patches from the files of recent releases. The client hashes what it has,
//! and fetches nothing for files that did not change, a patch where it has a file a patch starts
//! from, and the whole file otherwise. Everything is checked against the signed hashes before it
//! is used. When no store helps, the whole app comes from the release page instead
//! ([`crate::update_full`]).
//!
//! Installing renames the files in use to `*.old` (Windows allows that for a running program),
//! moves the new ones in and starts the new version. The new version clears `*.old` once it is
//! up; if it does not come up, the old files are moved back.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use hermes_proto::updates::{Envelope, LATEST, Latest, OBJECTS, Version};
pub use hermes_proto::updates::{FileEntry, Manifest, PatchEntry};
use sha2::{Digest as _, Sha256};

/// The manifest's name among the files `make-update build` makes: Windows'.
pub const MANIFEST: &str = "update-manifest.json";
/// Linux's, which can be beside it (its assets start with `linux-`).
pub const MANIFEST_LINUX: &str = "update-manifest-linux.json";

/// The keys releases may be signed with (base64, with commas between them), built in by the
/// release workflow. Without one the app cannot update itself and only says that a new version
/// exists. A second one, kept offline, is for the day the first has to be replaced.
fn public_keys(text: &str) -> Vec<VerifyingKey> {
    text.split(',')
        .filter_map(|key| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(key.trim())
                .ok()?;
            VerifyingKey::from_bytes(&bytes.try_into().ok()?).ok()
        })
        .collect()
}

/// Whether one of `keys` made `signature` (base64) for `bytes`.
pub(crate) fn signed(bytes: &[u8], signature: &str, keys: &[VerifyingKey]) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(signature.trim())
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .is_some_and(|signature| {
            (keys.iter()).any(|key| key.verify_strict(bytes, &signature).is_ok())
        })
}

/// Reads a manifest that is known to be signed.
fn read_manifest(json: &[u8]) -> Result<Manifest, String> {
    let manifest: Manifest =
        serde_json::from_slice(json).map_err(|e| format!("the update list is broken: {e}"))?;
    for f in &manifest.files {
        safe_path(&f.path)?;
    }
    Ok(manifest)
}

/// A manifest path that stays inside the app's folder.
fn safe_path(path: &str) -> Result<&str, String> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return Err(format!("the update names a file it may not: {path}"));
    }
    Ok(path)
}

/// SHA-256 of bytes, lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of a file, or `None` if it is not there.
pub fn file_sha256(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hex(&hasher.finalize()))
}

/// How one file gets up to date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// A patch from the file that is there now.
    Patch { asset: String, size: u64 },
    /// The whole file.
    Full { asset: String, size: u64 },
}

impl How {
    pub fn size(&self) -> u64 {
        match self {
            How::Patch { size, .. } | How::Full { size, .. } => *size,
        }
    }
}

/// What an update needs: per file that changed, how to get it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub version: String,
    /// Where the downloads are; all of these have the same.
    pub sources: Vec<String>,
    pub steps: Vec<(FileEntry, How)>,
}

/// An update that is downloaded, checked and unpacked: [`install`] is next.
pub struct Ready {
    pub plan: Plan,
    pub staging: PathBuf,
}

impl Plan {
    /// Bytes to download.
    pub fn total(&self) -> u64 {
        self.steps.iter().map(|(_, how)| how.size()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// Compares the manifest with the files in `dir` (`hashes` gives a file's SHA-256, `None` if it
/// is missing). Files already right are left out.
pub fn plan(manifest: &Manifest, have: impl Fn(&str) -> Option<String>) -> Plan {
    let mut patches: BTreeMap<(&str, &str), &PatchEntry> = BTreeMap::new();
    for p in &manifest.patches {
        patches.insert((p.path.as_str(), p.from.as_str()), p);
    }
    let steps = manifest
        .files
        .iter()
        .filter_map(|f| {
            let current = have(&f.path);
            if current.as_deref() == Some(f.sha256.as_str()) {
                return None;
            }
            let how = current
                .as_deref()
                .and_then(|from| patches.get(&(f.path.as_str(), from)))
                .filter(|p| p.size < f.full_size)
                .map_or_else(
                    || How::Full {
                        asset: f.full.clone(),
                        size: f.full_size,
                    },
                    |p| How::Patch {
                        asset: p.asset.clone(),
                        size: p.size,
                    },
                );
            Some((f.clone(), how))
        })
        .collect();
    Plan {
        version: manifest.version.clone(),
        sources: Vec::new(),
        steps,
    }
}

/// The largest window a patch may need (a file up to 1 GiB).
const MAX_WINDOW_LOG: u32 = 30;

fn window_log(len: usize) -> u32 {
    (usize::BITS - len.max(1 << 20).leading_zeros()).clamp(20, MAX_WINDOW_LOG)
}

/// What bsdiff patches start with; zstd's start with zstd's own mark.
const BSDIFF: &[u8] = b"BSDIFF40";

/// A patch that makes `new` out of `old`: the smaller of two kinds. bsdiff is made for programs,
/// where a change moves the addresses in all of the code; zstd (`old` as the reference) does
/// better on some other files.
pub fn make_patch(old: &[u8], new: &[u8], level: i32) -> std::io::Result<Vec<u8>> {
    let zstd = make_zstd_patch(old, new, level)?;
    let mut bsdiff = Vec::new();
    qbsdiff::Bsdiff::new(old, new)
        .compression_level(9)
        .compare(std::io::Cursor::new(&mut bsdiff))?;
    Ok(if bsdiff.len() < zstd.len() {
        bsdiff
    } else {
        zstd
    })
}

fn make_zstd_patch(old: &[u8], new: &[u8], level: i32) -> std::io::Result<Vec<u8>> {
    use zstd::stream::raw::{CParameter, Encoder};
    let mut encoder = Encoder::with_ref_prefix(level, old)?;
    encoder.set_parameter(CParameter::WindowLog(window_log(old.len().max(new.len()))))?;
    encoder.set_parameter(CParameter::EnableLongDistanceMatching(true))?;
    let mut writer = zstd::stream::zio::Writer::new(Vec::new(), encoder);
    writer.write_all(new)?;
    writer.finish()?;
    Ok(writer.into_inner().0)
}

/// The file a patch makes from `old`.
pub fn apply_patch(old: &[u8], patch: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    if patch.starts_with(BSDIFF) {
        qbsdiff::Bspatch::new(patch)?.apply(old, &mut out)?;
        return Ok(out);
    }
    use zstd::stream::raw::{DParameter, Decoder};
    let mut decoder = Decoder::with_ref_prefix(old)?;
    decoder.set_parameter(DParameter::WindowLogMax(MAX_WINDOW_LOG))?;
    let mut reader = zstd::stream::zio::Reader::new(patch, decoder);
    reader.read_to_end(&mut out)?;
    Ok(out)
}

/// A whole file, compressed for download.
pub fn compress_full(bytes: &[u8], level: i32) -> std::io::Result<Vec<u8>> {
    zstd::stream::encode_all(bytes, level)
}

fn decompress_full(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut decoder = zstd::stream::read::Decoder::new(bytes)?;
    decoder.window_log_max(MAX_WINDOW_LOG)?;
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

/// What the updater is doing, for its window. Each step comes once, in this order; only going over
/// to the full download starts them again.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    Checking,
    /// Bytes done of all bytes. `full`: the whole app, as no update store could help.
    Downloading {
        done: u64,
        total: u64,
        full: bool,
    },
    /// Bytes made of all bytes the new files have; 0 of 0 while that is not known.
    Unpacking {
        done: u64,
        total: u64,
    },
    Installing,
    Restarting,
    UpToDate,
    Failed(String),
}

/// Where downloads of `version` wait until installed: in a portable folder (`config.toml` next
/// to the program) inside it, so nothing is left on the computer; otherwise the user's cache.
pub fn staging_dir(version: &str) -> Option<PathBuf> {
    if let Some(dir) = install_dir()
        && dir.join(crate::config::CONFIG_FILE).is_file()
    {
        return Some(dir.join("update").join(version));
    }
    let base = directories::ProjectDirs::from("tools", "senko", "Hermes")?;
    Some(base.cache_dir().join("update").join(version))
}

/// The folder the running app is in.
pub fn install_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// For downloads, and for `make-update` to publish with.
pub fn http() -> Result<reqwest::Client, String> {
    let config =
        crate::tls::client_config(crate::tls::Trust::Ca, true).map_err(|e| e.to_string())?;
    reqwest::Client::builder()
        .use_preconfigured_tls((*config).clone())
        .dns_resolver(crate::net::Resolver)
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("hermes-client/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// Whether this build listens to `HERMES_UPDATE_SOURCES`, `HERMES_UPDATE_DOWNLOADS` and
/// `HERMES_UPDATE_KEY` in the environment: debug builds, and release builds made with
/// `HERMES_UPDATE_TESTING=1` set at build time (to try updating on one PC, see
/// docs/desktop-client.md). Official releases never set it, so their updates only come from the
/// places built in and only with the built-in key.
pub const TESTING: bool = cfg!(debug_assertions) || option_env!("HERMES_UPDATE_TESTING").is_some();

/// A setting of the build, which the environment may replace when [`TESTING`]. Empty is unset:
/// that is how the release workflow passes a variable the repository does not have.
fn setting(name: &str, built_in: Option<&str>) -> Option<String> {
    (TESTING.then(|| std::env::var(name).ok()).flatten())
        .or_else(|| built_in.map(str::to_owned))
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
}

/// The GitHub repository whose releases these builds follow, `owner/name`. The release workflow
/// builds in the one it runs in, so a fork follows its own.
pub fn repository() -> &'static str {
    match option_env!("HERMES_UPDATE_REPO") {
        Some(repository) if !repository.is_empty() => repository,
        _ => "senko-tools/hermes",
    }
}

/// Where a release's own files are: `{downloads}/v{version}/{file}`. GitHub's, unless
/// `HERMES_UPDATE_DOWNLOADS` names another place laid out like that.
fn downloads() -> String {
    setting(
        "HERMES_UPDATE_DOWNLOADS",
        option_env!("HERMES_UPDATE_DOWNLOADS"),
    )
    .unwrap_or_else(|| format!("https://github.com/{}/releases/download", repository()))
}

/// The keys to check with.
fn keys() -> Vec<VerifyingKey> {
    let built_in = option_env!("HERMES_UPDATE_PUBLIC_KEY");
    public_keys(&setting("HERMES_UPDATE_KEY", built_in).unwrap_or_default())
}

/// The update stores to ask (`https://chat.example.org/updates`, with commas between them). They
/// need not be trusted: what they give is checked against the keys.
fn sources() -> Vec<String> {
    let built_in = option_env!("HERMES_UPDATE_SOURCES");
    setting("HERMES_UPDATE_SOURCES", built_in)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// This system's name in [`Latest::manifests`].
const SYSTEM: &str = if cfg!(target_os = "linux") {
    "linux"
} else {
    "windows"
};

/// What each store has, of those that answer with something signed.
async fn ask_stores(
    http: &reqwest::Client,
    sources: Vec<String>,
    keys: &[VerifyingKey],
) -> Vec<(String, Latest)> {
    let asked = sources.into_iter().map(async |source| {
        let url = format!("{source}/{LATEST}");
        let latest = async {
            let ask = tokio::time::timeout(STORE_PATIENCE, get_all(http, &url));
            let bytes = ask.await.map_err(|_| "no answer".to_owned())??;
            let envelope: Envelope = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            envelope.open(|text, signature| signed(text, signature, keys))
        };
        match latest.await {
            Ok(latest) => Some((source, latest)),
            Err(why) => {
                tracing::info!("update store {source}: {why}");
                None
            }
        }
    });
    let answers = futures_util::future::join_all(asked).await;
    answers.into_iter().flatten().collect()
}

/// How long a store may take to say what it has.
const STORE_PATIENCE: Duration = Duration::from_secs(15);

/// The newest release for this system the update stores have, if it is newer than `current`. A
/// store that is behind, or holds releases back, does not matter while another one is not.
pub async fn check_stores(current: &str) -> Option<crate::update::Update> {
    let (sources, keys) = (sources(), keys());
    if sources.is_empty() || keys.is_empty() {
        return None;
    }
    let answers = ask_stores(&http().ok()?, sources, &keys).await;
    newest(answers, current)
}

fn newest(answers: Vec<(String, Latest)>, current: &str) -> Option<crate::update::Update> {
    let current = Version::parse(current)?;
    let (version, latest) = answers
        .into_iter()
        .filter(|(_, latest)| latest.manifests.contains_key(SYSTEM))
        .filter_map(|(_, latest)| Some((Version::parse(&latest.version)?, latest)))
        .filter(|(version, _)| {
            *version > current && (version.pre.is_none() || current.pre.is_some())
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))?;
    let notes = latest
        .notes
        .iter()
        .filter(|n| Version::parse(&n.version).is_some_and(|v| v > current && v <= version))
        .map(|n| crate::update::ReleaseNotes {
            version: n.version.clone(),
            date: None,
            lines: crate::update::parse_notes(&n.text),
        })
        .collect();
    Some(crate::update::Update {
        version: latest.version,
        url: latest.url,
        notes,
    })
}

/// `version`'s manifest from the stores that have it, and those stores.
async fn from_stores(
    http: &reqwest::Client,
    sources: Vec<String>,
    version: &str,
    keys: &[VerifyingKey],
) -> Option<(Manifest, Vec<String>)> {
    let mut answers = ask_stores(http, sources, keys).await;
    answers.retain(|(_, latest)| latest.version == version);
    let named = answers.first()?.1.manifests.get(SYSTEM)?.clone();
    answers.retain(|(_, latest)| latest.manifests.get(SYSTEM) == Some(&named));
    let sources: Vec<String> = answers.into_iter().map(|(source, _)| source).collect();
    for source in &sources {
        let Ok(json) = get_all(http, &format!("{source}/{OBJECTS}{}", named.hash)).await else {
            continue;
        };
        if sha256_hex(&json) != named.hash {
            tracing::warn!("update store {source}: the manifest is not the one signed");
            continue;
        }
        match read_manifest(&json) {
            Ok(manifest) if manifest.version == version && manifest.objects().is_some() => {
                return Some((manifest, sources));
            }
            _ => tracing::warn!("update {version}: its manifest does not fit"),
        }
    }
    None
}

/// Whether this build can update itself: it has a release key and knows its folder, on Windows,
/// or on Linux in a folder of its own (`install.sh`'s or a portable one) rather than one a
/// package manager or a sandbox owns. Elsewhere the app only says that a new version exists and
/// links to it.
pub fn available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(check_available)
}

fn check_available() -> bool {
    let Some(dir) = install_dir() else {
        return false;
    };
    let platform = if cfg!(windows) {
        true
    } else if cfg!(target_os = "linux") {
        self_managed(&dir)
    } else {
        false
    };
    platform && !keys().is_empty()
}

/// Linux: the app's folder is its own to change. Not under the system's folders, not in a
/// Flatpak, Snap or AppImage, not turned off with `HERMES_NO_UPDATE`, and writable.
fn self_managed(dir: &Path) -> bool {
    const SYSTEM: [&str; 6] = ["/usr", "/opt", "/nix", "/gnu", "/snap", "/var/lib/flatpak"];
    if SYSTEM.iter().any(|s| dir.starts_with(s)) {
        return false;
    }
    if ["FLATPAK_ID", "SNAP", "APPIMAGE", "HERMES_NO_UPDATE"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
    {
        return false;
    }
    let probe = dir.join(".hermes-update-probe");
    let writable = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    writable
}

pub(crate) async fn get_all(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let res = http.get(url).send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("{url} answered {}", res.status()));
    }
    Ok(res.bytes().await.map_err(|e| e.to_string())?.to_vec())
}

/// Why an update did not come.
pub(crate) enum Fault {
    /// The source's: another one may do better.
    Source(String),
    /// This computer's (a full disk, say): it would go wrong from anywhere.
    Here(String),
}

/// Something went wrong with this computer's files.
fn here(what: &Path) -> impl FnOnce(std::io::Error) -> Fault {
    move |err| Fault::Here(format!("{}: {err}", what.display()))
}

/// Gets what this install needs to become `version`, from the update stores or, when they cannot
/// help, whole from the release page. `None` when nothing is different. `progress` hears about
/// every stage; what was cut off goes on from where it stopped.
pub async fn get(
    version: &str,
    progress: impl Fn(Stage) + Send + Sync,
) -> Result<Option<Ready>, String> {
    if !available() {
        return Err("this copy of Hermes cannot update itself".into());
    }
    let install = install_dir().ok_or("the app's folder is unknown")?;
    let staging = staging_dir(version).ok_or("no place to keep the download")?;
    let from = Places {
        stores: sources(),
        downloads: downloads(),
        keys: keys(),
    };
    let plan = get_into(&http()?, &from, version, &install, &staging, &progress).await?;
    Ok((!plan.is_empty()).then_some(Ready { plan, staging }))
}

/// Where updates come from, and whose they have to be.
struct Places {
    stores: Vec<String>,
    downloads: String,
    keys: Vec<VerifyingKey>,
}

/// [`get`] for the app in `install`, with the new files going to `staging`.
async fn get_into(
    http: &reqwest::Client,
    from: &Places,
    version: &str,
    install: &Path,
    staging: &Path,
    progress: &(impl Fn(Stage) + Send + Sync),
) -> Result<Plan, String> {
    match small_update(http, from, version, install, staging, progress).await {
        Ok(plan) => return Ok(plan),
        Err(Fault::Here(err)) => return Err(err),
        Err(Fault::Source(why)) => tracing::info!("update {version}: {why}; getting all of it"),
    }
    let release = format!("{}/v{version}", from.downloads);
    crate::update_full::get(
        http, &release, version, &from.keys, install, staging, progress,
    )
    .await
    .map_err(|fault| match fault {
        Fault::Source(why) | Fault::Here(why) => why,
    })
}

/// Only what changed, from the update stores.
async fn small_update(
    http: &reqwest::Client,
    from: &Places,
    version: &str,
    install: &Path,
    staging: &Path,
    progress: &(impl Fn(Stage) + Send + Sync),
) -> Result<Plan, Fault> {
    let (manifest, sources) = from_stores(http, from.stores.clone(), version, &from.keys)
        .await
        .ok_or_else(|| Fault::Source("no update store has it".into()))?;
    let dir = install.to_owned();
    let have = move |path: &str| file_sha256(&dir.join(path));
    let mut plan = tokio::task::spawn_blocking(move || plan(&manifest, have))
        .await
        .map_err(|e| Fault::Here(e.to_string()))?;
    plan.sources = sources;
    download_into(http, &plan, install, staging, progress).await?;
    Ok(plan)
}

/// Fetches `asset` into `part`, from where an earlier try stopped, from the first of the
/// sources that gives all of it. `got` hears how much of it is there.
async fn fetch(
    http: &reqwest::Client,
    sources: &[String],
    asset: &str,
    size: u64,
    part: &Path,
    got: impl Fn(u64),
) -> Result<(), Fault> {
    let mut why = "there is nowhere to download it from".to_owned();
    for source in sources {
        match fetch_from(http, &format!("{source}/{asset}"), size, part, &got).await {
            Ok(()) if is_the_object(asset, part) => return Ok(()),
            Ok(()) => {
                // Not to be gone on with from the next source.
                let _ = std::fs::remove_file(part);
                why = format!("{asset} is not the file the release has");
            }
            Err(Fault::Source(err)) => why = err,
            Err(here) => return Err(here),
        }
        tracing::warn!("update: {source}: {why}");
    }
    Err(Fault::Source(why))
}

/// A store's file is named by its hash; one of a GitHub release is checked once unpacked.
fn is_the_object(asset: &str, part: &Path) -> bool {
    asset
        .strip_prefix(OBJECTS)
        .is_none_or(|hash| file_sha256(part).as_deref() == Some(hash))
}

/// Fetches the `size` bytes at `url` into `part`, from where an earlier try stopped.
pub(crate) async fn fetch_from(
    http: &reqwest::Client,
    url: &str,
    size: u64,
    part: &Path,
    report: &impl Fn(u64),
) -> Result<(), Fault> {
    let lost = |err: reqwest::Error| Fault::Source(err.to_string());
    let mut got = std::fs::metadata(part).map_or(0, |m| m.len());
    if got > size {
        // Of something else.
        let _ = std::fs::remove_file(part);
        got = 0;
    }
    report(got);
    if got == size {
        return Ok(());
    }
    let mut req = http.get(url);
    if got > 0 {
        req = req.header("Range", format!("bytes={got}-"));
    }
    let mut res = req.send().await.map_err(lost)?;
    let resumed = res.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if !res.status().is_success() {
        return Err(Fault::Source(format!("{url} answered {}", res.status())));
    }
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(part)
        .map_err(here(part))?;
    if !resumed {
        got = 0;
    }
    // A connection that says nothing for a while is gone.
    while let Some(chunk) = tokio::time::timeout(SILENCE, res.chunk())
        .await
        .map_err(|_| Fault::Source(format!("{url} stopped answering")))?
        .map_err(lost)?
    {
        got += chunk.len() as u64;
        if got > size {
            break;
        }
        out.write_all(&chunk).map_err(here(part))?;
        report(got);
    }
    if got != size {
        return Err(Fault::Source(format!("{url} did not send all of it")));
    }
    Ok(())
}

/// How long a download may send nothing.
const SILENCE: Duration = Duration::from_secs(30);

/// Downloads all that `plan` needs, then rebuilds every changed file in `staging`, checked against
/// the manifest.
async fn download_into(
    http: &reqwest::Client,
    plan: &Plan,
    install: &Path,
    staging: &Path,
    progress: &(impl Fn(Stage) + Send + Sync),
) -> Result<(), Fault> {
    if plan.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(staging).map_err(here(staging))?;
    let total = plan.total();
    // A source that fails halfway makes the next one start a file again: that is not shown.
    let most = std::sync::atomic::AtomicU64::new(0);
    let report = |done: u64| {
        let before = most.fetch_max(done, std::sync::atomic::Ordering::Relaxed);
        progress(Stage::Downloading {
            done: done.max(before),
            total,
            full: false,
        });
    };
    let mut done = 0;
    report(done);
    let mut parts = Vec::new();
    for (_, how) in &plan.steps {
        let (How::Patch { asset, .. } | How::Full { asset, .. }) = how;
        let part = staging.join(format!("{}.part", asset.replace('/', "-")));
        let got = |got| report(done + got);
        fetch(http, &plan.sources, asset, how.size(), &part, got).await?;
        done += how.size();
        parts.push(part);
    }

    let total = plan.steps.iter().map(|(file, _)| file.size).sum();
    let mut done = 0;
    progress(Stage::Unpacking { done, total });
    for ((file, how), part) in plan.steps.iter().zip(&parts) {
        let (file, how, part) = (file.clone(), how.clone(), part.clone());
        let size = file.size;
        let (old, target) = (install.join(&file.path), staging.join(&file.path));
        // Tens of megabytes: not on a thread others wait for.
        tokio::task::spawn_blocking(move || build(&file, &how, &part, &old, &target))
            .await
            .map_err(|e| Fault::Here(e.to_string()))??;
        done += size;
        progress(Stage::Unpacking { done, total });
    }
    for part in parts {
        let _ = std::fs::remove_file(part);
    }
    Ok(())
}

/// Makes one new file at `target` out of its download (and `old`, for a patch).
fn build(file: &FileEntry, how: &How, part: &Path, old: &Path, target: &Path) -> Result<(), Fault> {
    let bytes = std::fs::read(part).map_err(here(part))?;
    let built = match how {
        How::Patch { .. } => std::fs::read(old).and_then(|old| apply_patch(&old, &bytes)),
        How::Full { .. } => decompress_full(&bytes),
    };
    let built = built
        .ok()
        .filter(|built| sha256_hex(built) == file.sha256)
        .ok_or_else(|| {
            // The next try gets it afresh.
            let _ = std::fs::remove_file(part);
            Fault::Source(format!(
                "{} did not come out as the release has it",
                file.path
            ))
        })?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(here(parent))?;
    }
    std::fs::write(target, built).map_err(here(target))?;
    keep_permissions(old, target);
    if file_sha256(target).as_deref() != Some(file.sha256.as_str()) {
        return Err(Fault::Here(format!(
            "{} changed after it was unpacked",
            file.path
        )));
    }
    Ok(())
}

/// Unix: the new file gets the old one's permissions (above all, a program stays runnable); a
/// new file without an extension is taken for a program.
#[cfg(unix)]
pub(crate) fn keep_permissions(old: &Path, new: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = match std::fs::metadata(old) {
        Ok(meta) => meta.permissions().mode(),
        Err(_) if new.extension().is_none() => 0o755,
        Err(_) => return,
    };
    let _ = std::fs::set_permissions(new, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
pub(crate) fn keep_permissions(_old: &Path, _new: &Path) {}

/// The marker the new version deletes once it is up.
const STARTED_MARKER: &str = ".update-pending";

/// Moves the staged files of `plan` into the app's folder, keeping the old ones as `*.old`.
/// Undone if anything fails on the way.
pub fn install(plan: &Plan, staging: &Path) -> Result<(), String> {
    let dir = install_dir().ok_or("the app's folder is unknown")?;
    let mut moved: Vec<PathBuf> = Vec::new();
    let undo = |moved: &[PathBuf]| {
        for target in moved.iter().rev() {
            let _ = std::fs::remove_file(target);
            let _ = std::fs::rename(old_name(target), target);
        }
    };
    for (file, _) in &plan.steps {
        let target = dir.join(&file.path);
        let old = old_name(&target);
        let _ = std::fs::remove_file(&old);
        if target.exists()
            && let Err(err) = std::fs::rename(&target, &old)
        {
            undo(&moved);
            return Err(format!("{} is in use ({err})", file.path));
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let staged = staging.join(&file.path);
        if let Err(err) = std::fs::rename(&staged, &target)
            .or_else(|_| std::fs::copy(&staged, &target).map(|_| ()))
        {
            moved.push(target);
            undo(&moved);
            return Err(format!("{} could not be put in place ({err})", file.path));
        }
        moved.push(target);
    }
    let _ = std::fs::write(dir.join(STARTED_MARKER), &plan.version);
    let _ = std::fs::remove_dir_all(staging);
    // The `update` folder too once empty (in a portable folder it sits beside the program).
    if let Some(parent) = staging.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

fn old_name(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// The name `me` has when installed. The old program is `*.old` after an update: always for the
/// watcher, and on Linux at once, because a running program's path follows its renaming there.
fn installed_name(me: &Path) -> PathBuf {
    if me.extension().is_some_and(|e| e == "old") {
        me.with_extension("")
    } else {
        me.to_path_buf()
    }
}

/// Every `*.old` the last update left in `dir`.
fn old_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "old") {
                out.push(path);
            }
        }
    }
    out
}

/// The new version is up: the old files and the marker go. The watcher still runs from
/// `hermes.exe.old` for up to half a second after the marker goes, and Windows does not delete a
/// running program, so what is still in use is tried again for a little while.
pub fn finish_started() {
    let Some(dir) = install_dir() else { return };
    if std::fs::remove_file(dir.join(STARTED_MARKER)).is_ok() {
        tracing::info!("update installed");
    }
    let mut left: Vec<PathBuf> = old_files(&dir)
        .into_iter()
        .filter(|old| std::fs::remove_file(old).is_err())
        .collect();
    if left.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("update-cleanup".into())
        .spawn(move || {
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(250));
                left.retain(|old| std::fs::remove_file(old).is_err() && old.exists());
                if left.is_empty() {
                    return;
                }
            }
            tracing::info!(
                "could not remove {} old file(s) of the last update",
                left.len()
            );
        });
}

/// Whether the new version has said it is up.
pub fn new_version_started() -> bool {
    install_dir().is_none_or(|dir| !dir.join(STARTED_MARKER).exists())
}

/// The new version did not come up: the old files go back.
pub fn roll_back() {
    let Some(dir) = install_dir() else { return };
    for old in old_files(&dir) {
        let target = old.with_extension("");
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::rename(&old, &target);
    }
    let _ = std::fs::remove_file(dir.join(STARTED_MARKER));
}

/// Run by the old program (as `hermes.exe.old --update-watch`): starts the new version and
/// waits for it to say it is up. If it ends or hangs before that, the old files go back and the
/// old version starts again.
pub const WATCH_FLAG: &str = "--update-watch";
/// Given to the new version by the watcher: the old one may still be closing.
pub const AFTER_FLAG: &str = "--after-update";
/// Given to the old version when it is back because the new one did not start.
pub const FAILED_FLAG: &str = "--update-failed";

/// Whether this start follows an update that was undone. Updating by itself waits for the next
/// start then: a release that can't start would be tried again and again.
pub fn undone() -> bool {
    std::env::args_os().any(|a| a == FAILED_FLAG)
}

/// How long a new version gets to come up.
const START_WITHIN: Duration = Duration::from_secs(60);

pub fn watch(args: &[std::ffi::OsString]) {
    let Ok(me) = std::env::current_exe() else {
        return;
    };
    // `hermes.exe.old` starts `hermes.exe`.
    let new_exe = installed_name(&me);
    let Ok(mut child) = std::process::Command::new(&new_exe)
        .arg(AFTER_FLAG)
        .args(args)
        .spawn()
    else {
        roll_back();
        let _ = std::process::Command::new(&new_exe)
            .arg(FAILED_FLAG)
            .args(args)
            .spawn();
        return;
    };
    let started = std::time::Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if new_version_started() {
            return;
        }
        let ended = matches!(child.try_wait(), Ok(Some(_)));
        if ended || started.elapsed() >= START_WITHIN {
            let _ = child.kill();
            let _ = child.wait();
            roll_back();
            let _ = std::process::Command::new(&new_exe)
                .arg(FAILED_FLAG)
                .args(args)
                .spawn();
            return;
        }
    }
}

/// After [`install`]: starts the watcher, which starts the new version. The caller quits next.
pub fn restart(args: &[std::ffi::OsString]) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let watcher = old_name(&installed_name(&me));
    // The program itself did not change: a copy of it watches (and is cleared up the same way).
    if !watcher.exists() {
        std::fs::copy(&me, &watcher).map_err(|e| format!("could not restart: {e}"))?;
    }
    std::process::Command::new(watcher)
        .arg(WATCH_FLAG)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not restart: {e}"))
}

/// `340 KB / 2.1 MB` as `0.3 / 2.1 MB`: both numbers in the total's unit, so they read
/// together.
pub fn human_progress(done: u64, total: u64) -> String {
    const UNITS: [(&str, f64); 4] = [
        ("GB", 1024.0 * 1024.0 * 1024.0),
        ("MB", 1024.0 * 1024.0),
        ("KB", 1024.0),
        ("B", 1.0),
    ];
    let (unit, size) = UNITS
        .into_iter()
        .find(|(_, size)| total as f64 >= *size)
        .unwrap_or(("B", 1.0));
    let (d, t) = (done.min(total) as f64 / size, total as f64 / size);
    match unit {
        "B" => format!("{} / {} B", done.min(total), total),
        "KB" => format!("{d:.0} / {t:.0} KB"),
        _ if t >= 100.0 => format!("{d:.0} / {t:.0} {unit}"),
        _ if t >= 10.0 => format!("{d:.1} / {t:.1} {unit}"),
        _ => format!("{d:.2} / {t:.2} {unit}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn entry(path: &str, data: &[u8]) -> FileEntry {
        FileEntry {
            path: path.into(),
            size: data.len() as u64,
            sha256: sha256_hex(data),
            full: format!("{path}.zst"),
            full_size: 1000,
        }
    }

    #[test]
    fn plans_only_what_changed_and_prefers_patches() {
        let (a_old, a_new, b, c) = (b"a1".as_slice(), b"a2".as_slice(), b"b".as_slice(), b"c");
        let manifest = Manifest {
            version: "1.3.0".into(),
            files: vec![
                entry("hermes.exe", a_new),
                entry("b.dll", b),
                entry("c.txt", c),
            ],
            patches: vec![PatchEntry {
                path: "hermes.exe".into(),
                from: sha256_hex(a_old),
                asset: "hermes.exe.from-x.patch".into(),
                size: 40,
            }],
        };
        let have = |path: &str| match path {
            "hermes.exe" => Some(sha256_hex(a_old)),
            "b.dll" => Some(sha256_hex(b)),
            _ => None,
        };
        let plan = plan(&manifest, have);
        assert_eq!(plan.steps.len(), 2, "b.dll is already right");
        assert_eq!(
            plan.steps[0].1,
            How::Patch {
                asset: "hermes.exe.from-x.patch".into(),
                size: 40
            }
        );
        assert!(
            matches!(plan.steps[1].1, How::Full { .. }),
            "c.txt is missing"
        );
        assert_eq!(plan.total(), 1040);
    }

    #[test]
    fn patches_rebuild_the_new_file() {
        let old: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
        let mut new = old.clone();
        new[400_000..400_100].fill(7);
        new.extend_from_slice(b"tail");
        let patch = make_patch(&old, &new, 19).unwrap();
        assert!(patch.len() < new.len() / 50, "patch {} bytes", patch.len());
        assert_eq!(apply_patch(&old, &patch).unwrap(), new);
        // From another file it makes something else (the hash check then refuses it).
        let other = vec![3u8; old.len()];
        assert!(apply_patch(&other, &patch).map_or(true, |out| out != new));
        let full = compress_full(&new, 3).unwrap();
        assert_eq!(decompress_full(&full).unwrap(), new);
    }

    #[test]
    fn manifests_name_files_inside_the_folder() {
        let manifest = |path: &str| {
            serde_json::to_vec(&Manifest {
                version: "1.3.0".into(),
                files: vec![entry(path, b"x")],
                patches: vec![],
            })
            .unwrap()
        };
        assert!(read_manifest(&manifest("sub/hermes.exe")).is_ok());
        for bad in ["../evil.exe", "C:/evil.exe", "/evil", "a\\b", ""] {
            assert!(read_manifest(&manifest(bad)).is_err(), "{bad}");
        }
    }

    /// Programs get the kind of patch made for them, and patches of the other kind still work.
    #[test]
    fn both_kinds_of_patches_work_and_the_smaller_one_is_made() {
        // Like code after a change near its start: every address behind it moves a little.
        let code = |shift: u32| -> Vec<u8> {
            (0..60_000u32)
                .flat_map(|n| {
                    let noise = n.wrapping_mul(2_654_435_761).to_le_bytes();
                    let address = (n * 37 + shift).to_le_bytes();
                    [
                        noise[3], noise[2], address[0], address[1], address[2], noise[1],
                    ]
                })
                .collect()
        };
        let (old, new) = (code(0), code(16));
        let zstd = make_zstd_patch(&old, &new, 19).unwrap();
        let patch = make_patch(&old, &new, 19).unwrap();
        assert!(patch.starts_with(BSDIFF));
        assert!(patch.len() < zstd.len());
        for patch in [zstd, patch] {
            assert_eq!(apply_patch(&old, &patch).unwrap(), new);
        }
        assert!(apply_patch(&old, b"BSDIFF40 and then nonsense, long enough").is_err());
    }

    #[test]
    fn the_new_version_is_started_whatever_the_old_one_is_called_by_now() {
        for (running, installed) in [
            ("app/hermes", "app/hermes"),
            ("app/hermes.old", "app/hermes"),
            ("app/hermes.exe", "app/hermes.exe"),
            ("app/hermes.exe.old", "app/hermes.exe"),
        ] {
            assert_eq!(installed_name(Path::new(running)), Path::new(installed));
        }
    }

    #[test]
    fn progress_reads_in_the_totals_unit() {
        assert_eq!(human_progress(340 * 1024, 2_202_009), "0.33 / 2.10 MB");
        assert_eq!(human_progress(12 * 1024, 840 * 1024), "12 / 840 KB");
        assert_eq!(human_progress(500, 900), "500 / 900 B");
        assert_eq!(
            human_progress(1_342_177_280, 1_503_238_553),
            "1.25 / 1.40 GB"
        );
        assert_eq!(human_progress(5 << 20, 45 << 20), "5.0 / 45.0 MB");
        assert_eq!(human_progress(9, 5), "5 / 5 B", "never past the total");
    }

    fn latest(version: &str, notes: &[&str]) -> Latest {
        let manifest = hermes_proto::updates::Object {
            hash: "00".repeat(32),
            size: 1,
        };
        Latest {
            version: version.into(),
            url: format!("https://example.org/{version}"),
            manifests: [(SYSTEM.to_owned(), manifest)].into(),
            notes: (notes.iter())
                .map(|v| hermes_proto::updates::Notes {
                    version: (*v).into(),
                    text: "- a".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_store_that_is_behind_holds_nobody_back() {
        let answers = || {
            vec![
                ("old".to_owned(), latest("1.1.0", &["1.1.0", "1.0.0"])),
                (
                    "new".to_owned(),
                    latest("1.2.0", &["1.2.0", "1.1.0", "1.0.0"]),
                ),
                ("beta".to_owned(), latest("1.3.0-beta.1", &[])),
            ]
        };
        let update = newest(answers(), "1.0.0").unwrap();
        assert_eq!(update.version, "1.2.0");
        let notes: Vec<_> = update.notes.iter().map(|n| n.version.as_str()).collect();
        assert_eq!(notes, ["1.2.0", "1.1.0"]);
        // Never back, and test versions only for those who have one.
        assert_eq!(newest(answers(), "1.2.0"), None);
        assert_eq!(
            newest(answers(), "1.3.0-a").unwrap().version,
            "1.3.0-beta.1"
        );
    }

    /// Two servers host a release, the second copied from the first; the app is updated from
    /// them, also when one of them has a file that is not the right one.
    #[tokio::test]
    async fn updates_come_from_stores_on_servers() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let keys = [key.verifying_key()];
        let public = base64::engine::general_purpose::STANDARD.encode(keys[0].to_bytes());
        let store = async |name: &str| {
            let public = public.clone();
            hermes_server::testing::spawn(name, false, |config| {
                config.updates.enabled = true;
                config.updates.accept_uploads = true;
                config.updates.public_keys = vec![public];
            })
            .await
        };
        let (one, two) = (store("updates-one").await, store("updates-two").await);
        let address = |server: &hermes_server::testing::TestServer| {
            format!("https://{}/updates", server.host())
        };
        let http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap();

        let (built, install) = (one.dir.join("built"), one.dir.join("app"));
        let staging = one.dir.join("staging");
        std::fs::create_dir_all(&built).unwrap();
        std::fs::create_dir_all(&install).unwrap();
        let old: Vec<u8> = (0..200_000u32)
            .flat_map(|n| (n / 7).to_le_bytes())
            .collect();
        let mut new = old.clone();
        new[1000] ^= 1;
        let full = compress_full(&new, 3).unwrap();
        let patch = make_patch(&old, &new, 3).unwrap();
        let extra = compress_full(b"new in this version", 3).unwrap();
        for (name, bytes) in [("a.zst", &full), ("a.patch", &patch), ("b.zst", &extra)] {
            std::fs::write(built.join(name), bytes).unwrap();
        }
        let file = |path: &str, bytes: &[u8], full: &str, packed: &[u8]| FileEntry {
            path: path.into(),
            size: bytes.len() as u64,
            sha256: sha256_hex(bytes),
            full: full.into(),
            full_size: packed.len() as u64,
        };
        let manifest = Manifest {
            version: "2.0.0".into(),
            files: vec![
                file("hermes.exe", &new, "a.zst", &full),
                file("extra.dll", b"new in this version", "b.zst", &extra),
            ],
            patches: vec![PatchEntry {
                path: "hermes.exe".into(),
                from: sha256_hex(&old),
                asset: "a.patch".into(),
                size: patch.len() as u64,
            }],
        };
        let json = serde_json::to_vec(&manifest).unwrap();
        let name = if cfg!(target_os = "linux") {
            MANIFEST_LINUX
        } else {
            MANIFEST
        };
        std::fs::write(built.join(name), &json).unwrap();
        std::fs::write(install.join("hermes.exe"), &old).unwrap();

        let release = |key: &SigningKey| {
            crate::update_store::release(&built, "2.0.0", "", "## 2.0.0\n- better soup\n", key)
                .unwrap()
        };
        let wrong = release(&SigningKey::from_bytes(&[8; 32]));
        let refused = crate::update_store::publish(&http, &wrong, &address(&one)).await;
        assert!(refused.unwrap_err().contains("403"));
        crate::update_store::publish(&http, &release(&key), &address(&one))
            .await
            .unwrap();
        crate::update_store::copy(&http, &address(&one), &address(&two))
            .await
            .unwrap();

        // A server that is not there and one with a spoiled file do not matter.
        let packed = object_file(&one, &extra);
        std::fs::write(packed, vec![0; extra.len()]).unwrap();
        let sources = vec![
            "https://127.0.0.1:1/updates".into(),
            address(&one),
            address(&two),
        ];
        let answers = ask_stores(&http, sources.clone(), &keys).await;
        assert_eq!(newest(answers, "1.0.0").unwrap().version, "2.0.0");
        let (manifest, sources) = from_stores(&http, sources, "2.0.0", &keys).await.unwrap();
        let update = plan(&manifest, |path| file_sha256(&install.join(path)));
        assert!(matches!(update.steps[0].1, How::Patch { .. }));

        // All of the download comes before the unpacking.
        let stages = std::sync::Mutex::new(Vec::new());
        let from = Places {
            stores: sources,
            downloads: "https://127.0.0.1:1".into(),
            keys: keys.to_vec(),
        };
        let progress = |stage| stages.lock().unwrap().push(stage);
        let plan = get_into(&http, &from, "2.0.0", &install, &staging, &progress)
            .await
            .unwrap();
        assert_eq!(plan.steps.len(), 2);
        let stages = stages.into_inner().unwrap();
        let first = (stages.iter())
            .position(|s| matches!(s, Stage::Unpacking { .. }))
            .unwrap();
        let (downloading, unpacking) = stages.split_at(first);
        assert!((downloading.iter()).all(|s| matches!(s, Stage::Downloading { full: false, .. })));
        assert!((unpacking.iter()).all(|s| matches!(s, Stage::Unpacking { .. })));
        let done = |stage: &Stage| match stage {
            Stage::Downloading { done, .. } | Stage::Unpacking { done, .. } => *done,
            _ => unreachable!(),
        };
        assert!(downloading.is_sorted_by_key(done) && unpacking.is_sorted_by_key(done));
        assert_eq!(done(downloading.last().unwrap()), plan.total());

        assert_eq!(std::fs::read(staging.join("hermes.exe")).unwrap(), new);
        let extra = std::fs::read(staging.join("extra.dll")).unwrap();
        assert_eq!(extra, b"new in this version");
    }

    fn object_file(server: &hermes_server::testing::TestServer, bytes: &[u8]) -> PathBuf {
        let store = server.state.config().storage.data_dir.join("updates");
        store.join("objects").join(sha256_hex(bytes))
    }
}
