//! Polls: what they may be, voting, who sees what, and ending them.

use crate::common;

use common::start;
use hermes_server::config::RegistrationMode;
use serde_json::{Value, json};

#[tokio::test]
async fn polls_are_sent_voted_on_and_ended() {
    let server = start("polls", RegistrationMode::Open).await;
    let (owner, ..) = server.owner().await;
    let space = server
        .post("/spaces", Some(&owner), json!({ "name": "Foxes" }))
        .await
        .ok();
    let id = space["space"]["id"].as_str().unwrap().to_owned();
    let general = space["channels"][0]["id"].as_str().unwrap().to_owned();
    let (alice, _) = server.member(&owner, &id, "alice").await;
    let (bob, _) = server.register("bob", None).await;
    let messages = format!("/channels/{general}/messages");
    let send = |nonce: &str, poll: Value| {
        let body = json!({ "content": "Dinner?", "nonce": nonce, "poll": poll });
        server.post(&messages, Some(&alice), body)
    };

    let long = "x".repeat(101);
    for (nonce, poll) in [
        ("a", json!({ "count": 1, "options": ["Soup"] })),
        ("b", json!({ "count": 3, "options": ["Soup", "Stew"] })),
        ("c", json!({ "count": 2, "options": ["Soup", " "] })),
        ("d", json!({ "count": 2, "options": ["Soup", long] })),
        (
            "e",
            json!({ "count": 2, "options": ["Soup", "Stew"], "duration_secs": 0 }),
        ),
    ] {
        send(nonce, poll).await.err(400, "VALIDATION_FAILED");
    }
    let sent = send("f", json!({ "count": 2, "options": ["Soup", "Stew"] }))
        .await
        .ok();
    let message = sent["id"].as_str().unwrap().to_owned();
    assert_eq!(sent["poll"]["votes"], json!([0, 0]));
    assert_eq!(sent["poll"]["options"], json!(["Soup", "Stew"]));

    let votes = format!("{messages}/{message}/poll/votes");
    let vote = |token: &str, choices: Value| {
        let (server, votes, token) = (&server, &votes, token.to_owned());
        async move {
            let body = json!({ "choices": choices });
            server.put(votes, Some(&token), body).await
        }
    };
    vote(&bob, json!([0])).await.err(404, "NOT_FOUND");
    vote(&alice, json!([2])).await.err(400, "VALIDATION_FAILED");
    vote(&alice, json!([0, 1]))
        .await
        .err(400, "VALIDATION_FAILED");
    assert_eq!(vote(&alice, json!([0])).await.status, 204);
    assert_eq!(vote(&owner, json!([1])).await.status, 204);
    // Changed, not added.
    assert_eq!(vote(&alice, json!([1])).await.status, 204);
    let seen = |token: &str| {
        let (server, messages, token) = (&server, &messages, token.to_owned());
        async move {
            let all = server.get(messages, Some(&token)).await.ok();
            all.as_array().unwrap().last().unwrap()["poll"].clone()
        }
    };
    let poll = seen(&alice).await;
    assert_eq!(poll["votes"], json!([0, 2]));
    assert_eq!((&poll["voters"], &poll["mine"]), (&json!(2), &json!([1])));
    assert_eq!(vote(&alice, json!([])).await.status, 204);
    let poll = seen(&alice).await;
    assert_eq!((&poll["voters"], &poll["mine"]), (&json!(1), &json!([])));

    // The question people voted on stays as it was.
    let edit = json!({ "content": "Breakfast?" });
    let refused = server
        .patch(&format!("{messages}/{message}"), Some(&alice), edit)
        .await;
    refused.err(400, "BAD_REQUEST");

    let close = format!("{messages}/{message}/poll/close");
    let (carol, _) = server.member(&owner, &id, "carol").await;
    let refused = server.post(&close, Some(&carol), json!({})).await;
    refused.err(403, "MISSING_PERMISSION");
    assert_eq!(
        server.post(&close, Some(&alice), json!({})).await.status,
        204
    );
    vote(&alice, json!([0])).await.err(400, "BAD_REQUEST");
    assert_eq!(seen(&owner).await["mine"], json!([1]));

    // A deleted message takes its votes along.
    let gone = server
        .delete(&format!("{messages}/{message}"), Some(&alice))
        .await;
    assert_eq!(gone.status, 204);
    assert_eq!(seen(&owner).await, Value::Null);
}
