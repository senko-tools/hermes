//! Settings an instance admin changes while the server runs.

use hermes_server::config::RegistrationMode;
use serde_json::{Value, json};

use crate::common::start;

#[tokio::test]
async fn admins_change_settings_and_everyone_hears_of_it() {
    let server = start("live-settings", RegistrationMode::Open).await;
    let (owner, _, _) = server.owner().await;
    let (bob, bob_id) = server.register("bob", None).await;
    let path = "/admin/settings";
    server
        .get(path, Some(&bob))
        .await
        .err(403, "MISSING_PERMISSION");
    let set = |value: Value| json!({ "values": value });

    let (mut ws, _) = server.identify(&bob).await;
    let now = server
        .patch(
            path,
            Some(&owner),
            set(json!({ "limits.max_message_length": 5, "instance.name": "Kitchen" })),
        )
        .await
        .ok();
    assert_eq!(now["values"]["limits.max_message_length"], 5);
    assert_eq!(now["file_values"]["limits.max_message_length"], 4000);
    // What was not named stays.
    assert_eq!(now["registration_mode"], "open");
    let heard = ws.recv_op("instance_update").await["d"].clone();
    assert_eq!(heard["limits"]["max_message_length"], 5);
    assert_eq!(heard["name"], "Kitchen");
    let public = server.get("/instance", None).await.ok();
    assert_eq!(public["name"], "Kitchen");

    // The rules of the config file count, and all of it or nothing changes.
    let res = server
        .patch(
            path,
            Some(&owner),
            set(json!({ "limits.max_pins_per_channel": 3, "limits.invite_max_days": 1 })),
        )
        .await;
    assert_eq!(res.status.as_u16(), 400, "{:?}", res.body);
    let now = server.get(path, Some(&owner)).await.ok();
    assert_eq!(now["values"]["limits.max_pins_per_channel"], 500);
    for key in ["privacy.require_dm_encryption", "network.port"] {
        let res = server
            .patch(path, Some(&owner), set(json!({ key: 1 })))
            .await;
        assert_eq!(res.status.as_u16(), 400, "{key}");
    }

    // Admins change limits, but only owners what gets deleted.
    server
        .patch(
            &format!("/admin/users/{bob_id}"),
            Some(&owner),
            json!({ "instance_admin": true }),
        )
        .await
        .ok();
    let retention = set(json!({ "privacy.message_retention_days": 1 }));
    server
        .patch(path, Some(&bob), retention)
        .await
        .err(403, "MISSING_PERMISSION");
    server
        .patch(
            path,
            Some(&bob),
            set(json!({ "limits.max_pins_per_channel": 9 })),
        )
        .await
        .ok();

    // Null goes back to the file's; what is left is there after a restart.
    server
        .patch(
            path,
            Some(&owner),
            set(json!({ "limits.max_message_length": null })),
        )
        .await
        .ok();
    let again = hermes_server::state::AppState::load(server.state.file_config().clone())
        .await
        .unwrap();
    assert_eq!(again.config().limits.max_message_length, 4000);
    assert_eq!(again.config().limits.max_pins_per_channel, 9);
    assert_eq!(again.config().instance.name, "Kitchen");

    // An older app sends only what it knows.
    let old = json!({ "registration_mode": "closed", "delete_messages_on_removal": false });
    let now = server.patch(path, Some(&owner), old).await.ok();
    assert_eq!(now["registration_mode"], "closed");
    assert_eq!(now["values"]["limits.max_pins_per_channel"], 9);
}
