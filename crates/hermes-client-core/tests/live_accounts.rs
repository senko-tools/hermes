//! Accounts against a real `hermes-server` (#103): several accounts in one app (#100), a new
//! device getting the account's keys by a device link or the recovery key, and an account
//! restored within its deletion grace period (#87).

mod common;

use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::key_recovery::{KeyLinkView, LinkStage};
use hermes_client_core::proto::ErrorCode;
use hermes_client_core::proto::api::CreateInviteRequest;
use hermes_client_core::proto::e2ee::{KeyHandover, KeyPolicy};
use hermes_client_core::proto::id::Id;
use hermes_client_core::{Core, CoreError, CoreEvents, InstanceId, Store};

use common::{
    TestServer, channel_pair, core, draft, eventually, general, join, new_device, reads, say,
    sign_up, start, start_with, wait_for_window, wait_links, wait_status,
};

const PASSWORD: &str = "correct horse";

fn spaces_of(store: &Store, inst: &str) -> Vec<Id> {
    store
        .instance(inst)
        .map(|s| s.spaces.keys().copied().collect())
        .unwrap_or_default()
}

fn members_of(store: &Store, inst: &str, space: Id) -> Vec<Id> {
    store
        .instance(inst)
        .and_then(|s| s.spaces.get(&space))
        .map(|s| s.members.keys().copied().collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn two_accounts_in_one_app_each_see_their_own_and_hear_each_other() {
    let server = start("accounts-two").await;
    let (app, mut events) = core();
    let alice = sign_up(
        &server,
        &app,
        &mut events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let (shared, channel) = general(&app, &alice);
    let invite = app
        .rest(&alice)
        .unwrap()
        .create_invite(shared, &CreateInviteRequest::default())
        .await
        .unwrap();

    // The same app makes a second account on the same server, beside Alice's.
    let bob = sign_up(&server, &app, &mut events, "bob", Some(&invite.code)).await;
    assert_ne!(alice, bob);
    assert_eq!(app.status(&alice), ConnStatus::Connected);
    assert_eq!(app.status(&bob), ConnStatus::Connected);
    let alice_id = app.store().instance(&alice).unwrap().me_id().unwrap();
    let bob_id = app.store().instance(&bob).unwrap().me_id().unwrap();
    assert_ne!(alice_id, bob_id);

    // Each makes a space of their own: only its maker sees it.
    let alices = app
        .rest(&alice)
        .unwrap()
        .create_space("Alice's")
        .await
        .unwrap()
        .space
        .id;
    let bobs = app
        .rest(&bob)
        .unwrap()
        .create_space("Bob's")
        .await
        .unwrap()
        .space
        .id;
    eventually(&app, "each account sees its own spaces", |s| {
        let (a, b) = (spaces_of(s, &alice), spaces_of(s, &bob));
        a.len() == 2
            && a.contains(&shared)
            && a.contains(&alices)
            && b.len() == 2
            && b.contains(&shared)
            && b.contains(&bobs)
    })
    .await;
    eventually(&app, "both accounts see both members", |s| {
        members_of(s, &alice, shared).len() == 2 && members_of(s, &bob, shared).len() == 2
    })
    .await;

    // Alice writes in the shared space; it arrives on Bob's account in the same app, live.
    app.open_channel(&bob, channel).await.unwrap();
    app.open_channel(&alice, channel).await.unwrap();
    app.send_message(&alice, channel, draft("hello from the other account"))
        .unwrap();
    eventually(&app, "bob's account gets alice's message", |s| {
        s.instance(&bob)
            .and_then(|s| s.window(channel))
            .is_some_and(|w| {
                w.messages
                    .iter()
                    .any(|m| m.content == "hello from the other account" && m.author.id == alice_id)
            })
    })
    .await;

    // Signing Alice out leaves Bob connected and working.
    app.logout(&alice).await.unwrap();
    wait_status(&mut events, &alice, ConnStatus::LoggedOut).await;
    assert!(app.store().instance(&alice).is_none());
    assert_eq!(app.status(&bob), ConnStatus::Connected);
    assert_eq!(spaces_of(&app.store(), &bob).len(), 2);
    say(&app, &bob, channel, "still here").await;
    assert!(
        app.rest(&bob).unwrap().sessions().await.is_ok(),
        "bob's session is still good"
    );
    assert!(
        app.config().instance(&alice).is_some(),
        "the signed-out account stays in the config"
    );
}

/// Alice alone in a server whose channels are sealed and handed over only by approval, so a new
/// device of hers gets no channel keys by itself; she has written `text`.
async fn sealed_channel(server: &TestServer, text: &str) -> (Core, CoreEvents, InstanceId, Id) {
    let (alice, events, a, space, channel, _) = channel_pair(server).await;
    alice
        .set_space_key_policy(
            &a,
            space,
            KeyPolicy {
                handover: KeyHandover::Approved,
                new_members_read_history: true,
            },
        )
        .await
        .unwrap();
    say(&alice, &a, channel, text).await;
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    assert!(
        raw.iter().all(|m| m.content.is_empty() && m.e2ee.is_some()),
        "the server has only ciphertext"
    );
    (alice, events, a, channel)
}

/// A second device of `username` opens `channel` and cannot read `text` yet.
async fn unkeyed_device(
    server: &TestServer,
    username: &str,
    channel: Id,
    text: &str,
) -> (Core, CoreEvents, InstanceId) {
    let (device, events, inst) = new_device(server, username).await;
    device.open_channel(&inst, channel).await.unwrap();
    // Long enough for an automatic handover, were there one.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    device
        .load_history(
            &inst,
            channel,
            hermes_client_core::store::HistoryAnchor::Latest,
        )
        .await
        .unwrap();
    assert!(
        !reads(&device, &inst, channel, text),
        "the new device reads {text:?} before it has the keys"
    );
    (device, events, inst)
}

#[tokio::test]
async fn a_device_link_brings_the_keys_of_a_sealed_channel() {
    let server = start_with("accounts-link", true).await;
    let (alice, _a_events, a, channel) = sealed_channel(&server, "before the laptop").await;
    let (laptop, _l_events, l) =
        unkeyed_device(&server, "alice", channel, "before the laptop").await;

    let id = laptop.ask_for_keys(&l).await.unwrap();
    wait_links(&alice, &a, "the first device hears the request", |links| {
        links.iter().any(|v| v.id == id && !v.asking)
    })
    .await;
    alice.answer_key_link(&a, id).await.unwrap();
    let number = |links: &[KeyLinkView]| {
        links
            .iter()
            .find(|v| v.id == id)
            .and_then(|v| match &v.stage {
                LinkStage::Compare { number } => Some(number.clone()),
                _ => None,
            })
    };
    let on_laptop = wait_links(&laptop, &l, "the laptop shows a number", |l| {
        number(l).is_some()
    })
    .await;
    let on_first = wait_links(&alice, &a, "the first device shows a number", |l| {
        number(l).is_some()
    })
    .await;
    assert_eq!(number(&on_laptop), number(&on_first));
    alice.confirm_key_link(&a, id).await.unwrap();
    wait_links(&laptop, &l, "the keys arrive", |links| {
        links
            .iter()
            .any(|v| v.id == id && v.stage == LinkStage::Done)
    })
    .await;

    wait_for_window(&laptop, &l, channel, "before the laptop").await;
    // And the laptop writes what the first device reads.
    say(&laptop, &l, channel, "from the laptop").await;
    wait_for_window(&alice, &a, channel, "from the laptop").await;
}

#[tokio::test]
async fn a_recovery_key_brings_the_keys_of_a_sealed_channel() {
    let server = start_with("accounts-recovery", true).await;
    let (alice, _a_events, a, channel) = sealed_channel(&server, "kept by the key").await;
    let text = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &text).await.unwrap();
    assert!(alice.recovery_key_on(&a));

    // The first device is gone; a new one has only the recovery key.
    drop(alice);
    let (tablet, _t_events, t) = unkeyed_device(&server, "alice", channel, "kept by the key").await;
    assert!(
        tablet
            .restore_with_recovery_key(&t, &Core::new_recovery_key())
            .await
            .is_err(),
        "another key does not open the backup"
    );
    let new = tablet.restore_with_recovery_key(&t, &text).await.unwrap();
    assert!(new > 0, "the backup brought keys");
    wait_for_window(&tablet, &t, channel, "kept by the key").await;
    say(&tablet, &t, channel, "from the tablet").await;
}

#[tokio::test]
async fn a_deleted_account_signs_in_again_by_restoring_it() {
    let server = start("accounts-restore").await;
    let (alice, _a_events, a, space, channel, invite) = channel_pair(&server).await;
    let (bob, mut bob_events, b) = join(&server, &invite).await;
    let bob_id = bob.store().instance(&b).unwrap().me_id().unwrap();
    eventually(&alice, "alice sees bob join", |s| {
        members_of(s, &a, space).contains(&bob_id)
    })
    .await;
    bob.open_channel(&b, channel).await.unwrap();
    say(&bob, &b, channel, "before leaving").await;

    // A wrong password deletes nothing.
    assert!(
        bob.rest(&b)
            .unwrap()
            .delete_account("wrong".into(), false)
            .await
            .is_err()
    );
    assert_eq!(bob.status(&b), ConnStatus::Connected);

    let secret = bob.sign_in_secret(&b, PASSWORD).await.unwrap();
    bob.rest(&b)
        .unwrap()
        .delete_account(secret, false)
        .await
        .unwrap();
    wait_status(&mut bob_events, &b, ConnStatus::LoggedOut).await;
    eventually(&alice, "bob is gone from the space", |s| {
        !members_of(s, &a, space).contains(&bob_id)
    })
    .await;

    // Signing in as usual is refused, saying when the account goes for good.
    let refused = bob.login(&server.host, "bob", PASSWORD).await.unwrap_err();
    let CoreError::Rest(hermes_client_core::rest::Error::Api(api)) = &refused else {
        panic!("not an API error: {refused:?}");
    };
    assert_eq!(api.code, ErrorCode::AccountPendingDeletion);
    let deletes_at = api.deletes_at.expect("when it is deleted");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(deletes_at > now, "the grace period is still running");
    assert_ne!(bob.status(&b), ConnStatus::Connected);

    // Signing in with restore brings the account back, with its space and messages.
    let again = bob
        .sign_in(&server.host, "bob", PASSWORD, None, true)
        .await
        .unwrap();
    assert_eq!(again, b);
    wait_status(&mut bob_events, &b, ConnStatus::Connected).await;
    eventually(&bob, "bob has his space again", |s| {
        spaces_of(s, &b).contains(&space) && members_of(s, &b, space).contains(&bob_id)
    })
    .await;
    eventually(&alice, "alice sees bob back", |s| {
        members_of(s, &a, space).contains(&bob_id)
    })
    .await;
    assert_eq!(
        bob.store().instance(&b).unwrap().me_id(),
        Some(bob_id),
        "the same account, not a new one"
    );
    bob.open_channel(&b, channel).await.unwrap();
    wait_for_window(&bob, &b, channel, "before leaving").await;
    say(&bob, &b, channel, "back again").await;
    wait_for_window(&alice, &a, channel, "back again").await;

    // Signing in is ordinary again.
    bob.logout(&b).await.unwrap();
    bob.login(&server.host, "bob", PASSWORD).await.unwrap();
}
