//! What people must not get to see, and what has to stay as a moderator left it.

use crate::common;
use common::bits;

use common::{TestServer, start, start_with};
use hermes_proto::id::Id;
use hermes_proto::permissions::Permissions;
use hermes_server::config::RegistrationMode;
use hermes_server::state::{Cache, load_from_db};
use serde_json::{Value, json};

fn listed(list: &Value, id: &str) -> bool {
    let id = json!(id);
    let of = |c: &Value| c["id"] == id || c["user_id"] == id;
    list.as_array().unwrap().iter().any(of)
}

/// The next event of this name, whatever comes before it.
async fn event(ws: &mut common::Ws, name: &str) -> Value {
    loop {
        let event = ws.next_event().await;
        if event["op"] == name {
            return event["d"].clone();
        }
    }
}

async fn purge(server: &TestServer, user: &str) {
    let sql = format!("UPDATE users SET deletion_requested_at = 0 WHERE id = {user}");
    server.sql(&sql).await;
    let now = hermes_server::time::now_ms();
    hermes_server::maintenance::run(&server.state, now)
        .await
        .unwrap();
}

/// The channels as they are, and as a restart would read them.
async fn matches_a_restart(server: &TestServer) {
    let reloaded: Cache = load_from_db(&server.state.db).await.unwrap();
    let now = server.state.cache();
    assert_eq!(now.channels, reloaded.channels);
    for &space in now.spaces.keys() {
        let ids = |cache: &Cache| {
            let mut ids: Vec<Id> = cache.space_channels(space).map(|c| c.id).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&now), ids(&reloaded));
    }
    for &user in now.users.keys() {
        let ids = |cache: &Cache| {
            let mut ids: Vec<Id> = cache.dm_ids(user).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&now), ids(&reloaded));
    }
}

#[tokio::test]
async fn a_private_channel_is_never_public() {
    let server = start("privacy-create", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let (bob, _) = server.member(&owner, &space, "bob").await;
    let rights = Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES;
    let role = server.role(&owner, &space, "keepers", rights.bits()).await;
    server.assign(&owner, &space, &alice_id, &[&role]).await;
    let (mut ws, _) = server.identify(&bob).await;

    let path = format!("/spaces/{space}/channels");
    let view = bits(Permissions::VIEW_CHANNEL);
    let hidden = json!({ "role_id": space, "allow": "0", "deny": view });
    let make = |name: &str, overrides: Value| json!({ "kind": "text", "name": name, "overrides": overrides });
    // One nobody but the owner would see: not what someone meant.
    let locked = server.post(&path, Some(&alice), make("oops", json!([hidden])));
    locked.await.err(400, "BAD_REQUEST");
    let mine = json!({ "role_id": role, "allow": view, "deny": "0" });
    let made = server.post(&path, Some(&alice), make("den", json!([hidden, mine])));
    let den = made.await.ok()["id"].as_str().unwrap().to_owned();
    let open = server.post(&path, Some(&owner), make("open", json!([])));
    let open = open.await.ok();
    // Bob hears of the open one and never of the other.
    let heard = event(&mut ws, "channel_create").await;
    assert_eq!(heard["id"], open["id"]);
    server
        .get(&format!("/channels/{den}/messages"), Some(&bob))
        .await
        .err(404, "NOT_FOUND");
    // Without the right to change rights, none are given.
    let only = Permissions::MANAGE_CHANNELS.bits();
    let role = format!("/spaces/{space}/roles/{role}");
    let change = json!({ "permissions": only.to_string() });
    server.patch(&role, Some(&owner), change).await.ok();
    let refused = server.post(&path, Some(&alice), make("no", json!([mine])));
    refused.await.err(403, "MISSING_PERMISSION");
    matches_a_restart(&server).await;
}

#[tokio::test]
async fn who_sits_in_a_hidden_voice_channel_stays_hidden() {
    let server = start("privacy-voice", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let (alice, _) = server.member(&owner, &space, "alice").await;
    let voice = server.channel_id(&space, "General");
    let rule = format!("/channels/{voice}/overrides/{space}");
    let deny = json!({ "allow": "0", "deny": bits(Permissions::VIEW_CHANNEL) });
    server.put(&rule, Some(&owner), deny).await.ok();
    let (_talking, _) = server.voice_join(&owner, &voice).await;

    let (mut ws, ready) = server.identify(&alice).await;
    assert!(!listed(&ready["spaces"][0]["voice_states"], &owner_id));
    let (_ws, ready) = server.identify(&owner).await;
    assert!(listed(&ready["spaces"][0]["voice_states"], &owner_id));
    // Shown the channel, Alice sees who is there.
    server.delete(&rule, Some(&owner)).await.ok();
    event(&mut ws, "channel_create").await;
    let there = event(&mut ws, "voice_state_update").await;
    assert_eq!(there["user_id"], json!(owner_id));
}

#[tokio::test]
async fn a_moderators_mute_outlasts_leaving() {
    let server = start("privacy-mute", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let voice = server.channel_id(&space, "General");
    let (first, _) = server.voice_join(&alice, &voice).await;
    let state = format!("/spaces/{space}/voice-states/{alice_id}");
    let mute = |on: bool| json!({ "server_mute": on });
    server.patch(&state, Some(&owner), mute(true)).await.ok();
    drop(first);

    let (mut again, _) = server.voice_join(&alice, &voice).await;
    let told = again.recv_op("server_state").await;
    assert_eq!(told["d"]["server_mute"], true);
    let muted = |cache: &Cache| {
        let space = &cache.spaces[&space.parse::<Id>().unwrap()];
        space.members[&alice_id.parse::<Id>().unwrap()].voice_mute
    };
    assert!(muted(&load_from_db(&server.state.db).await.unwrap()));
    server.patch(&state, Some(&owner), mute(false)).await.ok();
    assert!(!muted(&load_from_db(&server.state.db).await.unwrap()));
    assert!(!muted(&server.state.cache()));
}

#[tokio::test]
async fn reports_are_for_those_who_can_read_there() {
    let server = start("privacy-reports", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let (bob, _) = server.member(&owner, &space, "bob").await;
    let manage = Permissions::MANAGE_MESSAGES.bits();
    let role = server.role(&owner, &space, "moderators", manage).await;
    server.assign(&owner, &space, &alice_id, &[&role]).await;
    let general = server.channel_id(&space, "general");
    let message = server.send_message(&owner, &general, "secret plans").await;
    let path = format!(
        "/channels/{general}/messages/{}/report",
        message["id"].as_str().unwrap()
    );
    let why = json!({ "reason": "hm" });
    server.post(&path, Some(&bob), why).await.ok();

    let reports = format!("/spaces/{space}/reports");
    let seen = server.get(&reports, Some(&alice)).await.ok();
    let one = format!("{reports}/{}", seen[0]["id"].as_str().unwrap());
    let rule = format!("/channels/{general}/overrides/{space}");
    let deny = json!({ "allow": "0", "deny": bits(Permissions::VIEW_CHANNEL) });
    server.put(&rule, Some(&owner), deny).await.ok();
    assert_eq!(server.get(&reports, Some(&alice)).await.ok(), json!([]));
    let refused = server.delete(&one, Some(&alice)).await;
    refused.err(404, "NOT_FOUND");
    let all = server.get(&reports, Some(&owner)).await.ok();
    assert_eq!(all.as_array().unwrap().len(), 1);
    server.delete(&one, Some(&owner)).await.ok();
}

#[tokio::test]
async fn a_deleted_person_leaves_nothing_about_themselves() {
    let server = start("privacy-purge", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let (_, bob_id) = server.member(&owner, &space, "bob").await;
    let about = json!({ "bio": "I live at the lake" });
    server.patch("/users/@me", Some(&alice), about).await.ok();
    let with = json!({ "recipient_ids": [owner_id, bob_id] });
    let group = server.post("/dms", Some(&alice), with).await.ok();
    let group = group["id"].as_str().unwrap().to_owned();

    purge(&server, &alice_id).await;
    let bio: String = sqlx::query_scalar("SELECT bio FROM users WHERE id = ?")
        .bind(alice_id.parse::<i64>().unwrap())
        .fetch_one(&server.state.db.read)
        .await
        .unwrap();
    assert_eq!(bio, "");
    // The group goes on, with someone who can still look after it.
    let dms = server.get("/dms", Some(&owner)).await.ok();
    let kept = dms.as_array().unwrap().iter().find(|d| d["id"] == group);
    let kept = kept.expect("the group is still there");
    assert!(kept["owner_id"] == owner_id || kept["owner_id"] == bob_id);
    assert!(!listed(&kept["recipients"], &alice_id));
    matches_a_restart(&server).await;
}

/// Deleting the last message while someone writes the next must not hide the new one.
#[tokio::test]
async fn a_message_written_during_a_delete_stays_the_last() {
    let server = start("privacy-last", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    for n in 0..15 {
        let old = server.send_message(&owner, &general, "old").await;
        let path = format!(
            "/channels/{general}/messages/{}",
            old["id"].as_str().unwrap()
        );
        let new = format!("new {n}");
        let (gone, new) = tokio::join!(
            server.delete(&path, Some(&owner)),
            server.send_message(&owner, &general, &new)
        );
        gone.ok();
        let cache = server.state.cache();
        let last = cache.channels[&general.parse::<Id>().unwrap()]
            .channel
            .last_message_id;
        assert_eq!(json!(last), new["id"]);
    }
}

#[tokio::test]
async fn threads_count_right_after_old_messages_go() {
    let server = start_with("privacy-threads", RegistrationMode::Open, |state| {
        state.config_mut().privacy.message_retention_days = 30;
    })
    .await;
    let (owner, _, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    let root = server.send_message(&owner, &general, "root").await;
    let root = root["id"].as_str().unwrap().to_owned();
    let open = format!("/channels/{general}/messages/{root}/thread");
    server.post(&open, Some(&owner), json!({})).await.ok();
    let old = server.send_message(&owner, &root, "old").await;
    server.send_message(&owner, &root, "new").await;
    let old = old["id"].as_str().unwrap();
    // An ID says when it was written: this one is from 2015 now.
    let sql = format!("UPDATE messages SET id = 1000 WHERE id = {old}");
    server.sql("DELETE FROM message_nonces").await;
    server.sql(&sql).await;
    let now = hermes_server::time::now_ms();
    hermes_server::maintenance::run(&server.state, now)
        .await
        .unwrap();
    let count = |cache: &Cache| cache.channels[&root.parse::<Id>().unwrap()].messages;
    assert_eq!(count(&server.state.cache()), 1);
}

/// What someone read in a server they left is forgotten, and nobody else's.
#[tokio::test]
async fn read_marks_go_with_the_member() {
    let server = start("privacy-reads", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let general = server.channel_id(&space, "general");
    server.send_message(&owner, &general, "hi").await;
    server.send_message(&alice, &general, "hello").await;
    let count = async || -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM read_states")
            .fetch_one(&server.state.db.read)
            .await
            .unwrap()
    };
    let before = count().await;
    let sql = format!("DELETE FROM space_members WHERE user_id = {alice_id}");
    server.sql(&sql).await;
    let now = hermes_server::time::now_ms();
    hermes_server::maintenance::run(&server.state, now)
        .await
        .unwrap();
    assert_eq!(count().await, before - 1);
}
