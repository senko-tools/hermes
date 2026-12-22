//! Deleted accounts wait out a grace period and can be restored (#87); instance owners are
//! protected and can delete accounts (#89).

use crate::common;

use common::{PASSWORD, TestServer, start, start_with};
use hermes_server::config::RegistrationMode;
use serde_json::{Value, json};

fn member_ids(server_members: &Value) -> Vec<String> {
    server_members
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["user"]["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn members(server: &TestServer, token: &str, space_id: &str) -> Vec<String> {
    member_ids(
        &server
            .get(&format!("/spaces/{space_id}/members"), Some(token))
            .await
            .ok(),
    )
}

async fn delete_me(server: &TestServer, token: &str, delete_messages: bool) {
    server
        .post(
            "/users/@me/delete",
            Some(token),
            json!({ "password": PASSWORD, "delete_messages": delete_messages }),
        )
        .await
        .ok();
}

async fn restore(server: &TestServer, username: &str) -> common::Res {
    server
        .post(
            "/auth/login",
            None,
            json!({
                "username": username,
                "password": PASSWORD,
                "device_name": "Laptop",
                "restore": true,
            }),
        )
        .await
}

fn admin_entry<'a>(users: &'a Value, id: &str) -> &'a Value {
    users
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn a_deleted_account_is_hidden_until_restored() {
    let server = start("deletion-restore", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    server
        .patch(
            "/users/@me",
            Some(&alice),
            json!({ "display_name": "Alice A." }),
        )
        .await
        .ok();

    delete_me(&server, &alice, false).await;
    server
        .get("/users/@me", Some(&alice))
        .await
        .err(401, "UNAUTHORIZED");
    assert!(
        !members(&server, &owner, &space_id)
            .await
            .contains(&alice_id)
    );
    server
        .post("/dms", Some(&owner), json!({ "recipient_ids": [alice_id] }))
        .await
        .err(403, "MISSING_PERMISSION");
    let users = server.get("/admin/users", Some(&owner)).await.ok();
    let entry = admin_entry(&users, &alice_id);
    assert_eq!(entry["display_name"], "Deactivated account");
    let deletes_at = entry["deletes_at"].as_i64().unwrap();

    // The handle stays taken: a new "alice" gets another tag.
    let other = server.register_raw("alice", None).await.ok();
    assert_ne!(other["user"]["discriminator"], entry["discriminator"]);
    let handle = format!("alice#{}", entry["discriminator"].as_str().unwrap());

    let refused = server.login(&handle, PASSWORD).await;
    refused.err(403, "ACCOUNT_PENDING_DELETION");
    assert_eq!(refused.body["error"]["deletes_at"], deletes_at);
    server
        .login(&handle, "wrong")
        .await
        .err(401, "INVALID_CREDENTIALS");

    let restored = restore(&server, &handle).await.ok();
    assert_eq!(restored["user"]["display_name"], "Alice A.");
    assert!(
        members(&server, &owner, &space_id)
            .await
            .contains(&alice_id)
    );
    let users = server.get("/admin/users", Some(&owner)).await.ok();
    assert!(admin_entry(&users, &alice_id).get("deletes_at").is_none());
    // Signing in is ordinary again.
    server.login(&handle, PASSWORD).await.ok();
}

#[tokio::test]
async fn a_restart_keeps_a_deleted_account_hidden() {
    let server = start("deletion-reload", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    delete_me(&server, &alice, false).await;
    // What the server builds its cache from at startup.
    let reloaded = hermes_server::state::load_from_db(&server.state.db)
        .await
        .unwrap();
    let space = reloaded.spaces.values().next().unwrap();
    assert!(!space.members.keys().any(|id| id.to_string() == alice_id));
    let cached = reloaded
        .users
        .values()
        .find(|u| u.user.id.to_string() == alice_id)
        .unwrap();
    assert_eq!(
        cached.user.display_name.as_deref(),
        Some("Deactivated account")
    );
}

#[tokio::test]
async fn the_grace_period_ends_in_a_purge() {
    let server = start("deletion-purge", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let general = server.channel_id(&space_id, "general");
    let sent = server.send_message(&alice, &general, "bye").await;
    delete_me(&server, &alice, true).await;

    let now = hermes_server::time::now_ms();
    // Not yet: the message is still there.
    hermes_server::maintenance::run(&server.state, now)
        .await
        .unwrap();
    let path = format!(
        "/channels/{general}/messages/{}",
        sent["id"].as_str().unwrap()
    );
    assert_eq!(server.get(&path, Some(&owner)).await.ok()["content"], "bye");

    server
        .sql(&format!(
            "UPDATE users SET deletion_requested_at = 0 WHERE id = {alice_id}"
        ))
        .await;
    hermes_server::maintenance::run(&server.state, now)
        .await
        .unwrap();
    server
        .login("alice", PASSWORD)
        .await
        .err(401, "INVALID_CREDENTIALS");
    let users = server.get("/admin/users", Some(&owner)).await.ok();
    let entry = admin_entry(&users, &alice_id);
    assert!(entry["username"].as_str().unwrap().starts_with("deleted-"));
    assert!(entry.get("deletes_at").is_none());
    let history = server
        .get(&format!("/channels/{general}/messages"), Some(&owner))
        .await
        .ok();
    let gone = history
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == sent["id"])
        .unwrap();
    assert_eq!(gone["content"], "");
}

#[tokio::test]
async fn owners_are_protected_from_the_api() {
    let server = start("deletion-owner", RegistrationMode::Open).await;
    let (owner, owner_id, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let (_, bob_id) = server.member(&owner, &space_id, "bob").await;

    let me = server.get("/users/@me", Some(&owner)).await.ok();
    assert_eq!(me["instance_owner"], true);
    assert_eq!(me["instance_admin"], true);

    // An admin who is not an owner can neither touch an owner nor delete accounts.
    server
        .patch(
            &format!("/admin/users/{alice_id}"),
            Some(&owner),
            json!({ "instance_admin": true }),
        )
        .await
        .ok();
    for change in [
        json!({ "disabled": true }),
        json!({ "instance_admin": false }),
    ] {
        server
            .patch(&format!("/admin/users/{owner_id}"), Some(&alice), change)
            .await
            .err(403, "MISSING_PERMISSION");
    }
    server
        .delete(&format!("/admin/users/{bob_id}"), Some(&alice))
        .await
        .err(403, "MISSING_PERMISSION");

    // Not even another owner (made the way the user commands do it).
    server
        .sql(&format!(
            "UPDATE users SET instance_owner = 1 WHERE id = {alice_id}"
        ))
        .await;
    hermes_server::users::refresh(&server.state).await.unwrap();
    let users = server.get("/admin/users", Some(&owner)).await.ok();
    assert_eq!(admin_entry(&users, &alice_id)["instance_owner"], true);
    server
        .patch(
            &format!("/admin/users/{owner_id}"),
            Some(&alice),
            json!({ "disabled": true }),
        )
        .await
        .err(403, "MISSING_PERMISSION");
    server
        .delete(&format!("/admin/users/{owner_id}"), Some(&alice))
        .await
        .err(403, "MISSING_PERMISSION");
    server
        .delete(&format!("/admin/users/{owner_id}"), Some(&owner))
        .await
        .err(400, "BAD_REQUEST");
}

#[tokio::test]
async fn owners_delete_accounts() {
    let server = start_with("deletion-by-owner", RegistrationMode::Open, |state| {
        state.config_mut().accounts.delete_messages_on_removal = true;
    })
    .await;
    let (owner, _, space_id) = server.owner().await;
    let (bob, bob_id) = server.member(&owner, &space_id, "bob").await;
    let (carol, carol_id) = server.member(&owner, &space_id, "carol").await;
    let general = server.channel_id(&space_id, "general");
    let sent = server.send_message(&carol, &general, "spam").await;

    // With the grace period: bob can still come back.
    server
        .delete(&format!("/admin/users/{bob_id}"), Some(&owner))
        .await
        .ok();
    server
        .get("/users/@me", Some(&bob))
        .await
        .err(401, "UNAUTHORIZED");
    server
        .login("bob", PASSWORD)
        .await
        .err(403, "ACCOUNT_PENDING_DELETION");

    // At once, and the config says messages go too.
    server
        .delete(&format!("/admin/users/{carol_id}?now=true"), Some(&owner))
        .await
        .ok();
    server
        .login("carol", PASSWORD)
        .await
        .err(401, "INVALID_CREDENTIALS");
    let path = format!(
        "/channels/{general}/messages/{}",
        sent["id"].as_str().unwrap()
    );
    let gone = server.get(&path, Some(&owner)).await;
    assert!(
        gone.status.as_u16() == 404 || gone.body["content"] == "",
        "{}",
        gone.body
    );
    server
        .delete(&format!("/admin/users/{carol_id}"), Some(&owner))
        .await
        .err(400, "BAD_REQUEST");

    let log = server.get("/admin/log", Some(&owner)).await.ok();
    let deletes = log
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "user_delete")
        .count();
    assert_eq!(deletes, 2, "{log}");
}
