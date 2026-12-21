//! The key backup and device links (docs/e2ee.md): kept per account, only for its own sessions,
//! in order, and gone after a while.

use crate::common;

use common::{TestServer, start};
use hermes_server::config::RegistrationMode;
use serde_json::json;

const DEVICE_A: &str = "0123456789abcdef0123456789abcdef";
const DEVICE_B: &str = "fedcba9876543210fedcba9876543210";

async fn second_session(server: &TestServer, username: &str) -> String {
    server.login(username, "correct horse").await.ok()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_key_backup_is_kept_per_account_and_counts_up() {
    let server = start("key-backup", RegistrationMode::Open).await;
    server.owner().await;
    let (alice, _) = server.register("alice", None).await;
    let (bob, _) = server.register("bob", None).await;

    server
        .get("/users/@me/key-backup", Some(&alice))
        .await
        .err(404, "NOT_FOUND");
    let first = server
        .put(
            "/users/@me/key-backup",
            Some(&alice),
            json!({ "data": "c2VhbGVk" }),
        )
        .await
        .ok();
    assert_eq!(first["version"], 1);
    let second = server
        .put(
            "/users/@me/key-backup",
            Some(&alice),
            json!({ "data": "YWdhaW4=", "base_version": 1 }),
        )
        .await
        .ok();
    assert_eq!(second["version"], 2);
    // Made from an older one, from none, or by a client that does not say: refused, so no
    // device overwrites keys it has not seen.
    for base in [json!(1), json!(0), json!(null)] {
        server
            .put(
                "/users/@me/key-backup",
                Some(&alice),
                json!({ "data": "b2xk", "base_version": base }),
            )
            .await
            .err(409, "CONFLICT");
    }
    let kept = server.get("/users/@me/key-backup", Some(&alice)).await.ok();
    assert_eq!(
        (kept["version"].as_u64(), kept["data"].as_str()),
        (Some(2), Some("YWdhaW4="))
    );

    // Nobody else sees it.
    server
        .get("/users/@me/key-backup", Some(&bob))
        .await
        .err(404, "NOT_FOUND");
    // Not text a backup could be, or too large.
    server
        .put(
            "/users/@me/key-backup",
            Some(&alice),
            json!({ "data": "no spaces" }),
        )
        .await
        .err(400, "BAD_REQUEST");
    let huge = "A".repeat(hermes_proto::e2ee::MAX_KEY_BACKUP_CHARS + 1);
    server
        .put(
            "/users/@me/key-backup",
            Some(&alice),
            json!({ "data": huge }),
        )
        .await
        .err(400, "BAD_REQUEST");

    server
        .delete("/users/@me/key-backup", Some(&alice))
        .await
        .ok();
    server
        .get("/users/@me/key-backup", Some(&alice))
        .await
        .err(404, "NOT_FOUND");
}

#[tokio::test]
async fn a_device_link_goes_step_by_step_between_my_own_sessions() {
    let server = start("key-link", RegistrationMode::Open).await;
    server.owner().await;
    let (new_device, _) = server.register("alice", None).await;
    let old_device = second_session(&server, "alice").await;
    let (bob, _) = server.register("bob", None).await;
    let (mut old_ws, _) = server.identify(&old_device).await;

    let link = server
        .post(
            "/users/@me/key-links",
            Some(&new_device),
            json!({ "device": DEVICE_A, "commit": "Y29tbWl0" }),
        )
        .await
        .ok();
    let id = link["id"].as_str().unwrap().to_owned();
    let path = format!("/users/@me/key-links/{id}");
    // My other device hears of it.
    let heard = old_ws.recv_op("key_link_update").await;
    assert_eq!(heard["d"]["link"]["device"], DEVICE_A);

    // Someone else can neither see nor answer it.
    let theirs = server.get("/users/@me/key-links", Some(&bob)).await.ok();
    assert_eq!(theirs.as_array().unwrap().len(), 0);
    server
        .patch(
            &path,
            Some(&bob),
            json!({ "step": "answer", "device": DEVICE_B, "key": "b2xk" }),
        )
        .await
        .err(404, "NOT_FOUND");

    // Out of order: no reveal or keys before an answer.
    server
        .patch(
            &path,
            Some(&new_device),
            json!({ "step": "reveal", "key": "bmV3" }),
        )
        .await
        .err(400, "BAD_REQUEST");
    server
        .patch(
            &path,
            Some(&old_device),
            json!({ "step": "data", "data": "a2V5cw==" }),
        )
        .await
        .err(400, "BAD_REQUEST");

    server
        .patch(
            &path,
            Some(&old_device),
            json!({ "step": "answer", "device": DEVICE_B, "key": "b2xk" }),
        )
        .await
        .ok();
    // Answered once only: a second answer can't replace the first.
    server
        .patch(
            &path,
            Some(&old_device),
            json!({ "step": "answer", "device": DEVICE_B, "key": "b3RoZXI=" }),
        )
        .await
        .err(400, "BAD_REQUEST");
    server
        .patch(
            &path,
            Some(&new_device),
            json!({ "step": "reveal", "key": "bmV3" }),
        )
        .await
        .ok();
    let done = server
        .patch(
            &path,
            Some(&old_device),
            json!({ "step": "data", "data": "a2V5cw==" }),
        )
        .await
        .ok();
    assert_eq!(
        (
            done["answer"].as_str(),
            done["reveal"].as_str(),
            done["data"].as_str()
        ),
        (Some("b2xk"), Some("bmV3"), Some("a2V5cw=="))
    );
    let listed = server
        .get("/users/@me/key-links", Some(&new_device))
        .await
        .ok();
    assert_eq!(listed[0]["data"], "a2V5cw==");

    server.delete(&path, Some(&new_device)).await.ok();
    let listed = server
        .get("/users/@me/key-links", Some(&new_device))
        .await
        .ok();
    assert_eq!(listed.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn device_links_are_few_and_well_formed() {
    let server = start("key-link-limits", RegistrationMode::Open).await;
    server.owner().await;
    let (alice, _) = server.register("alice", None).await;
    server
        .post(
            "/users/@me/key-links",
            Some(&alice),
            json!({ "device": "not hex", "commit": "Y29tbWl0" }),
        )
        .await
        .err(400, "BAD_REQUEST");
    for _ in 0..3 {
        server
            .post(
                "/users/@me/key-links",
                Some(&alice),
                json!({ "device": DEVICE_A, "commit": "Y29tbWl0" }),
            )
            .await
            .ok();
    }
    server
        .post(
            "/users/@me/key-links",
            Some(&alice),
            json!({ "device": DEVICE_A, "commit": "Y29tbWl0" }),
        )
        .await
        .err(400, "BAD_REQUEST");
}
