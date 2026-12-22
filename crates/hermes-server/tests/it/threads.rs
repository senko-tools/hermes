//! Threads: started from a message, counted, seen by whoever sees the channel, and gone with it.

use crate::common;

use common::start;
use hermes_server::config::RegistrationMode;
use serde_json::{Value, json};

#[tokio::test]
async fn threads_live_and_go_with_their_channel() {
    let server = start("threads", RegistrationMode::Open).await;
    let (owner, ..) = server.owner().await;
    let space = server
        .post("/spaces", Some(&owner), json!({ "name": "Foxes" }))
        .await
        .ok();
    let id = space["space"]["id"].as_str().unwrap().to_owned();
    let general = space["channels"][0]["id"].as_str().unwrap().to_owned();
    let (alice, _) = server.member(&owner, &id, "alice").await;
    let (bob, _) = server.register("bob", None).await;
    let root = server.send_message(&alice, &general, "Dinner plans").await;
    let root = root["id"].as_str().unwrap().to_owned();
    let open = format!("/channels/{general}/messages/{root}/thread");

    server
        .post(&open, Some(&bob), json!({}))
        .await
        .err(404, "NOT_FOUND");
    let thread = server.post(&open, Some(&owner), json!({})).await.ok();
    assert_eq!(thread["channel"]["id"], json!(root));
    assert_eq!(thread["channel"]["parent_id"], json!(general));
    assert_eq!(thread["channel"]["kind"], "thread");
    assert_eq!(thread["messages"], 0);
    // The same one again, for anyone.
    let again = server.post(&open, Some(&alice), json!({})).await.ok();
    assert_eq!(again, thread);

    let reply = server.send_message(&owner, &root, "Stew").await;
    server.send_message(&alice, &root, "With carrots").await;
    server
        .get(&format!("/channels/{root}/messages"), Some(&bob))
        .await
        .err(404, "NOT_FOUND");
    let history = server
        .get(&format!("/channels/{general}/messages"), Some(&alice))
        .await
        .ok();
    let shown = history.as_array().unwrap();
    assert_eq!(shown.len(), 1, "replies stay out of the channel");
    assert_eq!(shown[0]["thread"]["messages"], 2);

    // Not among the channels, where older clients would list it.
    let (_ws, ready) = server.identify(&alice).await;
    let space = &ready["spaces"][0];
    let listed = |list: &str, id: &str| {
        let list = space[list].as_array().unwrap();
        list.iter()
            .any(|c| c["id"] == json!(id) || c["channel"]["id"] == json!(id))
    };
    assert!(!listed("channels", &root) && listed("threads", &root));

    let gone = server
        .delete(
            &format!(
                "/channels/{root}/messages/{}",
                reply["id"].as_str().unwrap()
            ),
            Some(&owner),
        )
        .await;
    assert_eq!(gone.status, 204);
    let list = server
        .get(&format!("/channels/{general}/threads"), Some(&alice))
        .await
        .ok();
    assert_eq!(list[0]["thread"]["messages"], 1);
    assert_eq!(list[0]["root"]["content"], "Dinner plans");

    // A thread is no channel to change, nor to start another in.
    let refused = server
        .patch(
            &format!("/channels/{root}"),
            Some(&owner),
            json!({ "name": "x" }),
        )
        .await;
    refused.err(400, "BAD_REQUEST");
    let inside = server.send_message(&owner, &root, "Again").await;
    let inside = inside["id"].as_str().unwrap();
    server
        .post(
            &format!("/channels/{root}/messages/{inside}/thread"),
            Some(&owner),
            json!({}),
        )
        .await
        .err(400, "BAD_REQUEST");

    // Hiding the channel hides its threads.
    let deny = json!({ "allow": "0", "deny": "1" });
    let view = hermes_proto::permissions::Permissions::VIEW_CHANNEL.bits();
    let mut deny = deny;
    deny["deny"] = Value::String(view.to_string());
    let hidden = server
        .put(
            &format!("/channels/{general}/overrides/{id}"),
            Some(&owner),
            deny,
        )
        .await;
    assert!(hidden.status.is_success(), "{hidden:?}");
    server
        .get(&format!("/threads/{root}"), Some(&alice))
        .await
        .err(404, "NOT_FOUND");
    server
        .get(&format!("/threads/{root}"), Some(&owner))
        .await
        .ok();

    let gone = server
        .delete(&format!("/channels/{general}"), Some(&owner))
        .await;
    assert_eq!(gone.status, 204);
    server
        .get(&format!("/threads/{root}"), Some(&owner))
        .await
        .err(404, "NOT_FOUND");
}
