//! A server's own emoji: who may change them, what a name and picture may be, reactions with them,
//! and that their pictures stay.

use crate::common;

use common::start;
use hermes_server::config::RegistrationMode;
use serde_json::json;

fn png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(32, 32, image::Rgb([200, 120, 20]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[tokio::test]
async fn emoji_are_added_renamed_used_and_removed() {
    let server = start("emojis", RegistrationMode::Open).await;
    let (owner, ..) = server.owner().await;
    let (bob, _) = server.register("bob", None).await;
    let space = server
        .post("/spaces", Some(&owner), json!({ "name": "Foxes" }))
        .await
        .ok();
    let id = space["space"]["id"].as_str().unwrap().to_owned();
    let general = space["channels"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(space["emojis"], json!([]));
    let (alice, _) = server.member(&owner, &id, "alice").await;

    let path = format!("/spaces/{id}/emojis");
    let upload = |token: String| {
        let server = &server;
        async move {
            let file = server.upload(&token, "fox.png", "image/png", png()).await;
            file.ok()["id"].as_str().unwrap().to_owned()
        }
    };
    let picture = upload(owner.clone()).await;
    let body = |name: &str, picture: &str| json!({ "name": name, "picture_id": picture });

    let theirs = upload(alice.clone()).await;
    let refused = server.post(&path, Some(&alice), body("fox", &theirs)).await;
    refused.err(403, "MISSING_PERMISSION");
    for (name, picture) in [("Fox", &picture), ("f", &picture), ("fox", &theirs)] {
        let refused = server.post(&path, Some(&owner), body(name, picture)).await;
        refused.err(400, "VALIDATION_FAILED");
    }
    let fox = server
        .post(&path, Some(&owner), body("fox", &picture))
        .await;
    assert_eq!(fox.ok(), json!({ "id": picture, "name": "fox" }));
    // Neither the name nor the picture twice.
    let other = upload(owner.clone()).await;
    for (name, picture) in [("fox", &other), ("fox2", &picture)] {
        let refused = server.post(&path, Some(&owner), body(name, picture)).await;
        refused.err(400, "VALIDATION_FAILED");
    }

    // Its picture is for everyone, also outside the server.
    let file = format!("/attachments/{picture}/emoji");
    assert_eq!(server.get_raw(&file, Some(&bob)).await.status(), 200);

    // Reacting: by those in the server, by its name.
    let message = server.send_message(&owner, &general, "hello").await;
    let message = message["id"].as_str().unwrap();
    let react = |name: &str| {
        format!("/channels/{general}/messages/{message}/reactions/%3C%3A{name}%3A{picture}%3E")
    };
    let ok = server.put(&react("fox"), Some(&alice), json!(null)).await;
    ok.ok();
    let wrong = server.put(&react("cat"), Some(&alice), json!(null)).await;
    wrong.err(400, "VALIDATION_FAILED");

    let one = format!("{path}/{picture}");
    let renamed = server
        .patch(&one, Some(&owner), json!({ "name": "vixen" }))
        .await;
    assert_eq!(renamed.ok()["name"], "vixen");
    server
        .patch(&one, Some(&alice), json!({ "name": "nope" }))
        .await
        .err(403, "MISSING_PERMISSION");
    // It is in what a new member gets.
    let (carol, _) = server.member(&owner, &id, "carol").await;
    let (_ws, ready) = server.identify(&carol).await;
    assert_eq!(ready["spaces"][0]["emojis"][0]["name"], "vixen");

    server.delete(&one, Some(&owner)).await.ok();
    server
        .delete(&one, Some(&owner))
        .await
        .err(404, "NOT_FOUND");
    assert_eq!(server.get_raw(&file, Some(&bob)).await.status(), 404);
}
