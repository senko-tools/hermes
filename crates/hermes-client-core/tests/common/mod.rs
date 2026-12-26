//! What the live tests share: a scratch server, `Core`s signed in to it, and waiting for what
//! they show. Each test binary uses only some of it.
#![allow(dead_code)]

use std::path::PathBuf;
use std::time::Duration;

use hermes_client_core::address::{Fingerprint, HostPort, InviteLink};
use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::key_recovery::KeyLinkView;
use hermes_client_core::proto::api::CreateInviteRequest;
use hermes_client_core::proto::id::Id;
use hermes_client_core::store::HistoryAnchor;
use hermes_client_core::{Core, CoreEvent, CoreEvents, CoreOptions, Draft, InstanceId, Store};

pub(super) const WAIT: Duration = Duration::from_secs(15);

pub(super) async fn wait_for(
    events: &mut CoreEvents,
    what: &str,
    mut f: impl FnMut(&CoreEvent) -> bool,
) {
    let result = tokio::time::timeout(WAIT, async {
        while let Some(event) = events.recv().await {
            if f(&event) {
                return;
            }
        }
        panic!("event stream ended");
    })
    .await;
    assert!(result.is_ok(), "timed out waiting for {what}");
}

/// A server from `hermes_server::testing`, with what these tests use of its invite link.
pub(super) struct TestServer {
    pub(super) host: HostPort,
    pub(super) setup_code: String,
    pub(super) fingerprint: Fingerprint,
    pub(super) dir: PathBuf,
    pub(super) _server: hermes_server::testing::TestServer,
}

pub(super) async fn start(name: &str) -> TestServer {
    start_with(name, false).await
}

pub(super) async fn start_with(name: &str, encrypted_channels: bool) -> TestServer {
    let server = hermes_server::testing::spawn(&format!("cc-live-{name}"), false, |c| {
        c.instance.name = "Live".into();
        c.privacy.require_channel_encryption = encrypted_channels;
    })
    .await;
    let link = InviteLink::parse(&server.link).unwrap();
    TestServer {
        host: HostPort::parse(&server.host()).unwrap(),
        setup_code: link.code,
        fingerprint: link.fingerprint.unwrap(),
        dir: server.dir.clone(),
        _server: server,
    }
}

/// What clients remember of a channel's keys, short so tests can wait it out.
pub(super) const CHANNEL_STATE_MAX_AGE: Duration = Duration::from_secs(2);

/// A new app with its own (in-memory) settings and keys: another device.
pub(super) fn core() -> (Core, CoreEvents) {
    let options = CoreOptions {
        channel_state_max_age: CHANNEL_STATE_MAX_AGE,
        ..CoreOptions::in_memory("hermes-test")
    };
    Core::new(Default::default(), options)
}

/// [`core`] that keeps its files in `dir`.
pub(super) fn core_in(dir: &std::path::Path) -> (Core, CoreEvents) {
    let options = CoreOptions {
        channel_state_max_age: CHANNEL_STATE_MAX_AGE,
        paths: Some(hermes_client_core::config::ConfigPaths::in_dir(dir)),
        ..CoreOptions::in_memory("hermes-test")
    };
    Core::new(Default::default(), options)
}

/// [`core_in`] that keeps its secrets there too: made twice, it is the same app started again.
pub(super) fn core_kept_in(dir: &std::path::Path) -> (Core, CoreEvents) {
    let paths = hermes_client_core::config::ConfigPaths::in_dir(dir);
    let config = hermes_client_core::config::ClientConfig::load(&paths.config()).unwrap();
    let options = CoreOptions {
        channel_state_max_age: CHANNEL_STATE_MAX_AGE,
        known_hosts: hermes_client_core::known_hosts::KnownHosts::load(&paths.known_hosts())
            .unwrap(),
        tokens: hermes_client_core::tokens::TokenStore::File(paths.tokens()),
        paths: Some(paths),
        ..CoreOptions::in_memory("hermes-test")
    };
    Core::new(config.config, options)
}

/// Waits for `inst` to reach `want`, skipping other events.
pub(super) async fn wait_status(events: &mut CoreEvents, inst: &str, want: ConnStatus) {
    wait_for(events, &format!("{want:?}"), |e| {
        matches!(e, CoreEvent::InstanceStatus { inst: i, status } if i == inst && *status == want)
    })
    .await;
}

/// Polls `f` on the store until it is true.
pub(super) async fn eventually(core: &Core, what: &str, f: impl Fn(&Store) -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !f(&core.store()) {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Registers and connects; returns the instance ID once `ready` arrived. The account is on
/// "Recovery key only", so a new device starts without its keys; `live_sign_in.rs` has the rest.
pub(super) async fn sign_up(
    server: &TestServer,
    core: &Core,
    events: &mut CoreEvents,
    username: &str,
    invite: Option<&str>,
) -> InstanceId {
    core.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let inst = core
        .register_with(&server.host, username, "correct horse", invite, false, None)
        .await
        .unwrap();
    wait_status(events, &inst, ConnStatus::Connected).await;
    inst
}

/// The first space of `inst` and its `general` channel.
pub(super) fn general(core: &Core, inst: &str) -> (Id, Id) {
    let store = core.store();
    let s = store.instance(inst).unwrap();
    let space = s.spaces.values().next().unwrap();
    let channel = space
        .channels
        .values()
        .find(|c| c.name.as_deref() == Some("general"))
        .unwrap();
    (space.space.id, channel.id)
}

/// Another device, signed in to the server without a `Core`.
pub(super) async fn plain_sign_in(
    server: &TestServer,
    username: &str,
    device: &str,
) -> hermes_client_core::rest::Rest {
    let rest = hermes_client_core::rest::Rest::new(
        &server.host,
        hermes_client_core::tls::Trust::Pinned(server.fingerprint),
    )
    .unwrap();
    let kdf = rest.prelogin(username).await.unwrap().kdf.unwrap();
    let secrets = hermes_client_core::password::derive("correct horse", &kdf)
        .await
        .unwrap();
    let auth = rest
        .login(&hermes_client_core::proto::api::LoginRequest {
            username: username.into(),
            password: secrets.sign_in.to_string(),
            device_name: device.into(),
            device: Default::default(),
            totp: None,
            restore: false,
            derived: true,
        })
        .await
        .unwrap();
    rest.with_token(&auth.token)
}

/// Until the server hands out a device for `user`.
pub(super) async fn wait_for_device(core: &Core, inst: &str, user: Id) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let found = core
            .rest(inst)
            .unwrap()
            .query_devices(&[user])
            .await
            .unwrap();
        if found[0].devices.iter().any(|d| !d.revoked) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no device for {user}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Loads `channel` again until a message reads `text`.
pub(super) async fn wait_for_window(core: &Core, inst: &str, channel: Id, text: &str) {
    let what = format!("{text:?} to arrive");
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let _ = core
            .load_history(inst, channel, HistoryAnchor::Latest)
            .await;
        if reads(core, inst, channel, text) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}; it shows {:?}",
            shown(core, inst, channel)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(super) fn draft(text: &str) -> Draft {
    Draft {
        content: text.into(),
        reply_to: None,
        attachments: vec![],
        poll: None,
    }
}

/// Alice, with the first server, and the invite for whoever joins it: `(alice, her events, her
/// instance, the space, its general channel, the invite code)`.
pub(super) async fn channel_pair(
    server: &TestServer,
) -> (Core, CoreEvents, InstanceId, Id, Id, String) {
    channel_owner(server, core()).await
}

/// [`channel_pair`] with an app made before.
pub(super) async fn channel_owner(
    server: &TestServer,
    (alice, mut alice_events): (Core, CoreEvents),
) -> (Core, CoreEvents, InstanceId, Id, Id, String) {
    let a = sign_up(
        server,
        &alice,
        &mut alice_events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let (space, channel) = general(&alice, &a);
    let invite = alice
        .rest(&a)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap();
    let alice_id = alice.store().instance(&a).unwrap().me_id().unwrap();
    wait_for_device(&alice, &a, alice_id).await;
    alice.open_channel(&a, channel).await.unwrap();
    (alice, alice_events, a, space, channel, invite.code)
}

/// Bob joins with `invite`, on a new app.
pub(super) async fn join(server: &TestServer, invite: &str) -> (Core, CoreEvents, InstanceId) {
    let (bob, mut events) = core();
    let b = sign_up(server, &bob, &mut events, "bob", Some(invite)).await;
    let bob_id = bob.store().instance(&b).unwrap().me_id().unwrap();
    wait_for_device(&bob, &b, bob_id).await;
    (bob, events, b)
}

/// Sends and waits for the server to have it.
pub(super) async fn say(core: &Core, inst: &str, channel: Id, text: &str) {
    core.send_message(inst, channel, draft(text)).unwrap();
    wait_for_window(core, inst, channel, text).await;
}

/// What `channel` shows on `core`, oldest first.
pub(super) fn shown(core: &Core, inst: &str, channel: Id) -> Vec<String> {
    core.store()
        .instance(inst)
        .and_then(|s| s.window(channel))
        .map(|w| w.messages.iter().map(|m| m.content.clone()).collect())
        .unwrap_or_default()
}

/// Whether `channel` on `core` shows a message reading `text`.
pub(super) fn reads(core: &Core, inst: &str, channel: Id, text: &str) -> bool {
    core.store()
        .instance(inst)
        .and_then(|s| s.window(channel))
        .is_some_and(|w| w.messages.iter().any(|m| m.content == text))
}

/// Until `core`'s links on `inst` match `f`; returns them.
pub(super) async fn wait_links(
    core: &Core,
    inst: &str,
    what: &str,
    f: impl Fn(&[KeyLinkView]) -> bool,
) -> Vec<KeyLinkView> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let links = core.key_links(inst);
        if f(&links) {
            return links;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Signs `username` in on a new device.
pub(super) async fn new_device(
    server: &TestServer,
    username: &str,
) -> (Core, CoreEvents, InstanceId) {
    let (device, mut events) = core();
    device
        .trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let inst = device
        .login(&server.host, username, "correct horse")
        .await
        .unwrap();
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    (device, events, inst)
}
