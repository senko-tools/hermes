//! App updates: what a release consists of, and the store servers keep it in.
//!
//! A store is one signed file, `latest.json` (an [`Envelope`] around a [`Latest`]), and
//! `objects/<SHA-256>`: everything else, under the hash of its own bytes. `latest.json` names the
//! manifests, a manifest names the files and patches, so the one signature covers all of it.
//! Whoever hosts a store can hold an update back, but never change one.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Where a store is on a server.
pub const PATH: &str = "/updates";
pub const LATEST: &str = "latest.json";
/// Before the hash in a store's asset names.
pub const OBJECTS: &str = "objects/";

/// One file of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the app's folder, with `/`.
    pub path: String,
    pub size: u64,
    /// SHA-256, lower-case hex.
    pub sha256: String,
    /// The release asset holding the whole file, zstd-compressed, and its size.
    pub full: String,
    pub full_size: u64,
}

/// A patch that makes `path` from the file whose SHA-256 is `from`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchEntry {
    pub path: String,
    pub from: String,
    pub asset: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Without the `v`.
    pub version: String,
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub patches: Vec<PatchEntry>,
}

impl Manifest {
    /// What a store has to have for this manifest; `None` if it is not one for a store.
    pub fn objects(&self) -> Option<Vec<Object>> {
        let files = self.files.iter().map(|f| (&f.full, f.full_size));
        let patches = self.patches.iter().map(|p| (&p.asset, p.size));
        files
            .chain(patches)
            .map(|(asset, size)| {
                let hash = asset.strip_prefix(OBJECTS).filter(|h| is_hash(h))?;
                Some(Object {
                    hash: hash.to_owned(),
                    size,
                })
            })
            .collect()
    }
}

/// Something in a store, by the SHA-256 of its bytes (lower-case hex).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Object {
    pub hash: String,
    pub size: u64,
}

/// Whether `text` can be an object's name: nothing else ever reaches the file system.
pub fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The newest release, as signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    /// Without the `v`.
    pub version: String,
    /// The release's page.
    pub url: String,
    /// The [`Manifest`] for each system (`windows`, `linux`).
    pub manifests: BTreeMap<String, Object>,
    /// The latest releases' notes, newest first.
    #[serde(default)]
    pub notes: Vec<Notes>,
}

/// What changed in a release, as CHANGELOG.md has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notes {
    pub version: String,
    pub text: String,
}

/// `latest.json`: the text that was signed and its Ed25519 signature (base64), in one file so
/// they always belong together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub signed: String,
    pub signature: String,
}

impl Envelope {
    /// What was signed, once `check` finds that the signature (base64) fits the bytes.
    pub fn open(&self, check: impl FnOnce(&[u8], &str) -> bool) -> Result<Latest, String> {
        if !check(self.signed.as_bytes(), &self.signature) {
            return Err("not signed with a release key this trusts".into());
        }
        let latest: Latest =
            serde_json::from_str(&self.signed).map_err(|e| format!("broken: {e}"))?;
        if Version::parse(&latest.version).is_none() {
            return Err(format!("{:?} is not a version", latest.version));
        }
        if !latest.manifests.values().all(|m| is_hash(&m.hash)) {
            return Err("names a manifest by something else than its hash".into());
        }
        Ok(latest)
    }
}

/// The answer to `POST /updates/publish`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    /// Everything is there, and clients get this release now.
    pub live: bool,
    /// What to `PUT /updates/objects/<hash>` before asking again. The files a manifest names
    /// come up once the manifest is there.
    #[serde(default)]
    pub missing: Vec<Object>,
}

/// `major.minor.patch` and an optional pre-release part (`1.0.0-alpha.6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub numbers: [u64; 3],
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim().trim_start_matches('v');
        // Build metadata (`+…`) plays no part in the order.
        let text = text.split_once('+').map_or(text, |(version, _)| version);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_owned())),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let numbers = [parts.next()??, parts.next()??, parts.next()??];
        if parts.next().is_some() {
            return None;
        }
        Some(Version { numbers, pre })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    /// Semver order: numbers first; a pre-release is older than its release; pre-release parts
    /// compare numerically when both are numbers, and a number comes before a word.
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => {
                    let (mut a, mut b) = (a.split('.'), b.split('.'));
                    loop {
                        match (a.next(), b.next()) {
                            (None, None) => return Ordering::Equal,
                            (None, Some(_)) => return Ordering::Less,
                            (Some(_), None) => return Ordering::Greater,
                            (Some(x), Some(y)) => {
                                let o = match (x.parse::<u64>(), y.parse::<u64>()) {
                                    (Ok(x), Ok(y)) => x.cmp(&y),
                                    (Ok(_), Err(_)) => Ordering::Less,
                                    (Err(_), Ok(_)) => Ordering::Greater,
                                    (Err(_), Err(_)) => x.cmp(y),
                                };
                                if o != Ordering::Equal {
                                    return o;
                                }
                            }
                        }
                    }
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hashes_name_objects() {
        let hash = "0f".repeat(32);
        assert!(is_hash(&hash));
        for bad in ["", "../../etc/passwd", &hash.to_uppercase(), &hash[1..]] {
            assert!(!is_hash(bad), "{bad}");
        }
        let mut manifest = Manifest {
            version: "1.0.0".into(),
            files: vec![FileEntry {
                path: "hermes.exe".into(),
                size: 9,
                sha256: "aa".repeat(32),
                full: format!("{OBJECTS}{hash}"),
                full_size: 5,
            }],
            patches: Vec::new(),
        };
        assert_eq!(manifest.objects(), Some(vec![Object { hash, size: 5 }]));
        manifest.files[0].full = "hermes.exe.zst".into();
        assert_eq!(manifest.objects(), None);
    }

    #[test]
    fn an_envelope_opens_only_when_signed_and_sound() {
        let envelope = |version: &str| Envelope {
            signed: format!(r#"{{"version":"{version}","url":"","manifests":{{}}}}"#),
            signature: "ok".into(),
        };
        let check = |_: &[u8], signature: &str| signature == "ok";
        assert_eq!(envelope("1.2.3").open(check).unwrap().version, "1.2.3");
        assert!(envelope("new").open(check).is_err());
        assert!(envelope("1.2.3").open(|_, _| false).is_err());
    }
}
