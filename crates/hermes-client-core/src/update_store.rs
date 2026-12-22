//! Putting releases into update stores (`hermes_proto::updates`), for `make-update`. The server
//! takes a release because it is signed, so whoever publishes or copies one needs no account.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use hermes_proto::updates::{
    Envelope, LATEST, Latest, Manifest, Notes, OBJECTS, Object, Published, Version,
};

use crate::updater::{MANIFEST, MANIFEST_LINUX, sha256_hex};

/// How many releases' notes the store tells: for those who skipped some.
const NOTES: usize = 20;

/// A release ready for a store.
pub struct Release {
    envelope: Envelope,
    /// Its files, by hash.
    objects: HashMap<String, Vec<u8>>,
}

/// The release `make-update build` left in `dir` (for one system or both), as a store has it.
pub fn release(
    dir: &Path,
    version: &str,
    url: &str,
    changelog: &str,
    key: &SigningKey,
) -> Result<Release, String> {
    let mut objects = HashMap::new();
    let mut keep = |bytes: Vec<u8>| {
        let object = Object {
            hash: sha256_hex(&bytes),
            size: bytes.len() as u64,
        };
        objects.insert(object.hash.clone(), bytes);
        object
    };
    let mut manifests = std::collections::BTreeMap::new();
    for (system, name) in [("windows", MANIFEST), ("linux", MANIFEST_LINUX)] {
        let Ok(json) = std::fs::read(dir.join(name)) else {
            continue;
        };
        let mut manifest: Manifest =
            serde_json::from_slice(&json).map_err(|e| format!("{name}: {e}"))?;
        if manifest.version != version {
            return Err(format!("{name} is of {}, not {version}", manifest.version));
        }
        let files = manifest.files.iter_mut().map(|f| &mut f.full);
        let patches = manifest.patches.iter_mut().map(|p| &mut p.asset);
        for asset in files.chain(patches) {
            let bytes = std::fs::read(dir.join(&*asset)).map_err(|e| format!("{asset}: {e}"))?;
            *asset = format!("{OBJECTS}{}", keep(bytes).hash);
        }
        let json = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
        manifests.insert(system.to_owned(), keep(json));
    }
    if manifests.is_empty() {
        return Err(format!("no update manifest in {}", dir.display()));
    }
    let latest = Latest {
        version: version.to_owned(),
        url: url.to_owned(),
        manifests,
        notes: notes(changelog),
    };
    let signed = serde_json::to_string(&latest).map_err(|e| e.to_string())?;
    let signature =
        base64::engine::general_purpose::STANDARD.encode(key.sign(signed.as_bytes()).to_bytes());
    Ok(Release {
        envelope: Envelope { signed, signature },
        objects,
    })
}

/// The newest releases' sections of the changelog.
fn notes(changelog: &str) -> Vec<Notes> {
    changelog
        .lines()
        .filter_map(|line| line.strip_prefix("## "))
        .map(str::trim)
        .filter(|version| Version::parse(version).is_some())
        .filter_map(|version| {
            Some(Notes {
                version: version.to_owned(),
                text: crate::update::changelog_section(changelog, version)?,
            })
        })
        .take(NOTES)
        .collect()
}

/// Uploads `release` to the store at `to` (`https://chat.example.org/updates`), as far as it is
/// not there, and puts it live.
pub async fn publish(http: &reqwest::Client, release: &Release, to: &str) -> Result<(), String> {
    put_live(http, &release.envelope, to, async |hash| {
        (release.objects.get(hash).cloned()).ok_or_else(|| format!("{hash} is not in this release"))
    })
    .await
}

/// Copies the newest release of the store `from` into the store `to`.
pub async fn copy(http: &reqwest::Client, from: &str, to: &str) -> Result<(), String> {
    let envelope = get(http, &format!("{from}/{LATEST}")).await?;
    let envelope: Envelope = serde_json::from_slice(&envelope).map_err(|e| e.to_string())?;
    put_live(http, &envelope, to, async |hash| {
        get(http, &format!("{from}/{OBJECTS}{hash}")).await
    })
    .await
}

async fn put_live(
    http: &reqwest::Client,
    envelope: &Envelope,
    to: &str,
    object: impl AsyncFn(&str) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let offer = serde_json::to_vec(envelope).map_err(|e| e.to_string())?;
    let mut sent = HashSet::new();
    loop {
        let request = http
            .post(format!("{to}/publish"))
            .header("content-type", "application/json")
            .body(offer.clone());
        let answer: Published =
            serde_json::from_slice(&send(request).await?).map_err(|e| e.to_string())?;
        if answer.live {
            return Ok(());
        }
        if answer.missing.is_empty() {
            return Err("the server neither takes the release nor says what is missing".into());
        }
        for missing in answer.missing {
            if !sent.insert(missing.hash.clone()) {
                return Err(format!("the server lost {}", missing.hash));
            }
            let bytes = object(&missing.hash).await?;
            let address = format!("{to}/{OBJECTS}{}", missing.hash);
            send(http.put(address).body(bytes)).await?;
            tracing::info!("{} ({} bytes) is there", missing.hash, missing.size);
        }
    }
}

async fn get(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    send(http.get(url)).await
}

/// Sends a request, again when the server asks for a moment.
async fn send(request: reqwest::RequestBuilder) -> Result<Vec<u8>, String> {
    for _ in 0..30 {
        let request = request
            .try_clone()
            .ok_or("the request cannot be repeated")?;
        let res = request.send().await.map_err(|e| e.to_string())?;
        let status = res.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let url = res.url().clone();
        let bytes = res.bytes().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let why = String::from_utf8_lossy(&bytes);
            return Err(format!("{url} answered {status}: {why}"));
        }
        return Ok(bytes.into());
    }
    Err("the server is too busy".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_of_released_versions() {
        let changelog = "# Changelog\n\n## Unreleased\n- soon\n\n## 1.1.0\n- b\n\n## 1.0.0\n- a\n";
        let versions: Vec<_> = notes(changelog).into_iter().map(|n| n.version).collect();
        assert_eq!(versions, ["1.1.0", "1.0.0"]);
        assert_eq!(notes(changelog)[0].text, "- b");
    }
}
