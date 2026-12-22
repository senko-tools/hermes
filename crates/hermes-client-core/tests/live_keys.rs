//! Keys that must not get lost, and must arrive (round 56): the recovery backup with several
//! devices, and channel keys under every rule, against a real `hermes-server`.

mod common;

use std::time::Duration;

use hermes_client_core::channel_keys::{HISTORY_HIDDEN, TURNED_DOWN, WAITING_FOR_APPROVAL};
use hermes_client_core::proto::api::CreateChannelRequest;
use hermes_client_core::proto::e2ee::{KeyHandover, KeyPolicy, KeyRequest};
use hermes_client_core::proto::id::Id;
use hermes_client_core::store::HistoryAnchor;
use hermes_client_core::{Core, CoreEvents, InstanceId};

use common::{
    TestServer, WAIT, channel_pair, join, new_device, reads, say, start_with, wait_for_window,
};

/// Alice in a server whose channels need approval, so that no key reaches a new device by itself.
async fn approved(
    server: &TestServer,
    history: bool,
) -> (Core, CoreEvents, InstanceId, Id, Id, String) {
    let (alice, events, a, space, channel, invite) = channel_pair(server).await;
    alice
        .set_space_key_policy(
            &a,
            space,
            KeyPolicy {
                handover: KeyHandover::Approved,
                new_members_read_history: history,
            },
        )
        .await
        .unwrap();
    (alice, events, a, space, channel, invite)
}

/// Another encrypted channel with a key of its own.
async fn another_channel(core: &Core, inst: &str, space: Id, name: &str) -> Id {
    let channel = core
        .rest(inst)
        .unwrap()
        .create_channel(
            space,
            &serde_json::from_value::<CreateChannelRequest>(
                serde_json::json!({ "name": name, "kind": "text" }),
            )
            .unwrap(),
        )
        .await
        .unwrap()
        .id;
    common::eventually(core, "the new channel", |s| {
        s.instance(inst)
            .is_some_and(|s| s.channel(channel).is_some())
    })
    .await;
    core.open_channel(inst, channel).await.unwrap();
    channel
}

/// Until `core` has sent a backup later than `before` (what `backed_up_at` said then). Asks the
/// device, not the server, which limits how often a backup is read.
async fn wait_backup_after(core: &Core, inst: &str, before: Option<i64>) {
    // Long enough for a second try: a refused backup is sent again after 30 seconds.
    let deadline = tokio::time::Instant::now() + WAIT * 4;
    while core.backed_up_at(inst) <= before {
        assert!(tokio::time::Instant::now() < deadline, "no newer backup");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Lets the server's limit on key backups per account recover, and a backup that is about to
/// follow (5 seconds after a change) go out.
async fn breathe() {
    tokio::time::sleep(Duration::from_secs(7)).await;
}

/// The request of `user` that waits for `core`'s approval in `channel`.
async fn wait_request(core: &Core, inst: &str, channel: Id, user: Id) -> KeyRequest {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(request) = core
            .key_requests(inst)
            .into_iter()
            .find(|r| r.channel_id == channel && r.user_id == user)
        {
            return request;
        }
        assert!(tokio::time::Instant::now() < deadline, "no request came");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn me(core: &Core, inst: &str) -> Id {
    core.store().instance(inst).unwrap().me_id().unwrap()
}

/// Problem 1.
#[tokio::test]
async fn setting_up_a_recovery_key_on_a_new_device_keeps_the_backup_there_is() {
    let server = start_with("keys-setup-twice", true).await;
    let (alice, _ae, a, _, channel, _) = approved(&server, true).await;
    say(&alice, &a, channel, "worth keeping").await;
    let text = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &text).await.unwrap();
    drop(alice);

    let (tablet, _te, t) = new_device(&server, "alice").await;
    assert!(
        tablet
            .turn_on_recovery_key(&t, &Core::new_recovery_key())
            .await
            .is_err(),
        "a new key replaced a backup this device could not open"
    );
    tablet.restore_with_recovery_key(&t, &text).await.unwrap();
    tablet.open_channel(&t, channel).await.unwrap();
    wait_for_window(&tablet, &t, channel, "worth keeping").await;
}

/// Problem 2.
#[tokio::test]
async fn a_backup_keeps_the_keys_of_every_device() {
    let server = start_with("keys-merge", true).await;
    let (alice, _ae, a, space, channel, _) = approved(&server, true).await;
    say(&alice, &a, channel, "first").await;
    let text = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &text).await.unwrap();
    let (tablet, _te, t) = new_device(&server, "alice").await;
    tablet.restore_with_recovery_key(&t, &text).await.unwrap();

    // The tablet is switched off: it cannot put its keys back.
    tablet.logout(&t).await.unwrap();
    // The first device, which does not know the tablet's keys, backs up a new channel key.
    breathe().await;
    // Its backup follows 5 seconds after the key: one sent before then is from before the key.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let without = i64::try_from(now.as_millis()).unwrap() + 4_900;
    let second = another_channel(&alice, &a, space, "second").await;
    say(&alice, &a, second, "second").await;
    wait_backup_after(&alice, &a, Some(without)).await;

    // Both devices' own keys and both channels' keys are in it.
    let (phone, _pe, p) = new_device(&server, "alice").await;
    let new = phone.restore_with_recovery_key(&p, &text).await.unwrap();
    assert_eq!(
        new, 5,
        "two devices, the account itself and two channel keys"
    );
}

/// The backup follows a few seconds after a new key. Signing out before that loses nothing: the
/// key is also sealed for the account itself.
#[tokio::test]
async fn signing_out_before_the_backup_follows_loses_nothing() {
    let server = start_with("keys-sign-out", true).await;
    let (alice, _ae, a, space, channel, _) = approved(&server, true).await;
    say(&alice, &a, channel, "first").await;
    let text = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &text).await.unwrap();
    breathe().await;
    let second = another_channel(&alice, &a, space, "second").await;
    say(&alice, &a, second, "just before leaving").await;
    alice.logout(&a).await.unwrap();

    let (phone, _pe, p) = new_device(&server, "alice").await;
    phone.restore_with_recovery_key(&p, &text).await.unwrap();
    phone.open_channel(&p, second).await.unwrap();
    wait_for_window(&phone, &p, second, "just before leaving").await;
}

/// Problem 3.
#[tokio::test]
async fn an_old_recovery_key_does_not_come_back() {
    let server = start_with("keys-stale", true).await;
    let (alice, _ae, a, space, channel, _) = approved(&server, true).await;
    say(&alice, &a, channel, "first").await;
    let old = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &old).await.unwrap();
    let (tablet, _te, t) = new_device(&server, "alice").await;
    tablet.restore_with_recovery_key(&t, &old).await.unwrap();

    let new = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &new).await.unwrap();
    // Switched off, it cannot put its backup back.
    alice.logout(&a).await.unwrap();
    // The tablet still has the old key, and now something to back up.
    breathe().await;
    let second = another_channel(&tablet, &t, space, "second").await;
    say(&tablet, &t, second, "second").await;
    tokio::time::sleep(Duration::from_secs(9)).await;

    let (phone, _pe, p) = new_device(&server, "alice").await;
    phone
        .restore_with_recovery_key(&p, &new)
        .await
        .expect("the key written down last opens the backup");
    assert!(
        !tablet.recovery_key_on(&t),
        "the tablet dropped the old key"
    );
}

/// Problem 6.
#[tokio::test]
async fn a_new_key_in_an_approved_channel_skips_devices_nobody_approved() {
    let server = start_with("keys-approved-device", true).await;
    let (alice, _ae, a, _, channel, invite) = approved(&server, true).await;
    say(&alice, &a, channel, "hello").await;
    let (bob, _be, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    let request = wait_request(&alice, &a, channel, me(&bob, &b)).await;
    alice.approve_key_request(&a, &request).await.unwrap();
    wait_for_window(&bob, &b, channel, "hello").await;

    let (other, _oe, o) = new_device(&server, "bob").await;
    other.open_channel(&o, channel).await.unwrap();
    alice.restart_channel_key(&a, channel).await.unwrap();
    say(&alice, &a, channel, "only for approved devices").await;
    wait_for_window(&bob, &b, channel, "only for approved devices").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    other
        .load_history(&o, channel, HistoryAnchor::Latest)
        .await
        .unwrap();
    assert!(
        !reads(&other, &o, channel, "only for approved devices"),
        "a device nobody approved got the new key"
    );
}

/// Problem 7.
#[tokio::test]
async fn approving_lets_a_member_in_where_the_past_stays_hidden() {
    let server = start_with("keys-approved-hidden", true).await;
    let (alice, _ae, a, _, channel, invite) = approved(&server, false).await;
    say(&alice, &a, channel, "before bob").await;
    let (bob, _be, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    let request = wait_request(&alice, &a, channel, me(&bob, &b)).await;
    alice.approve_key_request(&a, &request).await.unwrap();
    say(&alice, &a, channel, "after approving bob").await;
    wait_for_window(&bob, &b, channel, "after approving bob").await;
    assert!(!reads(&bob, &b, channel, "before bob"));
}

/// Problem 4.
#[tokio::test]
async fn a_backup_that_failed_is_said_and_tried_again() {
    let server = start_with("keys-backup-retry", true).await;
    let (alice, _ae, a, _, channel, _) = approved(&server, true).await;
    alice
        .turn_on_recovery_key(&a, &Core::new_recovery_key())
        .await
        .unwrap();
    assert_eq!(alice.has_key_backup(&a), Some(true));
    let before = alice.backed_up_at(&a);
    say(&alice, &a, channel, "something to back up").await;
    // Uses up the server's limit, so that the backup a few seconds later fails.
    let deadline = tokio::time::Instant::now() + WAIT;
    while alice.backup_failing_since(&a).is_none() {
        assert!(tokio::time::Instant::now() < deadline, "it did not fail");
        let _ = alice.rest(&a).unwrap().key_backup().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while alice.backup_failing_since(&a).is_some() {
        assert!(tokio::time::Instant::now() < deadline, "not tried again");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(alice.backed_up_at(&a) > before);
}

/// Problem 8.
#[tokio::test]
async fn a_wrong_key_is_turned_down_and_someone_else_brings_the_right_one() {
    let server = start_with("keys-wrong", true).await;
    let (alice, _ae, a, _, channel, invite) = channel_pair(&server).await;
    say(&alice, &a, channel, "readable in the end").await;
    let (carol, mut carol_events) = common::core();
    let c = common::sign_up(&server, &carol, &mut carol_events, "carol", Some(&invite)).await;
    carol.open_channel(&c, channel).await.unwrap();
    wait_for_window(&carol, &c, channel, "readable in the end").await;
    carol.logout(&c).await.unwrap();

    // Whatever Alice's device hands to anyone from now on arrives broken.
    let broken = format!(
        "CREATE TRIGGER broken AFTER INSERT ON channel_keys WHEN NEW.sender_device = '{0}'
         BEGIN UPDATE channel_keys SET key = 'AAAA' WHERE channel_id = NEW.channel_id
           AND epoch = NEW.epoch AND user_id = NEW.user_id AND device_id = NEW.device_id; END",
        alice.my_device_id(&a).unwrap()
    );
    server._server.sql(broken).await;
    let (bob, _be, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    bob.load_history(&b, channel, HistoryAnchor::Latest)
        .await
        .unwrap();
    assert!(!reads(&bob, &b, channel, "readable in the end"));

    carol
        .login(&server.host, "carol", "correct horse")
        .await
        .unwrap();
    wait_for_window(&bob, &b, channel, "readable in the end").await;
}

/// The keys come while a device is only signed in, so nobody has to be online when its person
/// first opens a channel.
#[tokio::test]
async fn a_new_device_gets_its_keys_without_opening_the_channels() {
    let server = start_with("keys-sign-in", true).await;
    let (alice, _ae, a, space, channel, invite) = channel_pair(&server).await;
    say(&alice, &a, channel, "in general").await;
    let second = another_channel(&alice, &a, space, "second").await;
    say(&alice, &a, second, "in second").await;
    let (bob, _be, b) = join(&server, &invite).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    alice.logout(&a).await.unwrap();

    for (channel, text) in [(channel, "in general"), (second, "in second")] {
        bob.open_channel(&b, channel).await.unwrap();
        assert!(reads(&bob, &b, channel, text), "{text:?} at first sight");
    }
}

/// A device knows itself: its messages open for it even while the server does not list it yet.
#[tokio::test]
async fn my_own_message_opens_before_my_device_is_listed() {
    let server = start_with("keys-own-device", true).await;
    server
        ._server
        .sql(
            "CREATE TRIGGER unlisted BEFORE INSERT ON devices BEGIN SELECT RAISE(IGNORE); END"
                .into(),
        )
        .await;
    let (alice, mut events) = common::core();
    let a = common::sign_up(
        &server,
        &alice,
        &mut events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let (_, channel) = common::general(&alice, &a);
    alice.open_channel(&a, channel).await.unwrap();
    say(&alice, &a, channel, "my first words").await;
}

/// How many messages in the open channel stay closed, and the reason the last one gives.
fn closed(core: &Core, inst: &str, channel: Id) -> Option<String> {
    let store = core.store();
    let window = store.instance(inst)?.window(channel)?;
    let last = window
        .messages
        .iter()
        .rfind(|m| m.lock == hermes_client_core::proto::e2ee::MessageLock::NotForThisDevice)?;
    Some(last.content.clone())
}

async fn wait_reason(core: &Core, inst: &str, channel: Id, why: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while closed(core, inst, channel).as_deref() != Some(why) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never said {why:?}: {:?}",
            closed(core, inst, channel)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Problem 9: the current key is on its way, so "it doesn't share earlier messages" is wrong.
#[tokio::test]
async fn a_channel_that_hides_its_past_still_says_when_its_key_is_coming() {
    let server = start_with("keys-reason", true).await;
    let (alice, _ae, a, _, channel, invite) = approved(&server, false).await;
    say(&alice, &a, channel, "before bob").await;
    let (bob, _be, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    wait_reason(&bob, &b, channel, WAITING_FOR_APPROVAL).await;
    let request = wait_request(&alice, &a, channel, me(&bob, &b)).await;
    alice.approve_key_request(&a, &request).await.unwrap();
    wait_reason(&bob, &b, channel, HISTORY_HIDDEN).await;
}

#[tokio::test]
async fn someone_turned_down_is_told_and_can_ask_again() {
    let server = start_with("keys-turned-down", true).await;
    let (alice, _ae, a, _, channel, invite) = approved(&server, true).await;
    say(&alice, &a, channel, "for members").await;
    let (bob, _be, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    let request = wait_request(&alice, &a, channel, me(&bob, &b)).await;
    assert!(request.asked_at > 0);
    alice.decline_key_request(&a, &request).await.unwrap();
    assert!(alice.key_requests(&a).is_empty());
    wait_reason(&bob, &b, channel, TURNED_DOWN).await;

    bob.ask_for_channel_keys_again(&b, channel).await.unwrap();
    let request = wait_request(&alice, &a, channel, me(&bob, &b)).await;
    wait_reason(&bob, &b, channel, WAITING_FOR_APPROVAL).await;
    alice.approve_key_request(&a, &request).await.unwrap();
    wait_for_window(&bob, &b, channel, "for members").await;
}
