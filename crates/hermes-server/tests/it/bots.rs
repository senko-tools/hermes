//! Bots, with bots that try what they may not: read, act as a person, outlive their owner's or
//! adder's rights, or answer people who asked nothing.

use crate::common;

use common::{TestServer, Ws, start, start_with};
use hermes_proto::permissions::Permissions;
use hermes_server::config::{RegistrationMode, WhoMakesBots};
use reqwest::Method;
use serde_json::{Value, json};

struct Bot {
    id: String,
    token: String,
}

fn keys(n: u8) -> Value {
    let mut device = common::device(n);
    device["vouch"] = json!({ "by": "0".repeat(32), "signature": "vouched" });
    json!({ "device": device })
}

async fn new_bot(server: &TestServer, owner: &str, name: &str, n: u8) -> Bot {
    let made = server
        .post("/users/@me/bots", Some(owner), json!({ "name": name }))
        .await
        .ok();
    let id = made["user"]["id"].as_str().unwrap().to_owned();
    assert_eq!(made["has_key"], false);
    let key = format!("/users/@me/bots/{id}/key");
    let token = server.put(&key, Some(owner), keys(n)).await.ok()["token"].clone();
    Bot {
        id,
        token: token.as_str().unwrap().to_owned(),
    }
}

fn send_only() -> Value {
    json!({ "permissions": common::bits(Permissions::SEND_MESSAGES) })
}

async fn add(server: &TestServer, by: &str, space: &str, bot: &Bot) {
    let path = format!("/spaces/{space}/bots/{}", bot.id);
    server.put(&path, Some(by), send_only()).await.ok();
}

fn sealed(epoch: Option<u32>) -> Value {
    let mut value = json!({
        "v": 2, "device": "d", "eph": "e", "nonce": common::nonce(), "ciphertext": "opaque",
        "keys": [], "sig": "s",
    });
    if let Some(epoch) = epoch {
        value["epoch"] = json!(epoch);
    }
    value
}

fn post(epoch: Option<u32>) -> Value {
    json!({ "nonce": common::nonce(), "e2ee": sealed(epoch) })
}

fn call(name: &str) -> Value {
    json!({ "call": name, "sealed": sealed(None) })
}

/// Gives a channel its first key, with the letterbox `by` says it has.
async fn first_key(server: &TestServer, token: &str, by: &str, channel: &str) {
    let device = common::device(1);
    server
        .put("/users/@me/devices", Some(token), device)
        .await
        .ok();
    let id = format!("{:032x}", 1);
    let key = json!({
        "epoch": 1, "user_id": by, "device": id, "sender_id": by, "sender_device": id,
        "eph": "e", "key": "k", "sig": "s",
    });
    let letterbox = json!({ "letterbox": { "epoch": 1, "key": "box" }, "user_id": by,
                            "device": id, "sig": "s" });
    server
        .post(
            &format!("/channels/{channel}/keys/epochs"),
            Some(token),
            json!({ "epoch": 1, "keys": [key], "letterbox": letterbox }),
        )
        .await
        .ok();
}

async fn event(ws: &mut Ws, name: &str) -> Value {
    loop {
        let event = ws.next_event().await;
        if event["op"] == name {
            return event["d"].clone();
        }
    }
}

/// Every route of the API as `(method, path)`, read from the source so that none is missed.
fn routes() -> Vec<(Method, String)> {
    let source = include_str!("../../src/api/mod.rs");
    // What is under /api/v1; the pages for browsers come after it.
    let source = source.split(".route(\"/healthz\"").next().unwrap();
    let mut found = Vec::new();
    for route in source.split(".route(").skip(1) {
        let mut quoted = route.split('"');
        let path = quoted.nth(1).unwrap();
        let handlers = &route[route.find(path).unwrap() + path.len()..];
        for (name, method) in [
            ("get(", Method::GET),
            ("post(", Method::POST),
            ("put(", Method::PUT),
            ("patch(", Method::PATCH),
            ("delete(", Method::DELETE),
        ] {
            let there = handlers.match_indices(name).any(|(at, _)| {
                let before = handlers[..at].chars().next_back().unwrap_or(' ');
                !before.is_alphanumeric() && before != '_' && before != ':'
            });
            if there {
                let path: String = path
                    .split('/')
                    .map(|part| if part.starts_with('{') { "1000" } else { part })
                    .collect::<Vec<_>>()
                    .join("/");
                found.push((method, path));
            }
        }
    }
    assert!(found.len() > 100, "only {} routes found", found.len());
    found
}

/// Routes that ask nobody who they are.
const OPEN_TO_ALL: &[&str] = &[
    "/gateway",
    "/instance",
    "/auth/register",
    "/auth/login",
    "/auth/prelogin",
    "/auth/email-code",
    "/auth/reset",
    "/auth/reset/finish",
    "/webhooks/1000/1000",
];

#[tokio::test]
async fn a_bots_token_opens_no_route_made_for_people() {
    let server = start("bots-routes", RegistrationMode::Open).await;
    let (owner, ..) = server.owner().await;
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    let mut open = Vec::new();
    for (method, path) in routes() {
        let for_bots = path == "/bot" || path.starts_with("/bot/");
        if OPEN_TO_ALL.contains(&path.as_str())
            || (method == Method::GET && path == "/invites/1000")
        {
            continue;
        }
        let person = server.request(method.clone(), &path, Some(&owner), Some(json!({})));
        let machine = server.request(method.clone(), &path, Some(&bot.token), Some(json!({})));
        if for_bots {
            let res = person.await;
            assert_eq!(res.status, 403, "{method} {path}: {}", res.body);
        } else {
            let res = machine.await;
            let refused = res.status == 403 && res.body.to_string().contains("Bots can't do this");
            // 405: the scan took a word further on for this route's method.
            if !refused && res.status != 405 {
                open.push(format!("{method} {path}: {} {}", res.status, res.body));
            }
        }
    }
    assert!(open.is_empty(), "open to bots:\n{}", open.join("\n"));
}

#[tokio::test]
async fn a_bot_is_told_and_shown_nothing_of_a_server() {
    let server = start("bots-blind", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    add(&server, &owner, &space, &bot).await;
    let (mut ws, ready) = server.identify(&bot.token).await;
    assert_eq!(ready["user"]["bot"], json!(owner_id));
    assert_eq!(ready["spaces"], json!([]));
    assert_eq!(ready["presences"].as_array().map_or(0, Vec::len), 0);
    let secret = server.send_message(&owner, &general, "secret").await;
    let (alice, _) = server.member(&owner, &space, "alice").await;
    let (alice_ws, _) = server.identify(&alice).await;
    server
        .post(
            &format!("/channels/{general}/typing"),
            Some(&alice),
            json!({}),
        )
        .await;
    // Messages, joins, presence, typing, voice: none of it reaches the bot.
    let heard = tokio::time::timeout(std::time::Duration::from_millis(300), ws.recv()).await;
    assert!(heard.is_err(), "a bot was told {heard:?}");
    // Of a new channel only that it may look at its list again.
    let path = format!("/spaces/{space}/channels");
    let hidden = json!({ "kind": "text", "name": "hidden" });
    server.post(&path, Some(&owner), hidden).await.ok();
    let heard = ws.recv().await;
    assert_eq!(
        (&heard["op"], &heard["d"]),
        (&json!("bot_update"), &json!({}))
    );
    drop(alice_ws);
    // Not even through what it answers to.
    first_key(&server, &owner, &owner_id, &general).await;
    let mut answer = post(Some(1));
    answer["reply_to_id"] = secret["id"].clone();
    let path = format!("/bot/channels/{general}/messages");
    let sent = server.post(&path, Some(&bot.token), answer).await.ok();
    assert!(!sent.to_string().contains("secret"), "{sent}");
    let mine = format!("{path}/{}", sent["id"].as_str().unwrap());
    let edited = server
        .patch(&mine, Some(&bot.token), json!({ "e2ee": sealed(Some(1)) }))
        .await
        .ok();
    assert!(!edited.to_string().contains("secret"), "{edited}");
    // People do see it, and whose it is.
    let read = format!("/channels/{general}/messages");
    let shown = server.get(&read, Some(&alice)).await.ok();
    assert_eq!(shown[1]["author"]["bot"], json!(owner_id));
    // Someone else's message is not the bot's to change or delete.
    let theirs = format!("{path}/{}", secret["id"].as_str().unwrap());
    let body = json!({ "e2ee": sealed(Some(1)) });
    assert_eq!(
        server.patch(&theirs, Some(&bot.token), body).await.status,
        403
    );
    assert_eq!(server.delete(&theirs, Some(&bot.token)).await.status, 403);
    server.delete(&mine, Some(&bot.token)).await.ok();
}

#[tokio::test]
async fn a_bot_has_what_it_was_given_as_long_as_the_giver_has_it() {
    let server = start("bots-rights", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    first_key(&server, &owner, &owner_id, &general).await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let bot = new_bot(&server, &alice, "dicey", 9).await;
    let there = format!("/spaces/{space}/bots/{}", bot.id);
    server
        .put(&there, Some(&alice), send_only())
        .await
        .err(403, "MISSING_PERMISSION");
    let manage = Permissions::MANAGE_SPACE.bits();
    let role = server.role(&owner, &space, "keeper", manage).await;
    server.assign(&owner, &space, &alice_id, &[&role]).await;
    // Nobody adds a stranger's bot that is not public; and none gets more than there is to give.
    server
        .put(&there, Some(&owner), send_only())
        .await
        .err(404, "NOT_FOUND");
    let all = json!({ "permissions": common::bits(Permissions::ADMINISTRATOR) });
    server
        .put(&there, Some(&alice), all)
        .await
        .err(400, "VALIDATION_FAILED");
    server.put(&there, Some(&alice), send_only()).await.ok();

    let path = format!("/bot/channels/{general}/messages");
    let send = || server.post(&path, Some(&bot.token), post(Some(1)));
    send().await.ok();
    let me = server.get("/bot", Some(&bot.token)).await.ok();
    assert_eq!(
        me["spaces"][0]["channels"][0]["letterbox"]["user_id"],
        json!(owner_id)
    );
    // The channel is closed to Alice, so it is to her bot.
    let everyone = format!("/channels/{general}/overrides/{space}");
    let view = common::bits(Permissions::VIEW_CHANNEL);
    server
        .put(
            &everyone,
            Some(&owner),
            json!({ "allow": "0", "deny": view }),
        )
        .await
        .ok();
    assert_eq!(send().await.status, 403);
    server.delete(&everyone, Some(&owner)).await.ok();
    send().await.ok();
    // A timeout holds for bots too, and a kick of the one who added it ends its rights ...
    let member = format!("/spaces/{space}/members/{alice_id}");
    server.delete(&member, Some(&owner)).await.ok();
    assert_eq!(send().await.status, 403);
    // ... until someone else stands for it.
    server.put(&there, Some(&owner), send_only()).await.ok();
    send().await.ok();
    let listed = server
        .get(&format!("/spaces/{space}/bots"), Some(&owner))
        .await
        .ok();
    assert_eq!(listed[0]["added_by"], json!(owner_id));
    server
        .put(&there, Some(&owner), json!({ "permissions": "0" }))
        .await
        .ok();
    assert_eq!(send().await.status, 403);
    server.delete(&there, Some(&owner)).await.ok();
    assert_eq!(send().await.status, 404);
    let log = server.audit_actions(&owner, &space).await;
    assert_eq!(log[0], "bot_remove");
    assert!(log.contains(&"bot_add".to_owned()) && log.contains(&"bot_update".to_owned()));
}

#[tokio::test]
async fn calls_reach_the_bot_and_answers_only_whoever_called() {
    let server = start("bots-calls", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let (bob, bob_id) = server.member(&owner, &space, "bob").await;
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    let calls = format!("/channels/{general}/bots/{}/calls", bot.id);
    let ask = |who: &str, name: &str| {
        let (who, body) = (who.to_owned(), call(name));
        let (server, calls) = (&server, &calls);
        async move { server.post(calls, Some(&who), body).await }
    };
    ask(&alice, "call-0001").await.err(404, "NOT_FOUND");
    add(&server, &owner, &space, &bot).await;
    let offline = ask(&alice, "call-0001").await;
    assert!(offline.body.to_string().contains("not running"));

    let (mut ws, _) = server.identify(&bot.token).await;
    let (mut alice_ws, _) = server.identify(&alice).await;
    let (mut bob_ws, _) = server.identify(&bob).await;
    ask(&alice, "call-0001").await.ok();
    let got = event(&mut ws, "bot_call").await;
    assert_eq!(got["call"], "call-0001");
    assert_eq!(got["user"]["id"], json!(alice_id));
    assert_eq!(got["channel_id"], json!(general));
    // The same one again, or somebody else's under its name, is not passed on.
    ask(&alice, "call-0001").await.err(409, "CONFLICT");
    ask(&bob, "call-0001").await.err(409, "CONFLICT");

    let replies = "/bot/calls/call-0001/replies";
    let to = |who: &str| json!({ "user_id": who, "sealed": sealed(None) });
    server
        .post(replies, Some(&bot.token), to(&bob_id))
        .await
        .err(404, "NOT_FOUND");
    server
        .post(
            "/bot/calls/call-0002/replies",
            Some(&bot.token),
            to(&alice_id),
        )
        .await
        .err(404, "NOT_FOUND");
    let other = new_bot(&server, &owner, "nosy", 10).await;
    server
        .post(replies, Some(&other.token), to(&alice_id))
        .await
        .err(404, "NOT_FOUND");
    server
        .post(replies, Some(&bot.token), to(&alice_id))
        .await
        .ok();
    let got = event(&mut alice_ws, "bot_reply").await;
    assert_eq!(got["bot_id"], json!(bot.id));
    assert_eq!(got["channel_id"], json!(general));
    while let Ok(event) =
        tokio::time::timeout(std::time::Duration::from_millis(200), bob_ws.next_event()).await
    {
        assert_ne!(event["op"], "bot_reply");
        assert_ne!(event["op"], "bot_call");
    }
    // Only so many answers to one call.
    let mut last = 200;
    for _ in 0..hermes_proto::bots::REPLIES_PER_CALL {
        last = server
            .post(replies, Some(&bot.token), to(&alice_id))
            .await
            .status
            .as_u16();
    }
    assert_eq!(last, 404);
}

#[tokio::test]
async fn bots_are_no_people() {
    let server = start("bots-people", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    add(&server, &owner, &space, &bot).await;
    let name = {
        let cache = server.state.cache();
        cache.users[&bot.id.parse().unwrap()].user.handle()
    };
    for password in ["!", "", "correct horse"] {
        server
            .login(&name, password)
            .await
            .err(401, "INVALID_CREDENTIALS");
    }
    let refused = |res: common::Res| assert_eq!(res.status, 400, "{}", res.body);
    let with = |id: &str| json!({ "user_id": id });
    let friend = server.post(
        "/users/@me/friends",
        Some(&owner),
        json!({ "handle": name }),
    );
    refused(friend.await);
    let group = json!({ "recipient_ids": [alice_id, bot.id] });
    refused(server.post("/dms", Some(&owner), group).await);
    let transfer = format!("/spaces/{space}/transfer");
    let mut to = with(&bot.id);
    to["password"] = json!("correct horse");
    refused(server.post(&transfer, Some(&owner), to).await);
    let admin = format!("/admin/users/{}", bot.id);
    refused(
        server
            .patch(&admin, Some(&owner), json!({ "instance_admin": true }))
            .await,
    );
    for bad in ["hermes-support", "x", "a b"] {
        refused(
            server
                .post("/users/@me/bots", Some(&owner), json!({ "name": bad }))
                .await,
        );
    }
    // Alice may write to it, and it to her, but it does not start.
    let dm = json!({ "recipient_ids": [bot.id] });
    let dm = server.post("/dms", Some(&alice), dm).await.ok()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (mut ws, _) = server.identify(&bot.token).await;
    let hello = json!({ "content": "", "nonce": common::nonce(), "e2ee": sealed(None) });
    server
        .post(&format!("/channels/{dm}/messages"), Some(&alice), hello)
        .await
        .ok();
    let got = event(&mut ws, "message_create").await;
    assert_eq!(got["author"]["id"], json!(alice_id));
    let path = format!("/bot/channels/{dm}/messages");
    server.post(&path, Some(&bot.token), post(None)).await.ok();
    // Nor may anyone else touch it.
    let own = format!("/users/@me/bots/{}", bot.id);
    let key = format!("{own}/key");
    server
        .delete(&own, Some(&alice))
        .await
        .err(404, "NOT_FOUND");
    server
        .put(&key, Some(&alice), keys(11))
        .await
        .err(404, "NOT_FOUND");
    let seen = server.get("/users/@me/bots", Some(&alice)).await.ok();
    assert_eq!(seen, json!([]));
}

#[tokio::test]
async fn a_new_key_or_a_disabled_owner_stops_the_program() {
    let server = start("bots-stop", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let bot = new_bot(&server, &alice, "dicey", 9).await;
    let (mut ws, _) = server.identify(&bot.token).await;
    let key = format!("/users/@me/bots/{}/key", bot.id);
    let mut bare = keys(10);
    bare["device"].as_object_mut().unwrap().remove("vouch");
    server
        .put(&key, Some(&alice), bare)
        .await
        .err(400, "BAD_REQUEST");
    let token = server.put(&key, Some(&alice), keys(10)).await.ok()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    ws.closed().await;
    server
        .get("/bot", Some(&bot.token))
        .await
        .err(401, "UNAUTHORIZED");
    let (mut ws, _) = server.identify(&token).await;
    server
        .patch(
            &format!("/admin/users/{alice_id}"),
            Some(&owner),
            json!({ "disabled": true }),
        )
        .await
        .ok();
    ws.closed().await;
    server
        .get("/bot", Some(&token))
        .await
        .err(403, "ACCOUNT_DISABLED");
    let mut again = server.connect().await;
    again.send_identify(&token).await;
    again.closed().await;
}

#[tokio::test]
async fn the_host_decides_who_makes_bots() {
    let server = start_with("bots-host", RegistrationMode::Open, |state| {
        let bots = &mut state.config_mut().bots;
        bots.who_can_create = WhoMakesBots::Admins;
        bots.max_per_user = 1;
    })
    .await;
    let (owner, _, space) = server.owner().await;
    let (alice, _) = server.member(&owner, &space, "alice").await;
    let make = |who: &str, name: &str| {
        let (who, server) = (who.to_owned(), &server);
        let body = json!({ "name": name });
        async move { server.post("/users/@me/bots", Some(&who), body).await }
    };
    make(&alice, "one").await.err(403, "MISSING_PERMISSION");
    let bot = make(&owner, "one").await.ok();
    make(&owner, "two").await.err(400, "BAD_REQUEST");
    let own = format!("/users/@me/bots/{}", bot["user"]["id"].as_str().unwrap());
    server.delete(&own, Some(&owner)).await.ok();
    make(&owner, "two").await.ok();
}

#[tokio::test]
async fn commands_are_checked_and_shown_to_members() {
    let server = start("bots-commands", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    add(&server, &owner, &space, &bot).await;
    let (mut ws, _) = server.identify(&owner).await;
    let say = |commands: Value| {
        let body = json!({ "commands": commands });
        server.put("/bot/commands", Some(&bot.token), body)
    };
    say(json!([{ "name": "Not OK" }]))
        .await
        .err(400, "VALIDATION_FAILED");
    say(json!([{ "name": "roll", "description": "Rolls a die" }]))
        .await
        .ok();
    assert_eq!(
        event(&mut ws, "space_bots_update").await["space_id"],
        json!(space)
    );
    let listed = server
        .get(&format!("/spaces/{space}/bots"), Some(&owner))
        .await
        .ok();
    assert_eq!(listed[0]["commands"][0]["name"], "roll");
}

#[tokio::test]
async fn a_bot_gone_wild_is_held_back() {
    let server = start_with("bots-wild", RegistrationMode::Open, |state| {
        state.config_mut().limits.messages_per_5s = 3;
        state.config_mut().limits.actions_per_minute = 20;
    })
    .await;
    let (owner, owner_id, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    first_key(&server, &owner, &owner_id, &general).await;
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    add(&server, &owner, &space, &bot).await;
    let messages = format!("/bot/channels/{general}/messages");
    let say = |body: Value| server.post(&messages, Some(&bot.token), body);
    let mut huge = post(Some(1));
    huge["e2ee"]["ciphertext"] = json!("A".repeat(300_000));
    let refused = say(huge).await.status.as_u16();
    assert!((400..500).contains(&refused), "a huge message: {refused}");
    let mut last = 200;
    for _ in 0..5 {
        last = say(post(Some(1))).await.status.as_u16();
    }
    assert_eq!(last, 429, "a flood of messages");
    let mut last = 200;
    for i in 0..21 {
        let commands = json!({ "commands": [{ "name": format!("c{i}"), "description": "x" }] });
        let said = server.put("/bot/commands", Some(&bot.token), commands);
        last = said.await.status.as_u16();
    }
    assert_eq!(last, 429, "a flood of commands");
    // People go on as before.
    server.get("/users/@me", Some(&owner)).await.ok();
}

/// The first word on a channel's letterbox stands: a member can't swap it for their own and have
/// bots' answers sealed to them. Only those who hold the server's reins can correct it.
#[tokio::test]
async fn a_letterbox_is_not_swapped() {
    let server = start("bots-letterbox", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let bot = new_bot(&server, &owner, "dicey", 9).await;
    add(&server, &owner, &space, &bot).await;
    first_key(&server, &owner, &owner_id, &general).await;
    let path = format!("/channels/{general}/letterbox");
    let say = |by: &str, key: &str, epoch: u32| json!({ "letterbox": { "epoch": epoch, "key": key }, "user_id": by, "device": "d", "sig": "s" });
    let shown = async || {
        let me = server.get("/bot", Some(&bot.token)).await.ok();
        me["spaces"][0]["channels"][0]["letterbox"]["letterbox"]["key"].clone()
    };
    server
        .put(&path, Some(&alice), say(&alice_id, "hers", 1))
        .await
        .ok();
    assert_eq!(shown().await, "box");
    server
        .put(&path, Some(&alice), say(&owner_id, "hers", 1))
        .await
        .err(400, "VALIDATION_FAILED");
    server
        .put(&path, Some(&owner), say(&owner_id, "right", 2))
        .await
        .err(409, "CONFLICT");
    server
        .put(&path, Some(&owner), say(&owner_id, "right", 1))
        .await
        .ok();
    assert_eq!(shown().await, "right");
}

fn may(permissions: Permissions, joins: bool, moderation: bool) -> Value {
    json!({
        "permissions": common::bits(permissions),
        "hears": { "joins": joins, "moderation": moderation },
    })
}

const MODERATES: Permissions = Permissions::KICK_MEMBERS.union(Permissions::BAN_MEMBERS);

#[tokio::test]
async fn a_bot_moderates_only_as_far_as_whoever_added_it() {
    let server = start("bots-moderate", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let (helper, helper_id) = server.member(&owner, &space, "helper").await;
    let (_, alice) = server.member(&owner, &space, "alice").await;
    let bot = new_bot(&server, &helper, "guard", 9).await;
    let there = format!("/spaces/{space}/bots/{}", bot.id);
    let rights = Permissions::MANAGE_SPACE | Permissions::KICK_MEMBERS;
    let role = server
        .post(
            &format!("/spaces/{space}/roles"),
            Some(&owner),
            json!({ "name": "helpers", "permissions": common::bits(rights) }),
        )
        .await
        .ok()["id"]
        .clone();
    let roles = |ids: Value| {
        let path = format!("/spaces/{space}/members/{helper_id}");
        let (server, owner) = (&server, &owner);
        async move {
            (server.patch(&path, Some(owner), json!({ "role_ids": ids })))
                .await
                .ok()
        }
    };
    roles(json!([role])).await;
    // Not what the helper may not do either.
    let res = server
        .put(&there, Some(&helper), may(MODERATES, false, false))
        .await;
    assert_eq!(res.status, 403);
    let res = server
        .put(&there, Some(&helper), may(rights, false, false))
        .await;
    assert_eq!(res.status, 400, "no bot can manage a server: {}", res.body);
    let res = server
        .put(
            &there,
            Some(&helper),
            may(Permissions::empty(), false, true),
        )
        .await;
    assert_eq!(res.status, 403, "the helper cannot see the audit log");
    let kicks = may(Permissions::KICK_MEMBERS, true, false);
    server.put(&there, Some(&helper), kicks).await.ok();

    let token = Some(bot.token.as_str());
    let member = |who: &str| format!("/bot/spaces/{space}/members/{who}");
    for (who, why) in [
        (&owner_id, "the owner"),
        (&helper_id, "whoever added it"),
        (&bot.id, "itself"),
    ] {
        let res = server.delete(&member(who), token).await;
        assert!(
            res.status == 400 || res.status == 403,
            "{why}: {}",
            res.body
        );
        let res = server
            .put(
                &format!("{}/timeout", member(who)),
                token,
                json!({ "seconds": 60 }),
            )
            .await;
        assert_eq!(res.status, 403, "{why}: {}", res.body);
    }
    let ban = format!("/bot/spaces/{space}/bans/{alice}");
    assert_eq!(server.put(&ban, token, json!({})).await.status, 403);
    let timeout = format!("{}/timeout", member(&alice));
    let minute = json!({ "seconds": 60 });
    assert_eq!(
        server.put(&timeout, token, minute.clone()).await.status,
        204
    );
    // The helper loses the right, and the bot with them.
    roles(json!([])).await;
    assert_eq!(server.put(&timeout, token, minute).await.status, 403);
    assert_eq!(server.delete(&member(&alice), token).await.status, 403);
    // The owner takes it over.
    server
        .put(&there, Some(&owner), may(MODERATES, false, false))
        .await
        .ok();
    assert_eq!(server.delete(&member(&alice), token).await.status, 204);
    let reason = json!({ "reason": "spam" });
    assert_eq!(server.put(&ban, token, reason).await.status, 204);
    assert_eq!(server.delete(&ban, token).await.status, 204);
    // Never itself, nor the one it is held to.
    let own = format!("/bot/spaces/{space}/bans/{}", bot.id);
    assert_eq!(server.put(&own, token, json!({})).await.status, 400);
    let own = format!("/bot/spaces/{space}/bans/{owner_id}");
    assert_eq!(server.put(&own, token, json!({})).await.status, 400);
    // All of it is in the log as the bot's.
    let log = server
        .get(&format!("/spaces/{space}/audit-log"), Some(&owner))
        .await
        .ok()
        .to_string();
    for action in [
        "member_kick",
        "member_ban",
        "member_unban",
        "member_timeout",
    ] {
        assert!(log.contains(action), "{action} is missing: {log}");
    }
    assert!(log.contains(&bot.id));
    // Another server is not its business.
    let other = server
        .post("/spaces", Some(&owner), json!({ "name": "Other" }))
        .await
        .ok();
    let id = other["space"]["id"].as_str().or(other["id"].as_str());
    let path = format!("/bot/spaces/{}/members/{alice}", id.unwrap());
    assert_eq!(server.delete(&path, token).await.status, 404);
}

#[tokio::test]
async fn a_bot_hears_only_what_was_ticked() {
    let server = start("bots-hear", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let deaf = new_bot(&server, &owner, "deaf", 8).await;
    add(&server, &owner, &space, &deaf).await;
    let bot = new_bot(&server, &owner, "greeter", 9).await;
    let there = format!("/spaces/{space}/bots/{}", bot.id);
    let ticks = may(Permissions::empty(), true, false);
    let put = server.put(&there, Some(&owner), ticks).await.ok();
    assert_eq!(put["hears"], json!({ "joins": true, "moderation": false }));
    let (mut hears, _) = server.identify(&bot.token).await;
    let (mut silent, _) = server.identify(&deaf.token).await;

    let (_, alice) = server.member(&owner, &space, "alice").await;
    let came = event(&mut hears, "bot_event").await;
    assert_eq!(came["what"], "joined");
    assert_eq!(came["user"]["id"], json!(alice));
    assert_eq!(came["space_id"], json!(space));
    // A kick is only a leaving, for a bot that hears no moderation.
    let member = format!("/spaces/{space}/members/{alice}");
    server.delete(&member, Some(&owner)).await;
    assert_eq!(event(&mut hears, "bot_event").await["what"], "left");

    let ticks = may(Permissions::empty(), false, true);
    server.put(&there, Some(&owner), ticks).await.ok();
    let (_, bob) = server.member(&owner, &space, "bob").await;
    let timeout = format!("/spaces/{space}/members/{bob}/timeout");
    server
        .put(&timeout, Some(&owner), json!({ "seconds": 90 }))
        .await;
    let ban = format!("/spaces/{space}/bans/{bob}");
    server
        .put(&ban, Some(&owner), json!({ "reason": "spam" }))
        .await;
    server.delete(&ban, Some(&owner)).await;
    let held = event(&mut hears, "bot_event").await;
    assert_eq!(
        (&held["what"], &held["seconds"]),
        (&json!("timed_out"), &json!(90))
    );
    assert_eq!(held["by"]["id"], json!(owner_id));
    let banned = event(&mut hears, "bot_event").await;
    assert_eq!(
        (&banned["what"], &banned["reason"]),
        (&json!("banned"), &json!("spam"))
    );
    assert_eq!(event(&mut hears, "bot_event").await["what"], "unbanned");
    // The other one heard nothing of all this.
    silent.assert_silent(300).await;
}

/// A key for each of `to`, handed over by `by`.
fn handed(by: &str, epoch: u32, to: &[(&str, &str)]) -> Value {
    let keys: Vec<Value> = to
        .iter()
        .map(|(user, device)| {
            json!({
                "epoch": epoch, "user_id": user, "device": device, "sender_id": by,
                "sender_device": "d", "eph": "e", "key": "k", "sig": "s",
            })
        })
        .collect();
    json!({ "epoch": epoch, "keys": keys })
}

async fn only_told_to_look_again(ws: &mut Ws) {
    let quiet = std::time::Duration::from_millis(300);
    while let Ok(event) = tokio::time::timeout(quiet, ws.next_event()).await {
        assert_eq!(event["op"], "bot_update", "{event}");
    }
}

#[tokio::test]
async fn a_bot_reads_only_what_it_was_let_read_and_nothing_from_before() {
    let server = start("bots-read", RegistrationMode::Open).await;
    let (owner, owner_id, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let bot = new_bot(&server, &owner, "filter", 9).await;
    add(&server, &owner, &space, &bot).await;
    let token = Some(bot.token.as_str());
    let old = server.send_message(&alice, &general, "from before").await;
    first_key(&server, &owner, &owner_id, &general).await;
    let device = format!("{:032x}", 9);
    let me = [(owner_id.as_str(), "d")];
    let both = [(owner_id.as_str(), "d"), (bot.id.as_str(), device.as_str())];

    // No app hands a bot a key that nobody let in: not one that knows bots, nor an older one.
    let members = format!("/channels/{general}/keys/members");
    let may_read = server.get(&members, Some(&alice)).await.ok();
    assert!(!may_read.to_string().contains(&bot.id), "{may_read}");
    let keys = format!("/channels/{general}/keys");
    let hand = |epoch| handed(&owner_id, epoch, &both);
    let res = server.put(&keys, Some(&owner), hand(1)).await;
    assert_eq!(res.status, 400, "{}", res.body);
    let epochs = format!("{keys}/epochs");
    let res = server.post(&epochs, Some(&owner), hand(2)).await;
    assert_eq!(res.status, 400, "{}", res.body);
    let mine = format!("/bot/channels/{general}/keys?device={device}");
    assert_eq!(server.get(&mine, token).await.status, 404);

    let reading = format!("/channels/{general}/bots/{}/reading", bot.id);
    let own = handed(&alice_id, 2, &[(&alice_id, "d"), (&bot.id, &device)]);
    server
        .put(&reading, Some(&alice), own)
        .await
        .err(403, "MISSING_PERMISSION");
    let without = handed(&owner_id, 2, &me);
    let res = server.put(&reading, Some(&owner), without).await;
    assert_eq!(res.status, 400, "{}", res.body);
    // Only with a key of its own.
    let res = server.put(&reading, Some(&owner), hand(1)).await;
    assert_eq!(res.status, 409, "{}", res.body);
    let nobody = format!("/channels/{general}/bots/{alice_id}/reading");
    assert_eq!(server.put(&nobody, Some(&owner), hand(2)).await.status, 404);
    let res = server.put(&reading, Some(&owner), hand(2)).await;
    assert_eq!(res.status, 204, "{}", res.body);

    // Everyone sees that it reads, and it gets that one key, whoever would give it more.
    let bots = format!("/spaces/{space}/bots");
    let shown = async |by: &str| server.get(&bots, Some(by)).await.ok()[0]["reads"].clone();
    assert_eq!(shown(&alice).await, json!([general]));
    server
        .put(&keys, Some(&owner), handed(&owner_id, 1, &both))
        .await
        .ok();
    let got = server.get(&mine, token).await.ok();
    assert_eq!(got["keys"].as_array().unwrap().len(), 1, "{got}");
    assert_eq!(got["keys"][0]["epoch"], 2);
    let whereabouts = server.get("/bot", token).await.ok();
    assert_eq!(whereabouts["spaces"][0]["channels"][0]["reads"], true);

    let (mut ws, _) = server.identify(&bot.token).await;
    let path = format!("/channels/{general}/messages");
    let old_id = old["id"].as_str().unwrap();
    let pin = format!("/channels/{general}/pins/{old_id}");
    server.put(&pin, Some(&owner), json!({})).await;
    let body = json!({ "content": "new", "nonce": common::nonce(), "reply_to_id": old_id });
    let new = server.post(&path, Some(&alice), body).await.ok();
    let read = event(&mut ws, "bot_read").await;
    assert_eq!(
        (&read["what"], &read["keys_of"]),
        (&json!("written"), &json!(general))
    );
    assert_eq!(read["message"]["content"], "new");
    // It is told what is new, not what that answers.
    assert!(!read.to_string().contains("from before"), "{read}");
    let can: u64 = read["permissions"].as_str().unwrap().parse().unwrap();
    assert!(Permissions::from_bits_retain(can).contains(Permissions::SEND_MESSAGES));
    let one = format!("{path}/{}", new["id"].as_str().unwrap());
    let edit = json!({ "content": "newer" });
    server.patch(&one, Some(&alice), edit).await.ok();
    let read = event(&mut ws, "bot_read").await;
    assert_eq!(
        (&read["what"], &read["message"]["content"]),
        (&json!("edited"), &json!("newer"))
    );
    // Deleting takes the right to, also here.
    let theirs = format!("/bot{one}");
    assert_eq!(server.delete(&theirs, token).await.status, 403);
    let there = format!("/spaces/{space}/bots/{}", bot.id);
    let deletes = may(
        Permissions::MANAGE_MESSAGES | Permissions::SEND_MESSAGES,
        false,
        false,
    );
    server.put(&there, Some(&owner), deletes).await.ok();
    assert_eq!(server.delete(&theirs, token).await.status, 204);
    let read = event(&mut ws, "bot_read").await;
    assert_eq!(
        (&read["what"], &read["messages"]),
        (&json!("deleted"), &json!([new["id"]]))
    );
    // What the bot itself writes does not come back to it.
    let say = format!("/bot{path}");
    server.post(&say, token, post(Some(2))).await.ok();
    // Another channel stays closed, also to its deleting.
    let made = server
        .post(
            &format!("/spaces/{space}/channels"),
            Some(&owner),
            json!({ "kind": "text", "name": "other" }),
        )
        .await
        .ok();
    let other = made["id"].as_str().unwrap();
    let there_too = server.send_message(&alice, other, "elsewhere").await;
    let path = format!(
        "/bot/channels/{other}/messages/{}",
        there_too["id"].as_str().unwrap()
    );
    assert_eq!(server.delete(&path, token).await.status, 404);
    only_told_to_look_again(&mut ws).await;

    // Taken back: nothing more reaches it, and the next one to write has to make a new key.
    let state = format!("{keys}?device=d");
    let stale = async || server.get(&state, Some(&owner)).await.ok()["rotate_needed"].clone();
    assert_eq!(stale().await, false);
    assert_eq!(server.delete(&reading, Some(&alice)).await.status, 403);
    server.delete(&reading, Some(&owner)).await.ok();
    assert_eq!(stale().await, true);
    assert_eq!(shown(&alice).await, Value::Null);
    assert_eq!(server.get(&mine, token).await.status, 404);
    assert_eq!(server.put(&keys, Some(&owner), hand(2)).await.status, 400);
    server.send_message(&alice, &general, "private again").await;
    only_told_to_look_again(&mut ws).await;
}

#[tokio::test]
async fn reading_ends_with_whoever_allowed_it_and_with_the_bots_key() {
    let server = start("bots-read-ends", RegistrationMode::Open).await;
    let (owner, _, space) = server.owner().await;
    let general = server.channel_id(&space, "general");
    let (alice, alice_id) = server.member(&owner, &space, "alice").await;
    let manage = Permissions::MANAGE_SPACE.bits();
    let role = server.role(&owner, &space, "keeper", manage).await;
    server.assign(&owner, &space, &alice_id, &[&role]).await;
    let bot = new_bot(&server, &alice, "log", 9).await;
    add(&server, &alice, &space, &bot).await;
    let token = Some(bot.token.as_str());
    let device = format!("{:032x}", 9);
    let reading = format!("/channels/{general}/bots/{}/reading", bot.id);
    let to = [(alice_id.as_str(), "d"), (bot.id.as_str(), device.as_str())];
    let mine = format!("/bot/channels/{general}/keys?device={device}");
    server
        .put(&reading, Some(&alice), handed(&alice_id, 1, &to))
        .await
        .ok();
    server.get(&mine, token).await.ok();
    // Alice no longer manages the server, so nobody stands for it any more.
    server.assign(&owner, &space, &alice_id, &[]).await;
    assert_eq!(server.get(&mine, token).await.status, 404);
    server.assign(&owner, &space, &alice_id, &[&role]).await;
    server.get(&mine, token).await.ok();
    // Nor does it go on in a channel she can't see.
    let everyone = format!("/channels/{general}/overrides/{space}");
    let deny = json!({ "allow": "0", "deny": common::bits(Permissions::VIEW_CHANNEL) });
    server.put(&everyone, Some(&owner), deny).await.ok();
    assert_eq!(server.get(&mine, token).await.status, 404);
    server.delete(&everyone, Some(&owner)).await.ok();
    server.get(&mine, token).await.ok();
    // A new bot key was never let in.
    let key = format!("/users/@me/bots/{}/key", bot.id);
    let token = server.put(&key, Some(&alice), keys(10)).await.ok()["token"].clone();
    let token = token.as_str();
    assert_eq!(server.get(&mine, token).await.status, 404);
    let bots = format!("/spaces/{space}/bots");
    let list = server.get(&bots, Some(&alice)).await.ok();
    assert_eq!(list[0]["reads"], Value::Null);
}
