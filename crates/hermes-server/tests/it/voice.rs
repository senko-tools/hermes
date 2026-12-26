//! Voice (PLAN.md sections 10, 12 and 19): `/voice/join` tokens, QUIC auth, the control stream,
//! forwarding rules, voice states, moderation, user limits, DM calls and ringing.

use crate::common;
use common::bits;

use std::time::Duration;

use common::voice::VoiceClient;
use common::{start, start_with};
use hermes_proto::permissions::Permissions;
use hermes_server::config::RegistrationMode;
use serde_json::json;

/// Going into a server's voice channel counts as being online even while invisible; a DM call
/// does not.
#[tokio::test]
async fn joining_voice_in_a_server_updates_last_online() {
    let server = start("voice-last-online", RegistrationMode::Open).await;
    let (owner, owner_id, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let general = server.channel_id(&space_id, "General");
    let (mut ws, _) = server.identify(&alice).await;
    ws.send(json!({ "op": "presence_update", "d": { "status": "invisible" } }))
        .await;
    let seen = || server.last_online(&owner, &alice_id);
    let dm = server
        .post("/dms", Some(&alice), json!({ "recipient_ids": [owner_id] }))
        .await
        .ok();
    server
        .post(
            "/voice/join",
            Some(&alice),
            json!({ "channel_id": dm["id"] }),
        )
        .await
        .ok();
    assert!(seen().await.is_null(), "a DM call does not count");
    server.voice_token(&alice, &general).await;
    assert!(seen().await.is_i64(), "a server's voice channel does");
}

/// `GET /admin/health` (#103): instance admins only, and the numbers match what runs.
#[tokio::test]
async fn admins_see_the_server_health() {
    let server = start("voice-health", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let general = server.channel_id(&space_id, "General");
    server
        .get("/admin/health", Some(&alice))
        .await
        .err(403, "MISSING_PERMISSION");
    server
        .get("/admin/checks", Some(&alice))
        .await
        .err(403, "MISSING_PERMISSION");
    let checks = server.get("/admin/checks", Some(&owner)).await.ok();
    let about = |what: &str| {
        let mut found = checks.as_array().unwrap().iter();
        found.find(|c| c["about"] == what).cloned()
    };
    assert_eq!(about("Backup").unwrap()["level"], "advice", "{checks}");
    assert!(about("Registration").is_some(), "{checks}");
    server
        .get("/admin/health", None)
        .await
        .err(401, "UNAUTHORIZED");

    let (_ws, _) = server.identify(&owner).await;
    let (_alice_ws, _) = server.identify(&alice).await;
    let (_o, _) = server.voice_join(&owner, &general).await;
    let (a, _) = server.voice_join(&alice, &general).await;
    a.send_audio(1);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let health = server.get("/admin/health", Some(&owner)).await.ok();
    let gateway = &health["gateway"];
    assert_eq!(gateway["sessions"], 2, "{health}");
    assert_eq!(gateway["connections"], 2, "{health}");
    assert_eq!(gateway["queue_capacity"], 1024, "{health}");
    assert!(
        gateway["ready_bytes_last"].as_u64().unwrap() > 100,
        "{health}"
    );
    assert!(
        gateway["ready_bytes_max"].as_u64() >= gateway["ready_bytes_last"].as_u64(),
        "{health}"
    );
    let voice = &health["voice"];
    assert_eq!(voice["connections"], 2, "{health}");
    assert_eq!(voice["rooms"], 1, "{health}");
    assert_eq!(voice["members"], 2, "{health}");
    assert_eq!(voice["shares"], 0, "{health}");
    let lock = &voice["lock"];
    assert!(lock["samples"].as_u64().unwrap() >= 4, "{health}");
    assert!(lock["hold_max_ns"].as_u64().unwrap() > 0, "{health}");
    assert!(
        lock["wait_p50_ns"].as_u64() <= lock["wait_max_ns"].as_u64(),
        "{health}"
    );
    assert!(
        lock["hold_max_ns"].as_u64().unwrap() < 5_000_000_000,
        "{health}"
    );
    assert!(
        health["storage"]["database_bytes"].as_u64().unwrap() > 0,
        "{health}"
    );
    assert_eq!(
        health["storage"]["attachment_bytes"].as_u64(),
        Some(server.state.files.used()),
        "{health}"
    );
    assert!(health["uptime_secs"].as_u64().unwrap() < 600, "{health}");
}

#[tokio::test]
async fn join_checks_permissions_and_returns_the_endpoint() {
    let server = start("voice-join", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (stranger, _) = server.register("stranger", None).await;
    let general = server.channel_id(&space_id, "General");
    let text = server.channel_id(&space_id, "general");
    let (_ws, ready) = server.identify(&owner).await;

    let join = server.voice_token(&owner, &general).await;
    assert!(join["token"].as_str().unwrap().starts_with("hms_"));
    assert_eq!(join["expires_in_secs"], 30);
    assert_eq!(join["quic"]["host"], "127.0.0.1");
    assert_eq!(
        join["quic"]["port"].as_u64().unwrap(),
        server.state.voice.endpoint().unwrap().port as u64
    );
    assert_eq!(join["quic"]["cert_sha256"], ready["voice"]["cert_sha256"]);
    assert_eq!(ready["voice"]["enabled"], true);
    assert_eq!(ready["voice"]["quic_port"], join["quic"]["port"]);
    let fp = join["quic"]["cert_sha256"].as_str().unwrap();
    assert_eq!(fp.len(), 32 * 3 - 1);

    server
        .post("/voice/join", Some(&owner), json!({ "channel_id": text }))
        .await
        .err(400, "BAD_REQUEST");
    server
        .post(
            "/voice/join",
            Some(&stranger),
            json!({ "channel_id": general }),
        )
        .await
        .err(404, "NOT_FOUND");

    // Without CONNECT.
    server
        .put(
            &format!("/channels/{general}/overrides/{space_id}"),
            Some(&owner),
            json!({ "allow": "0", "deny": bits(Permissions::CONNECT) }),
        )
        .await
        .ok();
    server
        .post(
            "/voice/join",
            Some(&alice),
            json!({ "channel_id": general }),
        )
        .await
        .err(403, "MISSING_PERMISSION");
}

#[tokio::test]
async fn voice_can_be_disabled() {
    let server = start_with("voice-disabled", RegistrationMode::Open, |state| {
        state.config_mut().voice.enabled = false;
    })
    .await;
    let (owner, _, space_id) = server.owner().await;
    let general = server.channel_id(&space_id, "General");
    server
        .post(
            "/voice/join",
            Some(&owner),
            json!({ "channel_id": general }),
        )
        .await
        .err(403, "VOICE_DISABLED");
    let (_ws, ready) = server.identify(&owner).await;
    assert_eq!(
        ready["voice"],
        json!({ "enabled": false, "quic_port": null, "cert_sha256": null })
    );
}

#[tokio::test]
async fn quic_auth_with_valid_reused_and_expired_tokens() {
    let server = start_with("voice-auth", RegistrationMode::Open, |state| {
        state.voice.set_token_lifetime(Duration::from_millis(300));
    })
    .await;
    let (owner, owner_id, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let general = server.channel_id(&space_id, "General");
    let (mut aws, _) = server.identify(&alice).await;

    let join = server.voice_token(&owner, &general).await;
    let mut client = VoiceClient::connect(&join).await;
    client
        .send(json!({ "op": "auth", "d": { "token": join["token"], "self_mute": true, "self_deaf": false } }))
        .await;
    let ready = client.recv_op("ready").await;
    assert_eq!(ready["d"]["participant_id"], 1);
    assert_eq!(ready["d"]["room_id"], general);
    assert_eq!(ready["d"]["bitrate"], 64000);
    assert_eq!(ready["d"]["participants"], json!([]));
    let update = aws.recv_op("voice_state_update").await["d"].clone();
    assert_eq!(update["user_id"], owner_id);
    assert_eq!(update["channel_id"], general);
    assert_eq!(update["self_mute"], true);
    // Voice states are part of `ready` too, for users who connect later.
    let (_ws, ready) = server.identify(&alice).await;
    assert_eq!(ready["spaces"][0]["voice_states"][0]["user_id"], owner_id);

    // Ping.
    client.send(json!({ "op": "ping", "d": { "t": 42 } })).await;
    assert_eq!(client.recv_op("pong").await["d"]["t"], 42);

    // A used token does not work again; the connection is closed after the error.
    let mut reused = VoiceClient::connect(&join).await;
    reused
        .send(json!({ "op": "auth", "d": { "token": join["token"], "self_mute": false, "self_deaf": false } }))
        .await;
    let error = reused.recv().await;
    assert_eq!(error["op"], "error");
    assert_eq!(error["d"]["code"], "UNAUTHORIZED");
    assert!(reused.try_recv().await.is_none());

    // Expired.
    let join = server.voice_token(&alice, &general).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut late = VoiceClient::connect(&join).await;
    late.send(json!({ "op": "auth", "d": { "token": join["token"], "self_mute": false, "self_deaf": false } }))
        .await;
    assert_eq!(late.recv().await["d"]["code"], "UNAUTHORIZED");

    // Anything before auth closes the connection.
    let join = server.voice_token(&alice, &general).await;
    let mut eager = VoiceClient::connect(&join).await;
    eager.send(json!({ "op": "ping", "d": { "t": 1 } })).await;
    assert_eq!(eager.recv().await["d"]["code"], "UNAUTHORIZED");
    assert!(eager.try_recv().await.is_none());
}

#[tokio::test]
async fn forwarding_rules() {
    let server = start("voice-forward", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let general = server.channel_id(&space_id, "General");

    let (mut a, a_ready) = server.voice_join(&alice, &general).await;
    let a_pid = a_ready["participant_id"].as_u64().unwrap() as u16;
    let (mut b, b_ready) = server.voice_join(&bob, &general).await;
    assert_eq!(
        b_ready["participants"],
        json!([{ "participant_id": a_pid, "user_id": alice_id }])
    );
    let joined = a.recv_op("participant_joined").await;
    assert_eq!(joined["d"]["participant_id"], b_ready["participant_id"]);

    // The server overwrites the sender ID; nobody hears themselves.
    assert_eq!(a.deliver(&b, 0).await, (5, Some(a_pid)));
    assert_eq!(a.recv_audio(100).await, None);

    // Malformed packets are dropped, and so are those of clients from before encryption.
    a.conn.send_datagram(vec![0x11; 20].into()).unwrap();
    a.conn.send_datagram(vec![0x21; 5].into()).unwrap();
    assert_eq!(b.recv_audio(300).await, None);

    // Sealed voice keys go to the one member they are for, untouched.
    a.send(json!({ "op": "voice_key", "d": { "to": b_ready["participant_id"], "key": "sealed" } }))
        .await;
    let key = b.recv_op("voice_key").await;
    assert_eq!(key["d"]["from"], a_pid);
    assert_eq!(key["d"]["key"], "sealed");
    let huge = "x".repeat(hermes_proto::e2ee::MAX_VOICE_KEY_BYTES + 1);
    a.send(json!({ "op": "voice_key", "d": { "to": b_ready["participant_id"], "key": huge } }))
        .await;
    a.send(json!({ "op": "voice_key", "d": { "to": 9999, "key": "nobody" } }))
        .await;
    a.send(json!({ "op": "voice_key", "d": { "to": b_ready["participant_id"], "key": "next" } }))
        .await;
    let key = b.recv_op("voice_key").await;
    assert_eq!(key["d"]["key"], "next", "the oversized one was not relayed");

    // Self-muted senders are dropped.
    a.send(json!({ "op": "set_state", "d": { "self_mute": true, "self_deaf": false } }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(a.deliver(&b, 10).await.0, 0);
    a.send(json!({ "op": "set_state", "d": { "self_mute": false, "self_deaf": false } }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(a.deliver(&b, 20).await.0, 5);

    // Deafened listeners get nothing.
    b.send(json!({ "op": "set_state", "d": { "self_mute": false, "self_deaf": true } }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(a.deliver(&b, 30).await.0, 0);
    b.send(json!({ "op": "set_state", "d": { "self_mute": false, "self_deaf": false } }))
        .await;

    // Server mute.
    server
        .patch(
            &format!("/spaces/{space_id}/voice-states/{alice_id}"),
            Some(&owner),
            json!({ "server_mute": true }),
        )
        .await
        .ok();
    let state = a.recv_op("server_state").await;
    assert_eq!(
        state["d"],
        json!({ "server_mute": true, "server_deaf": false })
    );
    assert_eq!(a.deliver(&b, 40).await.0, 0);
    server
        .patch(
            &format!("/spaces/{space_id}/voice-states/{alice_id}"),
            Some(&owner),
            json!({ "server_mute": false }),
        )
        .await
        .ok();
    a.recv_op("server_state").await;
    assert_eq!(a.deliver(&b, 50).await.0, 5);

    // Without SPEAK (re-checked at most once a second).
    server
        .put(
            &format!("/channels/{general}/overrides/{space_id}"),
            Some(&owner),
            json!({ "allow": "0", "deny": bits(Permissions::SPEAK) }),
        )
        .await
        .ok();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(a.deliver(&b, 60).await.0, 0);
}

#[tokio::test]
async fn switching_leaving_and_joining_elsewhere() {
    let server = start("voice-switch", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let general = server.channel_id(&space_id, "General");
    let lounge = server
        .post(
            &format!("/spaces/{space_id}/channels"),
            Some(&owner),
            json!({ "kind": "voice", "name": "Lounge", "bitrate": 32000 }),
        )
        .await
        .ok()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (mut ows, _) = server.identify(&owner).await;
    let (mut o, _) = server.voice_join(&owner, &general).await;
    let (mut a, _) = server.voice_join(&alice, &general).await;
    o.recv_op("participant_joined").await;
    ows.recv_op("voice_state_update").await;
    ows.recv_op("voice_state_update").await;

    // Switch on the same connection.
    let join = server.voice_token(&alice, &lounge).await;
    a.send(json!({ "op": "switch", "d": { "token": join["token"] } }))
        .await;
    let ready = a.recv_op("ready").await;
    assert_eq!(ready["d"]["room_id"], lounge);
    assert_eq!(ready["d"]["bitrate"], 32000);
    o.recv_op("participant_left").await;
    let left = ows.recv_op("voice_state_update").await;
    assert_eq!(
        left["d"],
        json!({ "user_id": alice_id, "channel_id": null })
    );
    let joined = ows.recv_op("voice_state_update").await;
    assert_eq!(joined["d"]["channel_id"], lounge);
    assert_eq!(
        server.state.voice.channel_of(alice_id.parse().unwrap()),
        Some(lounge.parse().unwrap())
    );

    // Someone else's token cannot be used for a switch.
    let join = server.voice_token(&owner, &lounge).await;
    a.send(json!({ "op": "switch", "d": { "token": join["token"] } }))
        .await;
    assert_eq!(a.recv_op("error").await["d"]["code"], "UNAUTHORIZED");

    // Joining from another connection kicks the first one.
    let (mut a2, _) = server.voice_join(&alice, &general).await;
    let kicked = a.recv_op("kicked").await;
    assert_eq!(kicked["d"]["reason"], "joined_elsewhere");
    o.recv_op("participant_joined").await;

    // `leave` keeps the connection.
    a2.send(json!({ "op": "leave", "d": {} })).await;
    o.recv_op("participant_left").await;
    assert_eq!(
        server.state.voice.channel_of(alice_id.parse().unwrap()),
        None
    );
    a2.send(json!({ "op": "ping", "d": { "t": 7 } })).await;
    assert_eq!(a2.recv_op("pong").await["d"]["t"], 7);

    // Closing the connection leaves voice too.
    drop(o);
    let left = loop {
        let frame = ows.recv_op("voice_state_update").await;
        if frame["d"]["channel_id"].is_null() && frame["d"]["user_id"] != alice_id {
            break frame;
        }
    };
    assert!(left["d"]["channel_id"].is_null());

    // `POST /voice/leave` and `PATCH /voice/@me`.
    let (mut a3, _) = server.voice_join(&alice, &general).await;
    server
        .patch("/voice/@me", Some(&alice), json!({ "self_deaf": true }))
        .await
        .ok();
    let state = loop {
        let frame = ows.recv_op("voice_state_update").await;
        if frame["d"]["self_deaf"] == true {
            break frame;
        }
    };
    assert_eq!(state["d"]["user_id"], alice_id);
    server
        .post("/voice/leave", Some(&alice), json!({}))
        .await
        .ok();
    assert_eq!(a3.recv_op("kicked").await["d"]["reason"], "disconnected");
}

#[tokio::test]
async fn moderators_mute_move_and_disconnect() {
    let server = start("voice-moderation", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let (bob, bob_id) = server.member(&owner, &space_id, "bob").await;
    let general = server.channel_id(&space_id, "General");
    let lounge = server
        .post(
            &format!("/spaces/{space_id}/channels"),
            Some(&owner),
            json!({ "kind": "voice", "name": "Lounge" }),
        )
        .await
        .ok()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (mut a, _) = server.voice_join(&alice, &general).await;
    let path = format!("/spaces/{space_id}/voice-states/{alice_id}");

    // Members without the bits cannot.
    for body in [
        json!({ "server_mute": true }),
        json!({ "server_deaf": true }),
        json!({ "channel_id": lounge }),
        json!({ "channel_id": null }),
    ] {
        server
            .patch(&path, Some(&bob), body)
            .await
            .err(403, "MISSING_PERMISSION");
    }
    // Users not in voice have no voice state.
    server
        .patch(
            &format!("/spaces/{space_id}/voice-states/{bob_id}"),
            Some(&owner),
            json!({ "server_mute": true }),
        )
        .await
        .err(404, "NOT_FOUND");

    server
        .patch(&path, Some(&owner), json!({ "server_deaf": true }))
        .await
        .ok();
    let state = a.recv_op("server_state").await;
    assert_eq!(state["d"]["server_deaf"], true);

    // Move: the client gets a token and switches with it.
    server
        .patch(&path, Some(&owner), json!({ "channel_id": lounge }))
        .await
        .ok();
    let moved = a.recv_op("moved").await;
    a.send(json!({ "op": "switch", "d": { "token": moved["d"]["token"] } }))
        .await;
    assert_eq!(a.recv_op("ready").await["d"]["room_id"], lounge);

    // Disconnect.
    server
        .patch(&path, Some(&owner), json!({ "channel_id": null }))
        .await
        .ok();
    assert_eq!(a.recv_op("kicked").await["d"]["reason"], "disconnected");
    assert!(server.state.cache().voice_states.is_empty());

    let actions = server.audit_actions(&owner, &space_id).await;
    assert_eq!(
        &actions[..3],
        ["member_disconnect", "member_move", "member_voice_update"]
    );
}

#[tokio::test]
async fn moderators_cannot_act_on_higher_members() {
    let server = start("voice-hierarchy", RegistrationMode::Open).await;
    let (owner, owner_id, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let (bob, bob_id) = server.member(&owner, &space_id, "bob").await;
    let general = server.channel_id(&space_id, "General");
    let moderator = server
        .role(
            &owner,
            &space_id,
            "moderator",
            (Permissions::MUTE_MEMBERS | Permissions::DEAFEN_MEMBERS | Permissions::MOVE_MEMBERS)
                .bits(),
        )
        .await;
    server
        .assign(&owner, &space_id, &bob_id, &[&moderator])
        .await;
    let (_o, _) = server.voice_join(&owner, &general).await;
    let (_a, _) = server.voice_join(&alice, &general).await;
    let alice_path = format!("/spaces/{space_id}/voice-states/{alice_id}");

    // Below him: fine.
    server
        .patch(&alice_path, Some(&bob), json!({ "server_mute": true }))
        .await
        .ok();
    // The owner is out of reach.
    for body in [
        json!({ "server_mute": true }),
        json!({ "server_deaf": true }),
        json!({ "channel_id": null }),
    ] {
        server
            .patch(
                &format!("/spaces/{space_id}/voice-states/{owner_id}"),
                Some(&bob),
                body,
            )
            .await
            .err(403, "MISSING_PERMISSION");
    }
    // So is someone with the same highest role.
    server
        .assign(&owner, &space_id, &alice_id, &[&moderator])
        .await;
    server
        .patch(&alice_path, Some(&bob), json!({ "server_mute": false }))
        .await
        .err(403, "MISSING_PERMISSION");
    // Her own state is hers to change (she has the bit).
    server
        .patch(&alice_path, Some(&alice), json!({ "server_mute": false }))
        .await
        .ok();
}

#[tokio::test]
async fn user_limits() {
    let server = start("voice-limits", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let small = server
        .post(
            &format!("/spaces/{space_id}/channels"),
            Some(&owner),
            json!({ "kind": "voice", "name": "Small", "user_limit": 1 }),
        )
        .await
        .ok()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_a, _) = server.voice_join(&alice, &small).await;
    server
        .post("/voice/join", Some(&bob), json!({ "channel_id": small }))
        .await
        .err(409, "VOICE_FULL");
    // Rejoining your own room is not blocked by your own seat.
    server.voice_token(&alice, &small).await;
    // MOVE_MEMBERS bypasses the limit.
    let (_o, ready) = server.voice_join(&owner, &small).await;
    assert_eq!(ready["participants"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn channel_changes_reach_the_room() {
    let server = start("voice-channel-changes", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let general = server.channel_id(&space_id, "General");
    let (mut a, _) = server.voice_join(&alice, &general).await;
    let (mut b, _) = server.voice_join(&bob, &general).await;

    server
        .patch(
            &format!("/channels/{general}"),
            Some(&owner),
            json!({ "bitrate": 96000 }),
        )
        .await
        .ok();
    assert_eq!(a.recv_op("bitrate_changed").await["d"]["bitrate"], 96000);

    // Kicked from the space: removed from the room.
    server
        .delete(
            &format!("/spaces/{space_id}/members/{}", server_user(&server, "bob")),
            Some(&owner),
        )
        .await
        .ok();
    assert_eq!(b.recv_op("kicked").await["d"]["reason"], "removed");
    a.recv_op("participant_left").await;

    // Channel deleted.
    server
        .delete(&format!("/channels/{general}"), Some(&owner))
        .await
        .ok();
    assert_eq!(a.recv_op("kicked").await["d"]["reason"], "channel_deleted");
    assert!(server.state.cache().voice_states.is_empty());
}

fn server_user(server: &common::TestServer, username: &str) -> String {
    server
        .state
        .cache()
        .users
        .values()
        .find(|u| u.user.username == username)
        .unwrap()
        .user
        .id
        .to_string()
}

#[tokio::test]
async fn dm_calls_ring_and_post_messages() {
    let server = start("voice-dm", RegistrationMode::Open).await;
    let (owner, owner_id, space_id) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let dm = server
        .post("/dms", Some(&owner), json!({ "recipient_ids": [alice_id] }))
        .await
        .ok();
    let dm_id = dm["id"].as_str().unwrap().to_owned();
    let (mut ows, _) = server.identify(&owner).await;
    let (mut aws, _) = server.identify(&alice).await;
    let (mut bws, _) = server.identify(&bob).await;

    // Only DMs ring, and only recipients may.
    let general = server.channel_id(&space_id, "General");
    server
        .post(
            &format!("/channels/{general}/call/ring"),
            Some(&owner),
            json!({}),
        )
        .await
        .err(400, "BAD_REQUEST");
    server
        .post(
            &format!("/channels/{dm_id}/call/ring"),
            Some(&bob),
            json!({}),
        )
        .await
        .err(404, "NOT_FOUND");

    let (mut o, _) = server.voice_join(&owner, &dm_id).await;
    let started = ows.recv_op("message_create").await["d"].clone();
    assert_eq!(started["kind"], "system");
    assert_eq!(started["content"], "owner started a call");
    assert_eq!(started["author"]["id"], owner_id);

    server
        .post(
            &format!("/channels/{dm_id}/call/ring"),
            Some(&owner),
            json!({}),
        )
        .await
        .ok();
    let ring = aws.recv_op("call_ring").await;
    assert_eq!(
        ring["d"],
        json!({ "channel_id": dm_id, "caller_id": owner_id })
    );
    ows.assert_silent(200).await;
    bws.assert_silent(200).await;

    // Answering stops the ringing on all of alice's sessions.
    let (_a, ready) = server.voice_join(&alice, &dm_id).await;
    assert_eq!(ready["participants"][0]["user_id"], owner_id);
    let stop = aws.recv_op("call_ring_stop").await;
    assert_eq!(stop["d"]["channel_id"], dm_id);
    o.recv_op("participant_joined").await;

    // DM voice states are in `ready`.
    let (_ws, ready) = server.identify(&alice).await;
    assert_eq!(ready["dm_voice_states"].as_array().unwrap().len(), 2);

    // The call ends when the room empties.
    drop(o);
    drop(_a);
    let ended = ows.recv_op("message_create").await["d"].clone();
    assert_eq!(ended["kind"], "system");
    assert_eq!(ended["content"], "Call ended · 1 min");

    // Silencing stops it on all of alice's devices, and the caller gets nothing at all, the same
    // as from someone who is not there. Declining tells the caller.
    let (mut phone, _) = server.identify(&alice).await;
    let ring = format!("/channels/{dm_id}/call/ring");
    for (how, told) in [("silence", false), ("decline", true)] {
        server.post(&ring, Some(&owner), json!({})).await.ok();
        for ws in [&mut aws, &mut phone] {
            ws.recv_op("call_ring").await;
        }
        let path = format!("/channels/{dm_id}/call/{how}");
        server
            .post(&path, Some(&bob), json!({}))
            .await
            .err(404, "NOT_FOUND");
        // Twice: the second time nothing rings, so nobody hears of it.
        for _ in 0..2 {
            server.post(&path, Some(&alice), json!({})).await.ok();
        }
        for ws in [&mut aws, &mut phone] {
            ws.recv_op("call_ring_stop").await;
        }
        if told {
            let declined = ows.recv_op("call_declined").await;
            assert_eq!(declined["d"]["user_id"], alice_id);
        }
        ows.assert_silent(300).await;
    }
    drop(phone);

    // A caller who hangs up stops the ringing.
    let (o, _) = server.voice_join(&owner, &dm_id).await;
    server
        .post(
            &format!("/channels/{dm_id}/call/ring"),
            Some(&owner),
            json!({ "user_ids": [alice_id] }),
        )
        .await
        .ok();
    aws.recv_op("call_ring").await;
    drop(o);
    aws.recv_op("call_ring_stop").await;
}

#[tokio::test]
async fn screen_shares_reach_only_watchers_in_the_room() {
    let server = start("voice-share", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let (carol, _) = server.member(&owner, &space_id, "carol").await;
    let general = server.channel_id(&space_id, "General");
    let (mut a, a_ready) = server.voice_join(&alice, &general).await;
    let (mut b, _) = server.voice_join(&bob, &general).await;
    let (c, _) = server.voice_join(&carol, &general).await;
    let alice_pid = a_ready["participant_id"].as_u64().unwrap();

    // Frames before `share_start` go nowhere.
    b.send(json!({ "op": "watch", "d": { "participant_id": alice_pid, "watching": true } }))
        .await;
    a.send_video(true, 0, b"early").await;
    assert!(b.recv_video(300).await.is_none());

    a.send(json!({ "op": "share_start", "d": {} })).await;
    let started = b.recv_op("share_started").await;
    assert_eq!(started["d"]["participant_id"], alice_pid);
    // Bob watches (again, now that it runs): Alice is asked for a keyframe.
    b.send(json!({ "op": "watch", "d": { "participant_id": alice_pid, "watching": true } }))
        .await;
    a.recv_op("keyframe_requested").await;
    a.send_video(true, 10, b"frame one").await;
    let (header, payload) = b.recv_video(2000).await.expect("bob watches");
    assert_eq!(payload, b"frame one");
    assert_eq!(
        header.sender_id as u64, alice_pid,
        "the server sets the sender"
    );
    assert!(header.keyframe);
    // Carol does not watch: nothing for her.
    assert!(c.recv_video(300).await.is_none());

    // Someone joining later learns about the share in `ready`.
    let (dave, _) = server.member(&owner, &space_id, "dave").await;
    let (_d, d_ready) = server.voice_join(&dave, &general).await;
    assert_eq!(d_ready["sharing"], json!([alice_pid]));

    // Frames too large are dropped.
    a.send_video(false, 20, &vec![0u8; voice_max_frame()]).await;
    assert!(b.recv_video(500).await.is_none());

    // Without STREAM, sharing is refused.
    server
        .patch(
            &format!("/spaces/{space_id}/roles/{space_id}"),
            Some(&owner),
            json!({ "permissions": bits(Permissions::DEFAULT_EVERYONE - Permissions::STREAM) }),
        )
        .await
        .ok();
    b.send(json!({ "op": "share_start", "d": {} })).await;
    let refused = b.recv_op("error").await;
    assert_eq!(refused["d"]["code"], "MISSING_PERMISSION");
    // A running share stops forwarding once the permission is gone (rechecked every second).
    tokio::time::sleep(Duration::from_millis(1100)).await;
    a.send_video(true, 30, b"after").await;
    assert!(b.recv_video(500).await.is_none());

    // Stopping tells the room.
    a.send(json!({ "op": "share_stop", "d": {} })).await;
    let stopped = b.recv_op("share_stopped").await;
    assert_eq!(stopped["d"]["participant_id"], alice_pid);
}

/// A camera and a screen share of the same person are watched, and end, each on their own.
#[tokio::test]
async fn cameras_go_beside_screen_shares() {
    use hermes_proto::voice::{VideoHeader, VideoSource};
    let server = start("voice-camera", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let general = server.channel_id(&space_id, "General");
    let (mut a, a_ready) = server.voice_join(&alice, &general).await;
    let (mut b, _) = server.voice_join(&bob, &general).await;
    assert_eq!(a_ready["cameras"], true);
    let alice_pid = a_ready["participant_id"].as_u64().unwrap();
    let camera = VideoHeader {
        source: VideoSource::Camera,
        keyframe: true,
        ..VideoHeader::default()
    };

    a.send(json!({ "op": "share_start", "d": {} })).await;
    b.recv_op("share_started").await;
    let watch =
        |op: &str| json!({ "op": op, "d": { "participant_id": alice_pid, "watching": true } });
    b.send(watch("watch")).await;
    a.recv_op("keyframe_requested").await;
    // A share is no permission to film: the camera is off.
    a.send_frame(camera, b"early").await;
    assert!(b.recv_video(300).await.is_none());

    a.send(json!({ "op": "camera_start", "d": {} })).await;
    let started = b.recv_op("camera_started").await;
    assert_eq!(started["d"]["participant_id"], alice_pid);
    a.send_frame(camera, b"unwatched").await;
    assert!(
        b.recv_video(300).await.is_none(),
        "only the screen is watched"
    );
    b.send(watch("watch_camera")).await;
    a.recv_op("camera_keyframe_requested").await;
    a.send_frame(camera, b"face").await;
    let (header, payload) = b.recv_video(2000).await.expect("bob watches");
    assert_eq!(
        (header.source, &payload[..]),
        (VideoSource::Camera, &b"face"[..])
    );
    assert_eq!(u64::from(header.sender_id), alice_pid);

    // Cameras show unasked, so one as large as a share's goes nowhere.
    a.send_frame(camera, &vec![0; voice_max_frame() / 2]).await;
    assert!(b.recv_video(500).await.is_none());

    let (carol, _) = server.member(&owner, &space_id, "carol").await;
    let (_c, c_ready) = server.voice_join(&carol, &general).await;
    assert_eq!(c_ready["filming"], json!([alice_pid]));

    a.send(json!({ "op": "share_stop", "d": {} })).await;
    b.recv_op("share_stopped").await;
    a.send_frame(camera, b"still here").await;
    assert_eq!(b.recv_video(2000).await.expect("goes on").1, b"still here");
    a.send(json!({ "op": "camera_stop", "d": {} })).await;
    b.recv_op("camera_stopped").await;
    a.send_frame(camera, b"late").await;
    assert!(b.recv_video(300).await.is_none());
}

#[tokio::test]
async fn share_audio_reaches_only_watchers() {
    use hermes_proto::voice::AudioKind;

    let server = start("voice-share-audio", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let (carol, _) = server.member(&owner, &space_id, "carol").await;
    let general = server.channel_id(&space_id, "General");
    let (mut a, a_ready) = server.voice_join(&alice, &general).await;
    let (mut b, b_ready) = server.voice_join(&bob, &general).await;
    let (c, _) = server.voice_join(&carol, &general).await;
    let alice_pid = a_ready["participant_id"].as_u64().unwrap() as u16;
    assert_eq!(
        b_ready["share_audio"], true,
        "the server forwards share audio"
    );
    let watch = json!({ "op": "watch", "d": { "participant_id": alice_pid, "watching": true } });

    // Not sharing: dropped, even for someone who asked to watch.
    b.send(watch.clone()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    a.send_share_audio(1);
    assert!(b.recv_kinds(300).await.is_empty());

    a.send(json!({ "op": "share_start", "d": {} })).await;
    b.recv_op("share_started").await;
    b.send(watch).await;
    a.recv_op("keyframe_requested").await;
    for seq in 2..5 {
        a.send_share_audio(seq);
    }
    let got = b.recv_kinds(300).await;
    assert_eq!(got, vec![(AudioKind::Share, alice_pid); 3], "Bob watches");
    assert!(c.recv_kinds(300).await.is_empty(), "Carol does not watch");

    // A muted microphone does not mute the share's sound.
    a.send(json!({ "op": "set_state", "d": { "self_mute": true, "self_deaf": false } }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    a.send_share_audio(5);
    assert_eq!(b.recv_kinds(300).await.len(), 1);

    // A deafened watcher hears nothing.
    b.send(json!({ "op": "set_state", "d": { "self_mute": false, "self_deaf": true } }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    a.send_share_audio(6);
    assert!(b.recv_kinds(300).await.is_empty());
    b.send(json!({ "op": "set_state", "d": { "self_mute": false, "self_deaf": false } }))
        .await;

    // Over the rate, the rest are dropped.
    tokio::time::sleep(Duration::from_millis(300)).await;
    for seq in 100..140 {
        a.send_share_audio(seq);
    }
    let got = b.recv_kinds(300).await.len();
    assert!(
        (10..=14).contains(&got),
        "{got} of 40 sent at once got through"
    );

    // After the share stops, nothing.
    a.send(json!({ "op": "share_stop", "d": {} })).await;
    b.recv_op("share_stopped").await;
    a.send_share_audio(200);
    assert!(b.recv_kinds(300).await.is_empty());
}

#[tokio::test]
async fn sharers_learn_how_many_watch() {
    let server = start("voice-share-watchers", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let (carol, _) = server.member(&owner, &space_id, "carol").await;
    let general = server.channel_id(&space_id, "General");
    let (mut a, a_ready) = server.voice_join(&alice, &general).await;
    let (mut b, _) = server.voice_join(&bob, &general).await;
    let (mut c, _) = server.voice_join(&carol, &general).await;
    let alice_pid = a_ready["participant_id"].as_u64().unwrap();
    let watch = |watching: bool| json!({ "op": "watch", "d": { "participant_id": alice_pid, "watching": watching } });
    let count = |msg: serde_json::Value| msg["d"]["count"].as_u64().unwrap();

    // Starting tells the sharer that nobody watches yet.
    a.send(json!({ "op": "share_start", "d": {} })).await;
    assert_eq!(count(a.recv_op("share_watchers").await), 0);
    b.recv_op("share_started").await;
    c.recv_op("share_started").await;

    b.send(watch(true)).await;
    assert_eq!(count(a.recv_op("share_watchers").await), 1);
    c.send(watch(true)).await;
    assert_eq!(count(a.recv_op("share_watchers").await), 2);
    // Watching twice changes nothing; stopping does.
    c.send(watch(true)).await;
    c.send(watch(false)).await;
    assert_eq!(count(a.recv_op("share_watchers").await), 1);

    // A new watcher gets nothing before the sharer's next keyframe (it could not decode it).
    a.send_video(false, 10, b"delta").await;
    assert!(b.recv_video(300).await.is_none());
    a.send_video(true, 20, b"key").await;
    let (header, payload) = b.recv_video(2000).await.expect("the keyframe");
    assert!(header.keyframe);
    assert_eq!(payload, b"key");
    a.send_video(false, 30, b"delta after").await;
    let (_, payload) = b.recv_video(2000).await.expect("deltas after it");
    assert_eq!(payload, b"delta after");

    // A watcher leaving the room counts too.
    b.send(json!({ "op": "leave", "d": {} })).await;
    assert_eq!(count(a.recv_op("share_watchers").await), 0);
}

#[tokio::test]
async fn share_layers_codecs_and_recovery_frames() {
    use hermes_proto::voice::{VideoCodec, VideoHeader};

    let server = start("voice-share-layers", RegistrationMode::Open).await;
    let (owner, _, space_id) = server.owner().await;
    let (alice, _) = server.member(&owner, &space_id, "alice").await;
    let (bob, _) = server.member(&owner, &space_id, "bob").await;
    let (carol, _) = server.member(&owner, &space_id, "carol").await;
    let (dave, _) = server.member(&owner, &space_id, "dave").await;
    let general = server.channel_id(&space_id, "General");
    let (mut a, a_ready) = server.voice_join(&alice, &general).await;
    let (mut b, _) = server
        .voice_join_decoding(&bob, &general, &["hevc", "vvc"])
        .await;
    // Carol's client is older: H.264 only, no layers.
    let (mut c, _) = server.voice_join(&carol, &general).await;
    let (mut d, _) = server.voice_join_decoding(&dave, &general, &["hevc"]).await;
    let pid = a_ready["participant_id"].as_u64().unwrap();
    let watch = |layer: &str| json!({ "op": "watch", "d": { "participant_id": pid, "watching": true, "layer": layer } });
    let old_watch = json!({ "op": "watch", "d": { "participant_id": pid, "watching": true } });
    let frame = |keyframe: bool, low: bool, codec: VideoCodec| VideoHeader {
        keyframe,
        reference: keyframe,
        low,
        codec,
        ..VideoHeader::default()
    };
    let told = |msg: serde_json::Value| {
        (
            msg["d"]["count"].as_u64().unwrap(),
            msg["d"]["low"].as_u64(),
            msg["d"]["codec"].as_str().unwrap_or("h264").to_owned(),
        )
    };
    let asked = |msg: serde_json::Value| {
        (
            msg["d"]["layer"].as_str().unwrap_or("high").to_owned(),
            msg["d"]["recovery"].as_bool().unwrap_or(false),
        )
    };
    let gap = || tokio::time::sleep(Duration::from_millis(600));

    a.send(json!({ "op": "share_start", "d": { "low_layer": true, "encodes": ["hevc"] } }))
        .await;
    assert_eq!(
        told(a.recv_op("share_watchers").await),
        (0, Some(0), "h264".into())
    );
    for x in [&mut b, &mut c, &mut d] {
        x.recv_op("share_started").await;
    }

    // Bob decodes HEVC: the full layer goes HEVC.
    b.send(watch("high")).await;
    assert_eq!(
        told(a.recv_op("share_watchers").await),
        (1, Some(0), "hevc".into())
    );
    assert_eq!(
        asked(a.recv_op("keyframe_requested").await),
        ("high".into(), false)
    );
    a.send_frame(frame(true, false, VideoCodec::Hevc), b"hevc key")
        .await;
    assert_eq!(b.recv_video(2000).await.unwrap().1, b"hevc key");

    // Carol (H.264 only) watches the full layer too: back to H.264, from a keyframe.
    gap().await;
    c.send(old_watch).await;
    assert_eq!(
        told(a.recv_op("share_watchers").await),
        (2, Some(0), "h264".into())
    );
    assert_eq!(
        asked(a.recv_op("keyframe_requested").await),
        ("high".into(), false)
    );
    a.send_frame(frame(false, false, VideoCodec::Hevc), b"late hevc")
        .await;
    a.send_frame(frame(true, false, VideoCodec::H264), b"h264 key")
        .await;
    assert_eq!(b.recv_video(2000).await.unwrap().1, b"h264 key");
    assert_eq!(c.recv_video(2000).await.unwrap().1, b"h264 key");

    // Carol moves to the low layer: the full one may be HEVC again.
    gap().await;
    c.send(watch("low")).await;
    assert_eq!(
        told(a.recv_op("share_watchers").await),
        (2, Some(1), "hevc".into())
    );
    let mut layers = vec![asked(a.recv_op("keyframe_requested").await).0];
    layers.push(asked(a.recv_op("keyframe_requested").await).0);
    layers.sort();
    assert_eq!(layers, ["high", "low"]);
    a.send_frame(frame(true, true, VideoCodec::H264), b"low key")
        .await;
    a.send_frame(frame(true, false, VideoCodec::Hevc), b"high key")
        .await;
    assert_eq!(c.recv_video(2000).await.unwrap().1, b"low key");
    assert_eq!(b.recv_video(2000).await.unwrap().1, b"high key");
    assert!(
        c.recv_video(300).await.is_none(),
        "Carol gets only the low layer"
    );
    assert!(
        b.recv_video(300).await.is_none(),
        "Bob gets only the full layer"
    );

    // Frames over the rate are lost to Bob, who still has the reference frame: a recovery
    // frame will do.
    gap().await;
    for n in 0..30u8 {
        a.send_frame(frame(false, false, VideoCodec::Hevc), &[n])
            .await;
    }
    assert_eq!(
        asked(a.recv_op("keyframe_requested").await),
        ("high".into(), true)
    );
    while b.recv_video(300).await.is_some() {}
    let recovery = VideoHeader {
        recovery: true,
        codec: VideoCodec::Hevc,
        ..VideoHeader::default()
    };
    a.send_frame(recovery, b"recovery").await;
    let (header, payload) = b.recv_video(2000).await.expect("Bob carries on");
    assert!(header.recovery && !header.keyframe);
    assert_eq!(payload, b"recovery");

    // Dave just started watching: a recovery frame is no start for him, only a keyframe.
    gap().await;
    d.send(watch("high")).await;
    assert_eq!(
        told(a.recv_op("share_watchers").await),
        (3, Some(1), "hevc".into())
    );
    assert_eq!(
        asked(a.recv_op("keyframe_requested").await),
        ("high".into(), false)
    );
    a.send_frame(recovery, b"recovery two").await;
    assert_eq!(b.recv_video(2000).await.unwrap().1, b"recovery two");
    assert!(d.recv_video(300).await.is_none());
    a.send_frame(frame(true, false, VideoCodec::Hevc), b"key for dave")
        .await;
    assert_eq!(d.recv_video(2000).await.unwrap().1, b"key for dave");
}

fn voice_max_frame() -> usize {
    hermes_proto::voice::MAX_VIDEO_FRAME
}
