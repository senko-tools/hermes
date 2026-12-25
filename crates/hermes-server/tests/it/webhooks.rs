//! Feed channels: webhooks post in them, people don't.

use crate::common;

use common::start;
use hermes_proto::permissions::Permissions;
use hermes_server::config::RegistrationMode;
use serde_json::json;

#[tokio::test]
async fn webhooks_post_in_feed_channels_where_nobody_else_writes() {
    let server = start("webhooks", RegistrationMode::Open).await;
    let (owner, ..) = server.owner().await;
    let space = server
        .post("/spaces", Some(&owner), json!({ "name": "Foxes" }))
        .await
        .ok();
    let id = space["space"]["id"].as_str().unwrap().to_owned();
    let general = space["channels"][0]["id"].as_str().unwrap().to_owned();
    let (alice, _) = server.member(&owner, &id, "alice").await;
    let feed = server
        .post(
            &format!("/spaces/{id}/channels"),
            Some(&owner),
            json!({ "kind": "feed", "name": "builds" }),
        )
        .await
        .ok();
    assert_eq!(feed["kind"], "feed");
    let feed = feed["id"].as_str().unwrap().to_owned();
    let hooks = format!("/channels/{feed}/webhooks");
    let named = json!({ "name": "CI" });

    let wrong = format!("/channels/{general}/webhooks");
    server
        .post(&wrong, Some(&owner), named.clone())
        .await
        .err(400, "BAD_REQUEST");
    server
        .post(&hooks, Some(&alice), named.clone())
        .await
        .err(403, "MISSING_PERMISSION");
    let made = server.post(&hooks, Some(&owner), named).await.ok();
    let (hook, token) = (
        made["webhook"]["id"].as_str().unwrap().to_owned(),
        made["token"].as_str().unwrap().to_owned(),
    );
    // Its token never shows again.
    let listed = server.get(&hooks, Some(&owner)).await.ok();
    assert_eq!(listed[0]["name"], "CI");
    assert!(!listed.to_string().contains(&token));

    let post = |path: String, body| {
        let server = &server;
        async move { server.post(&path, None, body).await }
    };
    let address = format!("/webhooks/{hook}/{token}");
    post(format!("/webhooks/{hook}/wrong"), json!({ "content": "x" }))
        .await
        .err(404, "NOT_FOUND");
    post(address.clone(), json!({ "content": " " }))
        .await
        .err(400, "VALIDATION_FAILED");
    assert_eq!(
        post(
            address.clone(),
            json!({ "content": "Build done @everyone" })
        )
        .await
        .status,
        204
    );
    // Slack's form works too, and a post can name itself.
    let slack = json!({ "text": "Soup is ready", "username": "Kitchen" });
    assert_eq!(post(address.clone(), slack).await.status, 204);

    let messages = format!("/channels/{feed}/messages");
    let shown = server.get(&messages, Some(&alice)).await.ok();
    assert_eq!(shown[0]["content"], "Build done @everyone");
    assert_eq!(shown[0]["mentions"]["everyone"], json!(false));
    assert_eq!(shown[0]["author"]["id"], json!(hook));
    assert_eq!(shown[0]["author"]["username"], "CI");
    assert_eq!(shown[0]["webhook"], json!(true));
    assert_eq!(shown[1]["author"]["username"], "Kitchen");

    // Nobody writes there, not even whoever made the webhook, and a post can't be edited.
    let mine = json!({ "content": "hi", "nonce": "a" });
    server
        .post(&messages, Some(&owner), mine)
        .await
        .err(400, "BAD_REQUEST");
    let first = format!("{messages}/{}", shown[0]["id"].as_str().unwrap());
    server
        .patch(&first, Some(&owner), json!({ "content": "changed" }))
        .await
        .err(400, "BAD_REQUEST");
    let no_keys = format!("/channels/{feed}/keys?device=1");
    server
        .get(&no_keys, Some(&alice))
        .await
        .err(400, "BAD_REQUEST");

    // One made by someone who may not manage the channel any more stops working.
    let alice_id = server.get("/users/@me", Some(&alice)).await.ok()["id"].clone();
    let alice_id = alice_id.as_str().unwrap();
    let manage = Permissions::MANAGE_CHANNELS.bits();
    let role = server.role(&owner, &id, "Builders", manage).await;
    server.assign(&owner, &id, alice_id, &[&role]).await;
    let made = server
        .post(&hooks, Some(&alice), json!({ "name": "Alice's" }))
        .await
        .ok();
    let (hers, token) = (&made["webhook"]["id"], &made["token"]);
    let hers = format!(
        "/webhooks/{}/{}",
        hers.as_str().unwrap(),
        token.as_str().unwrap()
    );
    let sent = post(hers.clone(), json!({ "content": "x" })).await;
    assert_eq!(sent.status, 204);
    server.assign(&owner, &id, alice_id, &[]).await;
    post(hers, json!({ "content": "x" }))
        .await
        .err(403, "MISSING_PERMISSION");

    let gone = server
        .delete(&format!("{hooks}/{hook}"), Some(&owner))
        .await;
    assert_eq!(gone.status, 204);
    post(address, json!({ "content": "x" }))
        .await
        .err(404, "NOT_FOUND");
    let shown = server.get(&messages, Some(&alice)).await.ok();
    assert_eq!(shown[0]["author"]["username"], "CI");
}
