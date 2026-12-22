//! Easy sign-in (docs/e2ee.md): name and password are enough to read everything on a new device,
//! and the server never gets what opens it. Against a real `hermes-server`.

mod common;

use std::time::Duration;

use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::key_transfer::{KeyBundle, RecoveryKey};
use hermes_client_core::proto::api::{CreateInviteRequest, RegisterRequest};
use hermes_client_core::proto::e2ee::{KeyHandover, KeyPolicy, PutKeyBackup};
use hermes_client_core::proto::id::Id;
use hermes_client_core::rest::Rest;
use hermes_client_core::{Core, CoreError, CoreEvents, InstanceId, password};

use common::{
    TestServer, WAIT, core, general, reads, say, start_with, wait_for_window, wait_status,
};

const PASSWORD: &str = "correct horse";

/// A new account, the way the app makes one, with its keys safe on the server.
async fn sign_up(server: &TestServer, name: &str, invite: &str) -> (Core, CoreEvents, InstanceId) {
    let (core, mut events) = core();
    core.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let inst = core
        .register(&server.host, name, PASSWORD, Some(invite))
        .await
        .unwrap();
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    until(&core, &inst, "the first backup", |s| s.easy && s.here).await;
    wait_backup(&core, &inst).await;
    (core, events, inst)
}

async fn until(
    core: &Core,
    inst: &str,
    what: &str,
    f: impl Fn(hermes_client_core::key_backup::KeyStatus) -> bool,
) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !f(core.key_status(inst)) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out: {what}: {:?}",
            core.key_status(inst)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Until this device has sent a backup.
async fn wait_backup(core: &Core, inst: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while core.backed_up_at(inst).is_none() {
        assert!(tokio::time::Instant::now() < deadline, "no backup");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Until a backup later than the ones so far, for keys that just arrived.
async fn wait_next_backup(core: &Core, inst: &str) {
    let before = core.backed_up_at(inst);
    let deadline = tokio::time::Instant::now() + WAIT;
    while core.backed_up_at(inst) <= before {
        assert!(tokio::time::Instant::now() < deadline, "no new backup");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn device(
    server: &TestServer,
    name: &str,
    password: &str,
) -> Result<(Core, CoreEvents, InstanceId), CoreError> {
    let (core, mut events) = core();
    core.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let inst = core.login(&server.host, name, password).await?;
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    Ok((core, events, inst))
}

/// Alice, who owns the server, and Bob, with a DM between them.
struct Two {
    alice: Core,
    a: InstanceId,
    bob: Core,
    b: InstanceId,
    space: Id,
    channel: Id,
    dm: Id,
    _events: (CoreEvents, CoreEvents),
}

async fn two(server: &TestServer) -> Two {
    let (alice, ae, a) = sign_up(server, "alice", &server.setup_code).await;
    let (space, channel) = general(&alice, &a);
    let invite = alice
        .rest(&a)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap();
    let (bob, be, b) = sign_up(server, "bob", &invite.code).await;
    let bob_id = bob.store().instance(&b).unwrap().me_id().unwrap();
    let dm = alice
        .rest(&a)
        .unwrap()
        .create_dm(vec![bob_id])
        .await
        .unwrap()
        .id;
    common::eventually(&alice, "the DM", |s| {
        s.instance(&a).is_some_and(|s| s.dms.contains_key(&dm))
    })
    .await;
    Two {
        alice,
        a,
        bob,
        b,
        space,
        channel,
        dm,
        _events: (ae, be),
    }
}

#[tokio::test]
async fn name_and_password_read_everything_on_a_new_device() {
    let server = start_with("easy-new-device", true).await;
    let t = two(&server).await;
    t.alice
        .set_space_key_policy(
            &t.a,
            t.space,
            KeyPolicy {
                handover: KeyHandover::Approved,
                new_members_read_history: true,
            },
        )
        .await
        .unwrap();
    say(&t.alice, &t.a, t.dm, "a direct message").await;
    t.alice.open_channel(&t.a, t.channel).await.unwrap();
    say(&t.alice, &t.a, t.channel, "in the channel").await;
    wait_next_backup(&t.alice, &t.a).await;
    // Every device of hers is gone.
    drop(t.alice);

    let (new, _ne, n) = device(&server, "alice", PASSWORD).await.unwrap();
    wait_for_window(&new, &n, t.dm, "a direct message").await;
    new.open_channel(&n, t.channel).await.unwrap();
    wait_for_window(&new, &n, t.channel, "in the channel").await;

    // The server refuses the password itself: it never had it, so it cannot know it.
    let raw = Rest::new(
        &server.host,
        hermes_client_core::tls::Trust::Pinned(server.fingerprint),
    )
    .unwrap();
    let sent_raw = raw
        .login(&hermes_client_core::proto::api::LoginRequest {
            username: "alice".into(),
            password: PASSWORD.into(),
            device_name: "Old app".into(),
            device: Default::default(),
            totp: None,
            restore: false,
            derived: false,
        })
        .await;
    assert!(sent_raw.unwrap_err().to_string().contains("update"));
    assert!(device(&server, "alice", "wrong password").await.is_err());
}

#[tokio::test]
async fn what_is_written_while_every_device_is_signed_out_opens_later() {
    let server = start_with("easy-signed-out", true).await;
    let t = two(&server).await;
    t.alice
        .set_space_key_policy(
            &t.a,
            t.space,
            KeyPolicy {
                handover: KeyHandover::Approved,
                new_members_read_history: true,
            },
        )
        .await
        .unwrap();
    t.alice.open_channel(&t.a, t.channel).await.unwrap();
    say(&t.alice, &t.a, t.channel, "first").await;
    t.bob.open_channel(&t.b, t.channel).await.unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    let request = loop {
        if let Some(request) = t.alice.key_requests(&t.a).into_iter().next() {
            break request;
        }
        assert!(tokio::time::Instant::now() < deadline, "no request came");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    t.alice.approve_key_request(&t.a, &request).await.unwrap();
    wait_for_window(&t.bob, &t.b, t.channel, "first").await;
    say(&t.bob, &t.b, t.channel, "bob is in").await;
    wait_next_backup(&t.bob, &t.b).await;

    t.bob.logout(&t.b).await.unwrap();
    say(&t.alice, &t.a, t.dm, "while you were out").await;
    // Bob's device left, so this one makes a new key: for the account itself too.
    tokio::time::sleep(common::CHANNEL_STATE_MAX_AGE).await;
    say(&t.alice, &t.a, t.channel, "under a new key").await;
    t.alice.logout(&t.a).await.unwrap();

    let (new, _ne, n) = device(&server, "bob", PASSWORD).await.unwrap();
    wait_for_window(&new, &n, t.dm, "while you were out").await;
    new.open_channel(&n, t.channel).await.unwrap();
    wait_for_window(&new, &n, t.channel, "under a new key").await;
}

#[tokio::test]
async fn a_changed_password_takes_the_old_ones_place() {
    let server = start_with("easy-change", true).await;
    let t = two(&server).await;
    say(&t.alice, &t.a, t.dm, "before the change").await;
    let text = Core::new_recovery_key();
    t.alice.turn_on_recovery_key(&t.a, &text).await.unwrap();
    let other = "staple battery moon";
    assert!(
        t.alice
            .change_password(&t.a, "not it at all", other, false)
            .await
            .is_err()
    );
    t.alice
        .change_password(&t.a, PASSWORD, other, true)
        .await
        .unwrap();
    assert!(device(&server, "alice", PASSWORD).await.is_err());

    let (new, _ne, n) = device(&server, "alice", other).await.unwrap();
    wait_for_window(&new, &n, t.dm, "before the change").await;
    // The recovery key still works, though nobody typed it for the change.
    let status = new.key_status(&n);
    assert!(status.easy && status.recovery, "{status:?}");
    new.restore_with_recovery_key(&n, &text).await.unwrap();
    // The other uses of the password.
    let secret = new.sign_in_secret(&n, other).await.unwrap();
    assert!(new.rest(&n).unwrap().two_factor_begin(secret).await.is_ok());
}

#[tokio::test]
async fn after_an_administrators_reset_a_device_with_the_keys_locks_them_again() {
    let server = start_with("easy-reset", true).await;
    let t = two(&server).await;
    say(&t.alice, &t.a, t.dm, "before the reset").await;
    // What `hermes-server user reset-password` does.
    let reset = "abcd-efgh-jkmn-pqrs";
    let kdf = hermes_server::auth::derived::new_kdf();
    let secret = hermes_server::auth::derived::sign_in_secret(reset, &kdf).unwrap();
    let hash = hermes_server::auth::hash_password(secret).await.unwrap();
    let kdf = serde_json::to_string(&kdf).unwrap();
    for sql in [
        format!(
            "UPDATE users SET password_hash = '{hash}', password_kdf = '{kdf}' WHERE username = 'alice'"
        ),
        "DELETE FROM sessions WHERE user_id = (SELECT id FROM users WHERE username = 'alice')"
            .into(),
        "UPDATE key_backups SET password_lock = NULL, relock = 1, version = version + 1
         WHERE user_id = (SELECT id FROM users WHERE username = 'alice')"
            .into(),
    ] {
        server._server.sql(sql).await;
    }

    // A device without the keys cannot read, and says the password is needed.
    let (empty, _ee, e) = device(&server, "alice", reset).await.unwrap();
    until(&empty, &e, "the missing lock", |s| {
        s.needs_password && !s.here
    })
    .await;
    // The one that has them renews the lock just by signing in.
    t.alice.login(&server.host, "alice", reset).await.unwrap();
    until(&t.alice, &t.a, "the lock renewed", |s| {
        s.easy && !s.needs_password
    })
    .await;
    let (new, _ne, n) = device(&server, "alice", reset).await.unwrap();
    wait_for_window(&new, &n, t.dm, "before the reset").await;
    // The empty one catches up when its password is typed there.
    assert!(
        empty
            .turn_on_easy_sign_in(&e, "not the password")
            .await
            .is_err()
    );
    empty.turn_on_easy_sign_in(&e, reset).await.unwrap();
    wait_for_window(&empty, &e, t.dm, "before the reset").await;
}

#[tokio::test]
async fn recovery_key_only_means_the_password_opens_nothing() {
    let server = start_with("easy-off", true).await;
    let t = two(&server).await;
    say(&t.alice, &t.a, t.dm, "only with the key").await;
    let text = Core::new_recovery_key();
    t.alice.turn_on_recovery_key(&t.a, &text).await.unwrap();
    t.alice.turn_off_easy_sign_in(&t.a).await.unwrap();
    let kept = t.alice.rest(&t.a).unwrap().key_backup().await.unwrap();
    let locks = kept.unwrap().locks.unwrap();
    assert!(locks.password.is_none() && locks.recovery.is_some());

    let (new, _ne, n) = device(&server, "alice", PASSWORD).await.unwrap();
    until(&new, &n, "the server's word", |s| s.backup.is_some()).await;
    assert!(!new.key_status(&n).here);
    let _ = new
        .load_history(&n, t.dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await;
    assert!(!reads(&new, &n, t.dm, "only with the key"));
    new.restore_with_recovery_key(&n, &text).await.unwrap();
    wait_for_window(&new, &n, t.dm, "only with the key").await;

    // And back on, for the next device.
    new.turn_on_easy_sign_in(&n, PASSWORD).await.unwrap();
    let (next, _xe, x) = device(&server, "alice", PASSWORD).await.unwrap();
    wait_for_window(&next, &x, t.dm, "only with the key").await;
    // The device that was signed in all along still keeps the backup up.
    t.alice.open_channel(&t.a, t.channel).await.unwrap();
    say(&t.alice, &t.a, t.channel, "a new key").await;
    wait_next_backup(&t.alice, &t.a).await;
    assert!(t.alice.key_status(&t.a).here);

    // Without a recovery key, turning it off deletes the copy.
    t.bob.turn_off_easy_sign_in(&t.b).await.unwrap();
    let kept = t.bob.rest(&t.b).unwrap().key_backup().await.unwrap();
    assert!(kept.is_none());
    assert_eq!(t.bob.key_status(&t.b).backup, Some(false));
}

/// An account made by a client from before easy sign-in.
async fn old_account(server: &TestServer) -> Rest {
    let rest = Rest::new(
        &server.host,
        hermes_client_core::tls::Trust::Pinned(server.fingerprint),
    )
    .unwrap();
    let auth = rest
        .register(&RegisterRequest {
            username: "alice".into(),
            password: PASSWORD.into(),
            invite_code: Some(server.setup_code.clone()),
            device_name: "Old app".into(),
            device: Default::default(),
            kdf: None,
            password_lock: None,
            email: None,
            email_code: None,
        })
        .await
        .unwrap();
    rest.with_token(&auth.token)
}

#[tokio::test]
async fn an_old_account_moves_with_its_old_backup() {
    let server = start_with("easy-move", true).await;
    let old = old_account(&server).await;
    let me = old.me().await.unwrap().user.id;
    // Its backup, sealed with the recovery key itself.
    let text = Core::new_recovery_key();
    let mut bundle = KeyBundle::default();
    bundle.user = me;
    let key = hermes_client_core::e2ee::encode_key(&[7; 32]).to_string();
    bundle.channel_keys.push((Id(7), 1, key));
    let data = RecoveryKey::parse(&text).unwrap().seal(&bundle).unwrap();
    old.put_key_backup(&PutKeyBackup {
        data,
        base_version: Some(0),
        locks: None,
    })
    .await
    .unwrap();

    let (first, _fe, f) = device(&server, "alice", PASSWORD).await.unwrap();
    let refused = first.turn_on_easy_sign_in(&f, PASSWORD).await;
    assert!(
        matches!(refused, Err(CoreError::BackupExists)),
        "{refused:?}"
    );
    assert!(first.restore_with_recovery_key(&f, &text).await.unwrap() > 0);
    first.turn_on_easy_sign_in(&f, PASSWORD).await.unwrap();
    assert!(old.me().await.is_ok(), "the other device stays signed in");

    // Now the password alone brings the old backup's keys, and the recovery key still does.
    let (new, _ne, n) = device(&server, "alice", PASSWORD).await.unwrap();
    until(&new, &n, "the keys", |s| s.here && s.easy && s.recovery).await;
    new.restore_with_recovery_key(&n, &text).await.unwrap();
}

#[tokio::test]
async fn a_server_that_wants_the_password_or_weak_settings_gets_nothing() {
    let server = start_with("easy-liar", true).await;
    let (alice, _ae, a) = sign_up(&server, "alice", &server.setup_code).await;
    let refused = |r: Result<String, CoreError>| {
        assert!(matches!(&r, Err(CoreError::Refused(_))), "{r:?}");
    };
    server
        ._server
        .sql("UPDATE users SET password_kdf = json_set(password_kdf, '$.memory_kib', 8)".into())
        .await;
    refused(alice.login(&server.host, "alice", PASSWORD).await);
    server
        ._server
        .sql("UPDATE users SET password_kdf = NULL".into())
        .await;
    refused(alice.login(&server.host, "alice", PASSWORD).await);
    refused(alice.login(&server.host, "@Alice", PASSWORD).await);
    refused(alice.sign_in_secret(&a, PASSWORD).await);
}

#[tokio::test]
async fn weak_passwords_are_refused_and_unknown_names_look_like_real_ones() {
    let server = start_with("easy-weak", false).await;
    let (core, _events) = core();
    core.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let weak = core
        .register(&server.host, "alice", "alice1234", Some(&server.setup_code))
        .await;
    assert!(weak.unwrap_err().to_string().contains("stronger"));
    let rest = Rest::new(
        &server.host,
        hermes_client_core::tls::Trust::Pinned(server.fingerprint),
    )
    .unwrap();
    let one = rest.prelogin("nobody").await.unwrap().kdf.unwrap();
    let two = rest.prelogin("@Nobody ").await.unwrap().kdf.unwrap();
    assert_eq!(one, two);
    assert!(password::derive(PASSWORD, &one).await.is_ok());
}

#[tokio::test]
async fn a_recovery_key_is_asked_for_now_and_then_by_how_it_ends() {
    let server = start_with("sign-in-check", true).await;
    let (alice, _events, a) = sign_up(&server, "alice", &server.setup_code).await;
    assert_eq!(
        alice.only_copy_here(&a),
        Some(false),
        "the password opens them"
    );
    assert!(!alice.check_recovery_end(&a, Some("ABCD")), "no key yet");

    let first = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &first).await.unwrap();
    assert!(
        !alice.recovery_check_due(&a),
        "it was only just written down"
    );
    let end = first[first.len() - 4..].to_lowercase();
    assert!(alice.check_recovery_end(&a, Some(&end)));
    assert!(!alice.check_recovery_end(&a, Some("....")));

    let second = Core::new_recovery_key();
    alice.turn_on_recovery_key(&a, &second).await.unwrap();
    assert!(alice.check_recovery_end(&a, Some(&second[second.len() - 4..])));
    alice.turn_off_recovery_key(&a).await.unwrap();
    assert!(!alice.check_recovery_end(&a, Some(&second[second.len() - 4..])));

    alice.turn_off_easy_sign_in(&a).await.unwrap();
    until(&alice, &a, "no backup", |s| s.backup == Some(false)).await;
    assert_eq!(alice.only_copy_here(&a), Some(true));
}

/// The account's own key pair is listed like a device. It is no stranger on the device that made
/// it, nor for the people I write to: their warning is for devices nobody stands for.
#[tokio::test]
async fn the_accounts_own_key_alarms_nobody() {
    let server = start_with("easy-no-alarm", true).await;
    let t = two(&server).await;
    let listed = |core: &Core, inst: &str, user: Id| {
        let (core, inst) = (core.clone(), inst.to_owned());
        async move {
            let found = core.rest(&inst).unwrap().query_devices(&[user]).await;
            found.unwrap()[0].devices.len()
        }
    };
    let bob_id = t.bob.store().instance(&t.b).unwrap().me_id().unwrap();
    t.alice.conversation_keys(&t.a, t.dm).await.unwrap();
    assert!(t.alice.new_devices(&t.a, t.channel).is_empty());
    assert!(t.alice.new_devices(&t.a, t.dm).is_empty());

    // Another account key, as after "Someone may know my old password".
    t.bob
        .change_password(&t.b, PASSWORD, "battery of staples", true)
        .await
        .unwrap();
    let until_listed = async |count: usize, what: &str| {
        let deadline = tokio::time::Instant::now() + WAIT;
        while listed(&t.alice, &t.a, bob_id).await < count {
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    until_listed(3, "no new account key").await;
    t.alice.conversation_keys(&t.a, t.dm).await.unwrap();
    t.bob.conversation_keys(&t.b, t.dm).await.unwrap();
    assert!(t.alice.new_devices(&t.a, t.dm).is_empty(), "for Alice");
    assert!(t.bob.new_devices(&t.b, t.dm).is_empty(), "for Bob");

    // A real new device still is news, to both.
    let before = listed(&t.alice, &t.a, bob_id).await;
    let (_laptop, _events, _l) = device(&server, "bob", "battery of staples").await.unwrap();
    // It is signed in a moment before its key is listed.
    until_listed(before + 1, "the laptop is not listed").await;
    t.alice.conversation_keys(&t.a, t.dm).await.unwrap();
    t.bob.conversation_keys(&t.b, t.dm).await.unwrap();
    assert_eq!(t.alice.new_devices(&t.a, t.dm), [bob_id]);
    assert_eq!(t.bob.new_devices(&t.b, t.dm), [bob_id]);
}
