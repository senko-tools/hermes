//! The update store: only signed releases get in, and only whole ones go live.

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use hermes_proto::updates::{Envelope, FileEntry, Latest, Manifest, Object};
use hermes_server::config::RegistrationMode;
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::common::{TestServer, start, start_with};

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn object(bytes: &[u8]) -> Object {
    let hash = Sha256::digest(bytes);
    Object {
        hash: hash.iter().map(|b| format!("{b:02x}")).collect(),
        size: bytes.len() as u64,
    }
}

/// A release of one file: its signed envelope, its manifest and the file.
fn release(key: &SigningKey, version: &str) -> (Value, Vec<u8>, Vec<u8>) {
    let file = format!("the app, {version}").into_bytes();
    let stored = object(&file);
    let manifest = Manifest {
        version: version.into(),
        files: vec![FileEntry {
            path: "hermes.exe".into(),
            size: 1,
            sha256: "00".repeat(32),
            full: format!("objects/{}", stored.hash),
            full_size: stored.size,
        }],
        patches: Vec::new(),
    };
    let manifest = serde_json::to_vec(&manifest).unwrap();
    let latest = Latest {
        version: version.into(),
        url: String::new(),
        manifests: [("windows".to_owned(), object(&manifest))].into(),
        notes: Vec::new(),
    };
    let signed = serde_json::to_string(&latest).unwrap();
    let signature = b64(&key.sign(signed.as_bytes()).to_bytes());
    let envelope = serde_json::to_value(Envelope { signed, signature }).unwrap();
    (envelope, manifest, file)
}

/// Outside `/api/v1`.
fn at(server: &TestServer, path: &str) -> String {
    format!("{}/updates{path}", server.base.trim_end_matches("/api/v1"))
}

async fn send(server: &TestServer, method: Method, path: &str, body: Vec<u8>) -> (u16, Value) {
    let res = server
        .client()
        .request(method, at(server, path))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn offer(server: &TestServer, envelope: &Value) -> (u16, Value) {
    let body = envelope.to_string().into_bytes();
    send(server, Method::POST, "/publish", body).await
}

async fn put(server: &TestServer, name: &Object, bytes: &[u8]) -> u16 {
    let path = format!("/objects/{}", name.hash);
    send(server, Method::PUT, &path, bytes.to_vec()).await.0
}

#[tokio::test]
async fn a_signed_release_goes_live_once_it_is_whole() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let public = b64(&key.verifying_key().to_bytes());
    let server = start_with("updates", RegistrationMode::Open, move |state| {
        let updates = &mut state.config_mut().updates;
        updates.enabled = true;
        updates.accept_uploads = true;
        updates.public_keys = vec![public];
    })
    .await;
    let get = async |path: String| {
        server
            .client()
            .get(at(&server, &path))
            .send()
            .await
            .unwrap()
    };
    assert_eq!(get("/latest.json".into()).await.status().as_u16(), 404);

    let (first, manifest, file) = release(&key, "1.0.0");
    let (named, stored) = (object(&manifest), object(&file));
    // Nothing is taken before a release names it.
    assert_eq!(put(&server, &named, &manifest).await, 404);
    // Another key, or a changed text.
    let (forged, ..) = release(&SigningKey::from_bytes(&[8; 32]), "9.0.0");
    assert_eq!(offer(&server, &forged).await.0, 403);
    let mut changed = first.clone();
    let text = changed["signed"]
        .as_str()
        .unwrap()
        .replace("1.0.0", "9.0.0");
    changed["signed"] = text.into();
    assert_eq!(offer(&server, &changed).await.0, 403);

    // The manifest first, then the file it names; other bytes are turned away.
    let (status, answer) = offer(&server, &first).await;
    assert_eq!((status, &answer["live"]), (200, &json!(false)));
    assert_eq!(answer["missing"], json!([named]));
    assert_eq!(put(&server, &stored, &file).await, 404);
    assert_eq!(put(&server, &named, &manifest).await, 204);
    let (_, answer) = offer(&server, &first).await;
    assert_eq!(answer["missing"], json!([stored]));
    let mut wrong = file.clone();
    wrong[0] ^= 1;
    assert_eq!(put(&server, &stored, &wrong).await, 400);
    wrong.push(0);
    assert_eq!(put(&server, &stored, &wrong).await, 400);
    assert_eq!(get("/latest.json".into()).await.status().as_u16(), 404);
    assert_eq!(put(&server, &stored, &file).await, 204);
    assert_eq!(offer(&server, &first).await.1["live"], true);
    let live: Value = get("/latest.json".into()).await.json().await.unwrap();
    assert_eq!(live, first);

    // Downloads can go on where they stopped.
    let path = at(&server, &format!("/objects/{}", stored.hash));
    let part = server
        .client()
        .get(path)
        .header("range", "bytes=4-")
        .send()
        .await
        .unwrap();
    assert_eq!(part.status().as_u16(), 206);
    assert_eq!(part.bytes().await.unwrap(), file[4..]);
    for path in ["/objects/..%2Flatest.json", "/objects/latest.json"] {
        assert_eq!(get(path.into()).await.status().as_u16(), 404, "{path}");
    }

    // Two releases later the first one's files are gone; it cannot come back either.
    for version in ["1.1.0", "1.2.0"] {
        let (envelope, manifest, file) = release(&key, version);
        for bytes in [manifest, file] {
            assert_eq!(offer(&server, &envelope).await.1["live"], false);
            assert_eq!(put(&server, &object(&bytes), &bytes).await, 204);
        }
        assert_eq!(offer(&server, &envelope).await.1["live"], true);
        let old = get(format!("/objects/{}", stored.hash)).await.status();
        assert_eq!(old.as_u16(), if version == "1.1.0" { 200 } else { 404 });
    }
    assert_eq!(offer(&server, &first).await.0, 409);
}

#[tokio::test]
async fn servers_host_no_updates_unless_told_to() {
    let server = start("no-updates", RegistrationMode::Open).await;
    let (envelope, ..) = release(&SigningKey::from_bytes(&[7; 32]), "1.0.0");
    assert_eq!(offer(&server, &envelope).await.0, 404);
    let latest = send(&server, Method::GET, "/latest.json", Vec::new()).await;
    assert_eq!(latest.0, 404);
}
