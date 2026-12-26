//! `Core` against a real `hermes-server` with a self-signed certificate (PLAN.md section 19,
//! "Client core"): probing and pinning, register/login, the gateway, optimistic sending,
//! notifications, the offline queue with resume, and logout on a revoked session.

mod common;

use std::time::Duration;

use hermes_client_core::address::Fingerprint;
use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::proto::api::{CreateChannelRequest, CreateInviteRequest};
use hermes_client_core::proto::e2ee::{KeyHandover, KeyPolicy, MessageLock};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::ChannelKind;
use hermes_client_core::store::{Changed, PendingState};
use hermes_client_core::{CertStatus, Core, CoreError, CoreEvent, CoreEvents, Draft, InstanceId};

use common::{
    TestServer, WAIT, channel_owner, channel_pair, core, core_in, core_kept_in, draft, eventually,
    general, join, new_device, reads, say, shown, sign_up, start, start_with, wait_for,
    wait_for_device, wait_for_window, wait_links, wait_status,
};

#[tokio::test]
async fn probe_pin_register_and_chat() {
    let server = start("chat").await;
    let (alice, mut alice_events) = core();

    let probe = alice.probe_instance(&server.host).await.unwrap();
    assert_eq!(probe.info.name, "Live");
    assert_eq!(probe.fingerprint, server.fingerprint);
    assert_eq!(probe.cert, CertStatus::Unknown);
    let err = alice
        .register(
            &server.host,
            "alice",
            "correct horse",
            Some(&server.setup_code),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CoreError::UntrustedCertificate(server.fingerprint));

    let inst = sign_up(
        &server,
        &alice,
        &mut alice_events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    assert_eq!(inst, server.host.display());
    assert_eq!(
        alice.probe_instance(&server.host).await.unwrap().cert,
        CertStatus::Pinned
    );
    let (space, channel) = general(&alice, &inst);
    let alice_id = alice.store().instance(&inst).unwrap().me_id().unwrap();

    // Bob joins with an invite from Alice.
    let invite = alice
        .rest(&inst)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap();
    let (bob, mut bob_events) = core();
    // The preview needs no account, only a trusted certificate.
    assert!(matches!(
        bob.invite_preview(&server.host, &invite.code).await,
        Err(CoreError::UntrustedCertificate(_))
    ));
    bob.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let preview = bob
        .invite_preview(&server.host, &invite.code)
        .await
        .unwrap();
    assert_eq!(preview.space.unwrap().id, space);
    sign_up(&server, &bob, &mut bob_events, "bob", Some(&invite.code)).await;
    eventually(&alice, "alice sees bob join", |s| {
        s.instance(&inst).unwrap().spaces[&space].members.len() == 2
    })
    .await;

    // Alice sends: pending at once, then the real message.
    alice.set_visible_channels([(inst.clone(), channel)]);
    alice.open_channel(&inst, channel).await.unwrap();
    let local = alice
        .send_message(
            &inst,
            channel,
            Draft {
                content: "hello bob".into(),
                ..Draft::default()
            },
        )
        .unwrap();
    {
        let store = alice.store();
        let w = store.instance(&inst).unwrap().window(channel).unwrap();
        assert!(
            w.pending(local).is_some(),
            "shown before the server answered"
        );
    }
    eventually(&alice, "message confirmed", |s| {
        let w = s.instance(&inst).unwrap().window(channel).unwrap();
        w.pending.is_empty() && w.messages.iter().any(|m| m.content == "hello bob")
    })
    .await;

    // Bob sees it when opening the channel.
    eventually(&bob, "bob's channel updated", |s| {
        s.instance(&inst).unwrap().unread(channel)
    })
    .await;
    bob.open_channel(&inst, channel).await.unwrap();
    {
        let store = bob.store();
        let w = store.instance(&inst).unwrap().window(channel).unwrap();
        assert_eq!(w.messages.last().unwrap().content, "hello bob");
    }

    // Only chats asked for are told, and with the readable text.
    alice.follow_chats([(inst.clone(), channel)].into());
    bob.send_message(
        &inst,
        channel,
        Draft {
            content: "for the plugins".into(),
            ..Draft::default()
        },
    )
    .unwrap();
    wait_for(&mut alice_events, "the new message", |e| {
        matches!(e, CoreEvent::NewMessage { message, .. } if message.content == "for the plugins")
    })
    .await;
    alice.follow_chats(Default::default());

    // A mention notifies Alice when the channel is not focused.
    alice.set_app_focused(false);
    bob.send_message(
        &inst,
        channel,
        Draft {
            content: format!("hi <@{alice_id}>"),
            ..Draft::default()
        },
    )
    .unwrap();
    wait_for(&mut alice_events, "a notification", |e| {
        matches!(e, CoreEvent::Notification { notification, .. }
            if notification.mention && notification.author == "bob")
    })
    .await;
    eventually(&alice, "mention counted", |s| {
        s.instance(&inst).unwrap().mention_count(channel) == 1
    })
    .await;

    // Reactions and edits arrive live.
    let message_id = {
        let store = alice.store();
        let w = store.instance(&inst).unwrap().window(channel).unwrap();
        w.messages.last().unwrap().id
    };
    bob.react(&inst, channel, message_id, "👍").await.unwrap();
    eventually(&alice, "reaction", |s| {
        let w = s.instance(&inst).unwrap().window(channel).unwrap();
        w.get(message_id).is_some_and(|m| {
            m.reactions
                .iter()
                .any(|r| r.emoji == "👍" && r.count == 1 && !r.me)
        })
    })
    .await;
    bob.edit_message(&inst, channel, message_id, "edited")
        .await
        .unwrap();
    eventually(&alice, "edit", |s| {
        let w = s.instance(&inst).unwrap().window(channel).unwrap();
        w.get(message_id).is_some_and(|m| m.content == "edited")
    })
    .await;

    // Marking read clears the count on the server too (it comes back as read_state_update).
    alice.mark_read(&inst, channel, message_id);
    assert_eq!(
        alice
            .store()
            .instance(&inst)
            .unwrap()
            .mention_count(channel),
        0
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let rest = alice.rest(&inst).unwrap();
    let me = rest.me().await.unwrap();
    assert_eq!(me.user.username, "alice");
}

#[tokio::test]
async fn offline_messages_queue_and_missed_events_replay_on_resume() {
    let server = start("resume").await;
    let (alice, mut alice_events) = core();
    let inst = sign_up(
        &server,
        &alice,
        &mut alice_events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let (space, channel) = general(&alice, &inst);
    let invite = alice
        .rest(&inst)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap();
    let (bob, mut bob_events) = core();
    // The preview needs no account, only a trusted certificate.
    assert!(matches!(
        bob.invite_preview(&server.host, &invite.code).await,
        Err(CoreError::UntrustedCertificate(_))
    ));
    bob.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let preview = bob
        .invite_preview(&server.host, &invite.code)
        .await
        .unwrap();
    assert_eq!(preview.space.unwrap().id, space);
    sign_up(&server, &bob, &mut bob_events, "bob", Some(&invite.code)).await;
    bob.set_visible_channels([(inst.clone(), channel)]);
    bob.open_channel(&inst, channel).await.unwrap();

    bob.set_online(&inst, false).unwrap();
    wait_status(&mut bob_events, &inst, ConnStatus::Offline).await;

    for text in ["one", "two"] {
        alice
            .rest(&inst)
            .unwrap()
            .send_message(
                channel,
                &hermes_client_core::proto::api::SendMessageRequest {
                    content: text.into(),
                    nonce: hermes_client_core::uuid_v4(),
                    reply_to_id: None,
                    attachment_ids: vec![],
                    e2ee: None,
                    mentions: None,
                    poll: None,
                },
            )
            .await
            .unwrap();
    }
    let local = bob
        .send_message(
            &inst,
            channel,
            Draft {
                content: "three".into(),
                ..Draft::default()
            },
        )
        .unwrap();
    {
        let store = bob.store();
        let w = store.instance(&inst).unwrap().window(channel).unwrap();
        assert_eq!(w.pending(local).unwrap().state, PendingState::Queued);
        assert!(w.messages.iter().all(|m| m.content != "one"));
    }

    bob.set_online(&inst, true).unwrap();
    wait_status(&mut bob_events, &inst, ConnStatus::Connected).await;
    eventually(&bob, "replayed and sent in order", |s| {
        let w = s.instance(&inst).unwrap().window(channel).unwrap();
        let texts: Vec<&str> = w.messages.iter().map(|m| m.content.as_str()).collect();
        w.pending.is_empty() && texts.ends_with(&["one", "two", "three"])
    })
    .await;
}

/// What had not gone out when the app closed goes out once after it starts again, also when it was
/// kept twice (closed to the tray, then connected again).
#[tokio::test]
async fn unsent_messages_outlast_a_restart_and_go_out_once() {
    let server = start("unsent").await;
    let dir = server.dir.join("alice");
    let (alice, mut events) = core_kept_in(&dir);
    let code = Some(server.setup_code.as_str());
    let inst = sign_up(&server, &alice, &mut events, "alice", code).await;
    let (_, channel) = general(&alice, &inst);
    alice.open_channel(&inst, channel).await.unwrap();
    let path = server.dir.join("note.txt");
    std::fs::write(&path, "kept").unwrap();
    let file = alice
        .upload_to(&inst, channel, &path, Default::default())
        .await
        .unwrap();

    alice.set_online(&inst, false).unwrap();
    wait_status(&mut events, &inst, ConnStatus::Offline).await;
    let draft = |content: &str, attachments| Draft {
        content: content.into(),
        attachments,
        ..Draft::default()
    };
    alice
        .send_message(&inst, channel, draft("one", vec![]))
        .unwrap();
    alice
        .send_message(&inst, channel, draft("two", vec![file]))
        .unwrap();
    // Closed to the tray, and connected again: they go out now, not twice.
    alice.save_outbox();
    alice.set_online(&inst, true).unwrap();
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    let sent = |core: &Core| -> Vec<(String, usize)> {
        let store = core.store();
        let window = store.instance(&inst).unwrap().window(channel).unwrap();
        (window.messages.iter())
            .map(|m| (m.content.clone(), m.attachments.len()))
            .filter(|(text, _)| !text.is_empty())
            .collect()
    };
    let done =
        |s: &hermes_client_core::Store| s.instance(&inst).is_some_and(|s| s.unsent().is_empty());
    eventually(&alice, "both sent", done).await;
    let both = vec![("one".to_owned(), 0), ("two".to_owned(), 1)];
    assert_eq!(sent(&alice), both);

    alice.set_online(&inst, false).unwrap();
    wait_status(&mut events, &inst, ConnStatus::Offline).await;
    alice
        .send_message(&inst, channel, draft("three", vec![]))
        .unwrap();
    alice.save_outbox();
    drop((alice, events));

    let (again, mut events) = core_kept_in(&dir);
    again.start();
    again.set_online(&inst, true).unwrap();
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    again.open_channel(&inst, channel).await.unwrap();
    let all = [both, vec![("three".to_owned(), 0)]].concat();
    eventually(&again, "the third is there once", |s| {
        let window = s.instance(&inst).unwrap().window(channel).unwrap();
        done(s) && window.messages.iter().any(|m| m.content == "three")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sent(&again), all);
}

/// A slow channel keeps its own messages waiting, and says until when; others go out.
#[tokio::test]
async fn slow_mode_holds_up_only_its_own_channel() {
    let server = start("slow").await;
    let (alice, _a_events, a, space, channel, invite) = channel_pair(&server).await;
    let (bob, _b_events, b) = join(&server, &invite).await;
    let other = {
        let request = CreateChannelRequest {
            kind: ChannelKind::Text,
            name: "other".into(),
            parent_id: None,
            topic: None,
            bitrate: None,
            user_limit: None,
            overrides: Vec::new(),
        };
        let rest = alice.rest(&a).unwrap();
        rest.create_channel(space, &request).await.unwrap().id
    };
    let slow = hermes_client_core::proto::api::UpdateChannelRequest {
        slowmode_secs: Some(600),
        ..Default::default()
    };
    let rest = alice.rest(&a).unwrap();
    rest.update_channel(channel, &slow).await.unwrap();
    eventually(&bob, "bob knows both", |s| {
        let s = s.instance(&b).unwrap();
        s.channel(other).is_some() && s.channel(channel).is_some_and(|c| c.slowmode_secs == 600)
    })
    .await;
    let say = |channel, text: &str| {
        let draft = Draft {
            content: text.into(),
            ..Draft::default()
        };
        bob.send_message(&b, channel, draft).unwrap()
    };
    say(channel, "first");
    let waits = say(channel, "second");
    let free = say(other, "elsewhere");
    eventually(&bob, "the other channel got its message", |s| {
        let s = s.instance(&b).unwrap();
        s.window(other).is_some_and(|w| w.pending(free).is_none())
            && matches!(
                s.window(channel)
                    .and_then(|w| w.pending(waits))
                    .map(|p| &p.state),
                Some(PendingState::Later(_))
            )
    })
    .await;
}

#[tokio::test]
async fn changed_certificates_are_refused() {
    let server = start("pin").await;
    let (core, _events) = core();
    core.trust_fingerprint(&server.host, Fingerprint([1; 32]))
        .unwrap();
    let probe = core.probe_instance(&server.host).await.unwrap();
    assert_eq!(
        probe.cert,
        CertStatus::Changed {
            pinned: Fingerprint([1; 32])
        }
    );
    let err = core
        .login(&server.host, "nobody", "whatever1")
        .await
        .unwrap_err();
    assert_eq!(
        err,
        CoreError::CertificateChanged {
            pinned: Fingerprint([1; 32]),
            now: server.fingerprint
        }
    );
}

#[tokio::test]
async fn invite_links_never_replace_a_pin() {
    let server = start("invite-pin").await;
    let (core, _events) = core();
    // A new host: the invite's fingerprint is pinned.
    assert!(
        core.trust_invite_fingerprint(&server.host, server.fingerprint)
            .unwrap()
    );
    assert_eq!(
        core.probe_instance(&server.host).await.unwrap().cert,
        CertStatus::Pinned
    );
    // A crafted link with another fingerprint changes nothing.
    assert!(
        !core
            .trust_invite_fingerprint(&server.host, Fingerprint([7; 32]))
            .unwrap()
    );
    assert_eq!(
        core.probe_instance(&server.host).await.unwrap().cert,
        CertStatus::Pinned
    );
}

#[tokio::test]
async fn revoked_sessions_log_out_and_login_works() {
    let server = start("revoke").await;
    let (alice, mut events) = core();
    let inst = sign_up(
        &server,
        &alice,
        &mut events,
        "alice",
        Some(&server.setup_code),
    )
    .await;

    // Another device signs in and revokes this session.
    let other = common::plain_sign_in(&server, "alice", "Phone").await;
    let current = alice.rest(&inst).unwrap().sessions().await.unwrap();
    let mine = current.iter().find(|s| s.current).unwrap().id;
    other.delete_session(mine).await.unwrap();
    wait_status(&mut events, &inst, ConnStatus::LoggedOut).await;

    // Signing in again reconnects.
    let again = alice
        .login(&server.host, "alice", "correct horse")
        .await
        .unwrap();
    assert_eq!(again, inst);
    wait_for(&mut events, "ready", |e| {
        matches!(
            e,
            CoreEvent::StoreChanged {
                what: Changed::All,
                ..
            }
        )
    })
    .await;
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
}

/// Alice and Bob, in a space and a DM: `(alice, her events, her instance, bob, his events, his
/// instance, the DM)`. Keys are published once this returns.
async fn dm_pair(
    server: &TestServer,
) -> (
    Core,
    CoreEvents,
    InstanceId,
    Core,
    CoreEvents,
    InstanceId,
    Id,
) {
    let (alice, mut alice_events) = core();
    let a = sign_up(
        server,
        &alice,
        &mut alice_events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let (space, _) = general(&alice, &a);
    let invite = alice
        .rest(&a)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap();
    let (bob, mut bob_events) = core();
    let b = sign_up(server, &bob, &mut bob_events, "bob", Some(&invite.code)).await;
    let bob_id = bob.store().instance(&b).unwrap().me_id().unwrap();
    let dm = alice
        .rest(&a)
        .unwrap()
        .create_dm(vec![bob_id])
        .await
        .unwrap()
        .id;
    eventually(&alice, "alice sees the DM", |s| {
        s.instance(&a).is_some_and(|s| s.dms.contains_key(&dm))
    })
    .await;
    eventually(&bob, "bob sees the DM", |s| {
        s.instance(&b).is_some_and(|s| s.dms.contains_key(&dm))
    })
    .await;
    let alice_id = alice.store().instance(&a).unwrap().me_id().unwrap();
    wait_for_device(&alice, &a, alice_id).await;
    wait_for_device(&alice, &a, bob_id).await;
    (alice, alice_events, a, bob, bob_events, b, dm)
}

#[tokio::test]
async fn the_server_only_ever_sees_ciphertext_of_direct_messages() {
    let server = start("e2ee-dm").await;
    let (alice, _a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    alice
        .load_history(&a, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();

    const SECRET: &str = "the password is swordfish";
    alice.send_message(&a, dm, draft(SECRET)).unwrap();
    wait_for_window(&bob, &b, dm, SECRET).await;

    // Both read it, marked as what it is.
    eventually(&alice, "alice's own message comes back readable", |s| {
        s.instance(&a)
            .and_then(|s| s.window(dm))
            .is_some_and(|w| w.pending.is_empty() && w.messages.iter().any(|m| m.content == SECRET))
    })
    .await;
    {
        let store = bob.store();
        let window = store.instance(&b).unwrap().window(dm).unwrap();
        let message = window
            .messages
            .iter()
            .find(|m| m.content == SECRET)
            .unwrap();
        assert_eq!(message.lock, MessageLock::Sealed);
        assert_eq!(message.e2ee, None, "the sealed form goes away once opened");
    }

    // What the server hands out has no trace of it, in the API or in its database file.
    let raw = bob
        .rest(&b)
        .unwrap()
        .messages(dm, &Default::default())
        .await
        .unwrap();
    let sealed = raw
        .iter()
        .find(|m| m.e2ee.is_some())
        .expect("a sealed message");
    assert_eq!(sealed.content, "");
    let json = serde_json::to_string(sealed.e2ee.as_ref().unwrap()).unwrap();
    assert!(!json.contains("swordfish"));
    let mut in_files = false;
    for entry in std::fs::read_dir(server.dir.join("data"))
        .unwrap()
        .flatten()
    {
        if let Ok(bytes) = std::fs::read(entry.path()) {
            in_files |= bytes.windows(9).any(|w| w == b"swordfish");
        }
    }
    assert!(!in_files, "the message's words are in the server's files");

    // The server's search finds nothing of it.
    let results = bob
        .rest(&b)
        .unwrap()
        .search(&hermes_client_core::proto::api::SearchQuery {
            q: "swordfish".into(),
            ..Default::default()
        })
        .await
        .map(|r| r.messages.len())
        .unwrap_or(0);
    assert_eq!(results, 0);

    // Editing stays encrypted.
    let id = sealed.id;
    alice
        .edit_message(&a, dm, id, "the password is hunter2")
        .await
        .unwrap();
    wait_for_window(&bob, &b, dm, "the password is hunter2").await;
    let raw = bob
        .rest(&b)
        .unwrap()
        .messages(dm, &Default::default())
        .await
        .unwrap();
    let edited = raw.iter().find(|m| m.id == id).unwrap();
    assert!(edited.edited_at.is_some());
    assert_eq!(edited.content, "");
    assert!(
        !serde_json::to_string(&edited.e2ee)
            .unwrap()
            .contains("hunter2")
    );

    // And a reply carries its line of the original, which the server cannot make.
    bob.load_history(&b, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    bob.send_message(
        &b,
        dm,
        Draft {
            content: "noted".into(),
            reply_to: Some(id),
            attachments: vec![],
            poll: None,
        },
    )
    .unwrap();
    wait_for_window(&alice, &a, dm, "noted").await;
    let store = alice.store();
    let window = store.instance(&a).unwrap().window(dm).unwrap();
    let reply = window
        .messages
        .iter()
        .find(|m| m.content == "noted")
        .unwrap();
    assert_eq!(
        reply.reply_to.as_ref().unwrap().excerpt,
        "the password is hunter2"
    );
}

#[tokio::test]
async fn files_in_direct_messages_are_encrypted_with_their_names() {
    let server = start("e2ee-file").await;
    let (alice, _a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    let path = server.dir.join("holiday-plans.txt");
    std::fs::write(&path, b"secret file contents").unwrap();

    let attachment = alice
        .upload_to(&a, dm, &path, Default::default())
        .await
        .unwrap();
    assert_eq!(attachment.filename, "holiday-plans.txt");
    assert_eq!(attachment.size, 20);
    alice
        .send_message(
            &a,
            dm,
            Draft {
                content: "see attached".into(),
                reply_to: None,
                attachments: vec![attachment.clone()],
                poll: None,
            },
        )
        .unwrap();
    wait_for_window(&bob, &b, dm, "see attached").await;

    // Bob gets the real name and the file.
    let received = {
        let store = bob.store();
        let window = store.instance(&b).unwrap().window(dm).unwrap();
        let message = window
            .messages
            .iter()
            .find(|m| m.content == "see attached")
            .unwrap();
        message.attachments[0].clone()
    };
    assert_eq!(received.filename, "holiday-plans.txt");
    assert_eq!(received.content_type, "text/plain");
    assert_eq!(
        bob.download(&b, &received).await.unwrap(),
        b"secret file contents"
    );

    // The server has neither.
    let raw = bob
        .rest(&b)
        .unwrap()
        .messages(dm, &Default::default())
        .await
        .unwrap();
    let stored = &raw.iter().find(|m| m.e2ee.is_some()).unwrap().attachments[0];
    assert_ne!(stored.filename, "holiday-plans.txt");
    assert_eq!(stored.content_type, "application/octet-stream");
    let bytes = bob
        .rest(&b)
        .unwrap()
        .download(stored.id, &stored.filename)
        .await
        .unwrap();
    assert!(!bytes.windows(6).any(|w| w == b"secret"));
}

/// Bytes that do not compress, so the file is sealed in pieces.
fn noise(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[tokio::test]
async fn encrypted_media_can_be_read_in_parts_while_it_downloads() {
    let server = start("e2ee-parts").await;
    let (alice, _a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    let plain = noise(300_000);
    let path = server.dir.join("clip.mp4");
    std::fs::write(&path, &plain).unwrap();
    let attachment = alice
        .upload_to(&a, dm, &path, Default::default())
        .await
        .unwrap();
    assert_eq!(
        attachment.sealed.as_ref().and_then(|s| s.chunk_size),
        Some(hermes_client_core::e2ee::FILE_CHUNK)
    );
    alice
        .send_message(
            &a,
            dm,
            Draft {
                content: "a clip".into(),
                reply_to: None,
                attachments: vec![attachment],
                poll: None,
            },
        )
        .unwrap();
    wait_for_window(&bob, &b, dm, "a clip").await;
    let received = {
        let store = bob.store();
        let window = store.instance(&b).unwrap().window(dm).unwrap();
        let message = window
            .messages
            .iter()
            .find(|m| m.content == "a clip")
            .unwrap();
        message.attachments[0].clone()
    };
    let file = bob
        .remote_file(&b, &received)
        .unwrap()
        .expect("readable in parts");
    assert_eq!(file.size(), 300_000);
    // Across two pieces, the very end, past the end, and a part read again from memory.
    let chunk = hermes_client_core::e2ee::FILE_CHUNK as usize;
    for (start, len) in [
        (chunk - 10, 20),
        (299_990, 10),
        (299_990, 100),
        (0, 1000),
        (chunk - 10, 20),
    ] {
        let got = file.read(start as u64, len as u64).await.unwrap();
        let end = (start + len).min(plain.len());
        assert_eq!(got, &plain[start..end], "{start}+{len}");
    }
    assert_eq!(bob.download(&b, &received).await.unwrap(), plain);
}

#[tokio::test]
async fn a_new_device_reads_only_what_comes_after_and_is_announced() {
    let server = start("e2ee-device").await;
    let (alice, mut a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    alice
        .load_history(&a, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    bob.load_history(&b, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    // Alice has seen Bob's keys by writing to him once.
    alice
        .send_message(&a, dm, draft("before the new device"))
        .unwrap();
    wait_for_window(&bob, &b, dm, "before the new device").await;
    assert!(alice.new_devices(&a, dm).is_empty());

    let (laptop, mut l_events) = core();
    laptop
        .trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let l = laptop
        .login(&server.host, "bob", "correct horse")
        .await
        .unwrap();
    wait_status(&mut l_events, &l, ConnStatus::Connected).await;

    // Alice is told, and the server cannot quietly add a listener.
    let deadline = tokio::time::Instant::now() + WAIT;
    while alice.new_devices(&a, dm).is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no notice of the new device"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let number = alice.conversation_keys(&a, dm).await.unwrap().safety_number;
    assert_eq!(
        number,
        bob.conversation_keys(&b, dm).await.unwrap().safety_number,
        "both sides compute the same number"
    );
    alice.acknowledge_devices(&a, dm);
    assert!(alice.new_devices(&a, dm).is_empty());
    let _ = a_events.try_recv();

    // The new device cannot read the past...
    laptop
        .load_history(&l, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    {
        let store = laptop.store();
        let window = store.instance(&l).unwrap().window(dm).unwrap();
        assert!(
            window
                .messages
                .iter()
                .any(|m| m.lock == MessageLock::NotForThisDevice)
        );
        assert!(
            !window
                .messages
                .iter()
                .any(|m| m.content.contains("before the new device"))
        );
    }
    // ... but reads what comes after, and so does the old one.
    alice
        .send_message(&a, dm, draft("after the new device"))
        .unwrap();
    wait_for_window(&laptop, &l, dm, "after the new device").await;
    wait_for_window(&bob, &b, dm, "after the new device").await;
}

#[tokio::test]
async fn nothing_is_sent_in_clear_to_someone_without_keys() {
    let server = start("e2ee-no-keys").await;
    let (alice, mut a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    alice
        .load_history(&a, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    // Bob signs out: his device is revoked, and no other remains.
    let bob_id = bob.store().instance(&b).unwrap().me_id().unwrap();
    bob.rest(&b).unwrap().logout().await.unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let found = alice
            .rest(&a)
            .unwrap()
            .query_devices(&[bob_id])
            .await
            .unwrap();
        if found[0].devices.iter().all(|d| d.revoked) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    alice.send_message(&a, dm, draft("to nobody")).unwrap();
    // It fails where the sender can see it, with the reason.
    eventually(&alice, "the message to fail", |s| {
        s.instance(&a).and_then(|s| s.window(dm)).is_some_and(|w| {
            w.pending.iter().any(
                |p| matches!(&p.state, PendingState::Failed(why) if why.contains("encryption")),
            )
        })
    })
    .await;
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(dm, &Default::default())
        .await
        .unwrap();
    assert!(raw.iter().all(|m| !m.content.contains("to nobody")));
    let _ = a_events.try_recv();
}

#[tokio::test]
async fn a_channel_is_sealed_and_a_new_member_can_read_its_past() {
    let server = start_with("channel-e2ee", true).await;
    let (alice, _a_events, a, _, channel, invite) = channel_pair(&server).await;
    say(&alice, &a, channel, "written before bob").await;

    // The server has only ciphertext.
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    assert!(raw.iter().all(|m| m.content.is_empty() && m.e2ee.is_some()));
    assert_eq!(raw[0].e2ee.as_ref().unwrap().epoch, Some(1));

    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    wait_for_window(&bob, &b, channel, "written before bob").await;
    say(&bob, &b, channel, "hello from bob").await;
    wait_for_window(&alice, &a, channel, "hello from bob").await;

    // A reaction is counted by the server without being readable to it.
    let message = bob
        .store()
        .instance(&b)
        .unwrap()
        .window(channel)
        .unwrap()
        .messages[0]
        .id;
    bob.react(&b, channel, message, "👍").await.unwrap();
    alice.react(&a, channel, message, "👍").await.unwrap();
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    let sealed = raw
        .iter()
        .find(|m| m.id == message)
        .unwrap()
        .reactions
        .clone();
    assert_eq!(sealed.len(), 1, "the same emoji seals the same: {sealed:?}");
    assert_eq!(sealed[0].count, 2);
    assert!(sealed[0].emoji.starts_with("e2-"));
    eventually(&alice, "the reaction shows as an emoji", |s| {
        s.instance(&a)
            .and_then(|s| s.window(channel))
            .and_then(|w| w.get(message))
            .is_some_and(|m| m.reactions.iter().any(|r| r.emoji == "👍" && r.count == 2))
    })
    .await;
}

#[tokio::test]
async fn a_thread_is_sealed_with_its_channels_key_and_has_its_own_read_mark() {
    let server = start_with("channel-thread", true).await;
    let (alice, _a_events, a, _, channel, invite) = channel_pair(&server).await;
    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    say(&alice, &a, channel, "Dinner plans").await;
    wait_for_window(&bob, &b, channel, "Dinner plans").await;
    let root = {
        let store = bob.store();
        let window = store.instance(&b).unwrap().window(channel).unwrap();
        window.messages.last().unwrap().id
    };
    bob.open_thread(&b, channel, root).await.unwrap();
    bob.open_channel(&b, root).await.unwrap();
    say(&bob, &b, root, "Stew, with carrots").await;

    // Alice wrote the message, so she follows its thread.
    eventually(&alice, "an unread thread", |s| {
        s.instance(&a).is_some_and(|s| {
            let window = s.window(channel).unwrap();
            let summary = window.get(root).and_then(|m| m.thread);
            s.unread(root) && !s.unread(channel) && summary.is_some_and(|t| t.messages == 1)
        })
    })
    .await;
    alice.open_channel(&a, root).await.unwrap();
    wait_for_window(&alice, &a, root, "Stew, with carrots").await;
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(root, &Default::default())
        .await
        .unwrap();
    assert!(raw.iter().all(|m| m.content.is_empty()));
    assert_eq!(raw[0].e2ee.as_ref().unwrap().epoch, Some(1));

    let listed = alice.threads(&a, channel).await.unwrap();
    assert_eq!(listed[0].root.content, "Dinner plans");
    // Only by its ID, as from a saved message: its first message comes along.
    alice.find_thread(&a, root).await.unwrap();
    let store = alice.store();
    let shown = store.instance(&a).unwrap().thread_root(root).unwrap();
    assert_eq!(shown.content, "Dinner plans");
}

#[tokio::test]
async fn a_feed_shows_what_webhooks_post_and_takes_nothing_from_people() {
    let server = start_with("feed", true).await;
    let (alice, _events, a, space, channel, _) = channel_pair(&server).await;
    let rest = alice.rest(&a).unwrap();
    let request = CreateChannelRequest {
        kind: ChannelKind::Feed,
        name: "builds".into(),
        parent_id: None,
        topic: None,
        bitrate: None,
        user_limit: None,
        overrides: Vec::new(),
    };
    let feed = rest.create_channel(space, &request).await.unwrap().id;
    eventually(&alice, "the feed", |s| {
        s.instance(&a).is_some_and(|s| s.is_feed(feed))
    })
    .await;
    assert!(!alice.channel_is_encrypted(&a, feed));
    assert!(alice.channel_is_encrypted(&a, channel));
    alice.open_channel(&a, feed).await.unwrap();
    assert!(alice.send_message(&a, feed, draft("hi")).is_err());

    let made = rest.create_webhook(feed, "CI").await.unwrap();
    let program = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let answer = program
        .post(rest.webhook_address(made.webhook.id, &made.token))
        .header("content-type", "application/json")
        .body(r#"{"content":"Build passed"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status().as_u16(), 204);
    wait_for_window(&alice, &a, feed, "Build passed").await;
    let store = alice.store();
    let s = store.instance(&a).unwrap();
    let message = s.window(feed).unwrap().messages.last().unwrap();
    assert_eq!(s.author_name(Some(space), message), "CI");
    assert!(message.webhook && s.user(message.author.id).is_none());
    assert_eq!(message.lock, MessageLock::Plain);
}

#[tokio::test]
async fn a_polls_words_are_sealed_and_its_votes_are_counted() {
    let server = start_with("channel-poll", true).await;
    let (alice, _a_events, a, _, channel, invite) = channel_pair(&server).await;
    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    say(&alice, &a, channel, "before").await;
    wait_for_window(&bob, &b, channel, "before").await;
    let draft = Draft {
        content: "Dinner?".into(),
        poll: Some(hermes_client_core::proto::api::NewPoll {
            options: vec!["Soup".into(), "Stew".into()],
            count: 2,
            multiple: false,
            duration_secs: Some(3600),
        }),
        ..Draft::default()
    };
    alice.send_message(&a, channel, draft).unwrap();
    wait_for_window(&bob, &b, channel, "Dinner?").await;
    let poll_of = |core: &Core, inst: &str| {
        let store = core.store();
        let window = store.instance(inst).unwrap().window(channel).unwrap();
        let message = window.messages.last().unwrap().clone();
        (message.id, message.poll.unwrap())
    };
    let (message, poll) = poll_of(&bob, &b);
    assert_eq!(poll.options, ["Soup", "Stew"]);

    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    let raw = serde_json::to_string(raw.last().unwrap()).unwrap();
    assert!(!raw.contains("Soup") && !raw.contains("Dinner"), "{raw}");

    bob.vote(&b, channel, message, vec![1]).await.unwrap();
    alice.vote(&a, channel, message, vec![1]).await.unwrap();
    for (core, inst) in [(&alice, &a), (&bob, &b)] {
        eventually(core, "both votes", |s| {
            s.instance(inst)
                .and_then(|s| s.window(channel)?.get(message)?.poll.as_ref())
                .is_some_and(|p| p.votes == [0, 2] && p.voters == 2 && p.mine == [1])
        })
        .await;
    }
    alice.close_poll(&a, channel, message).await.unwrap();
    eventually(&bob, "the end", |s| {
        s.instance(&b)
            .and_then(|s| s.window(channel)?.get(message)?.poll.as_ref())
            .is_some_and(|p| p.closed(hermes_client_core::now_ms()))
    })
    .await;
    assert!(bob.vote(&b, channel, message, vec![0]).await.is_err());
}

#[tokio::test]
async fn where_the_past_is_hidden_a_new_member_gets_only_what_comes_after() {
    let server = start_with("channel-hidden", true).await;
    let (alice, _a_events, a, space, channel, invite) = channel_pair(&server).await;
    alice
        .set_space_key_policy(
            &a,
            space,
            KeyPolicy {
                handover: KeyHandover::Automatic,
                new_members_read_history: false,
            },
        )
        .await
        .unwrap();
    say(&alice, &a, channel, "the secret past").await;

    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    let keys_for_bob = async {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let raw = bob.rest(&b).unwrap();
            let device = bob.my_device_id(&b).unwrap();
            if !raw
                .channel_keys(channel, &device)
                .await
                .unwrap()
                .keys
                .is_empty()
            {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "no key for bob");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    keys_for_bob.await;
    say(&alice, &a, channel, "after bob came").await;
    wait_for_window(&bob, &b, channel, "after bob came").await;
    assert!(
        !shown(&bob, &b, channel)
            .iter()
            .any(|t| t == "the secret past"),
        "{:?}",
        shown(&bob, &b, channel)
    );
    let old = bob
        .store()
        .instance(&b)
        .unwrap()
        .window(channel)
        .unwrap()
        .messages[0]
        .lock;
    assert_eq!(old, MessageLock::NotForThisDevice);
}

#[tokio::test]
async fn someone_who_leaves_loses_the_keys_of_what_comes_after() {
    let server = start_with("channel-rotate", true).await;
    let (alice, _a_events, a, space, channel, invite) = channel_pair(&server).await;
    say(&alice, &a, channel, "with bob").await;
    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    wait_for_window(&bob, &b, channel, "with bob").await;
    let bob_id = bob.store().instance(&b).unwrap().me_id().unwrap();

    alice.rest(&a).unwrap().kick(space, bob_id).await.unwrap();
    // At once: the server turns the old key down, whatever this app remembers of it.
    say(&alice, &a, channel, "without bob").await;
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    assert_eq!(raw.last().unwrap().e2ee.as_ref().unwrap().epoch, Some(2));
    let device = alice.my_device_id(&a).unwrap();
    let keys = alice
        .rest(&a)
        .unwrap()
        .channel_keys(channel, &device)
        .await
        .unwrap();
    assert_eq!(keys.current_epoch, 2);
    assert!(!keys.rotate_needed);
    let _ = bob;
}

#[tokio::test]
async fn in_an_approved_channel_nobody_gets_in_until_someone_approves() {
    let server = start_with("channel-approved", true).await;
    let (alice, _a_events, a, space, channel, invite) = channel_pair(&server).await;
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
    say(&alice, &a, channel, "members only").await;

    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    bob.load_history(
        &b,
        channel,
        hermes_client_core::store::HistoryAnchor::Latest,
    )
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    let request = loop {
        if let Some(request) = alice.key_requests(&a).into_iter().next() {
            break request;
        }
        assert!(tokio::time::Instant::now() < deadline, "no request arrived");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!shown(&bob, &b, channel).iter().any(|t| t == "members only"));
    // Read for the search before there was a key: nothing in it could be opened.
    bob.index_history(&b).await;
    let found = async || {
        let rest = bob.rest(&b).unwrap();
        let query = hermes_client_core::proto::api::SearchQuery {
            q: "members".into(),
            ..Default::default()
        };
        let found = bob.search_with(&rest, &b, &query).await.unwrap();
        found.messages.len()
    };
    assert_eq!(found().await, 0);

    alice.approve_key_request(&a, &request).await.unwrap();
    assert!(alice.key_requests(&a).is_empty());
    wait_for_window(&bob, &b, channel, "members only").await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while found().await == 0 {
        let now = tokio::time::Instant::now();
        assert!(now < deadline, "the search never learned of it");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn files_in_channels_are_encrypted_with_their_names() {
    let server = start_with("channel-files", true).await;
    let (alice, _a_events, a, _, channel, _) = channel_pair(&server).await;
    let path = server.dir.join("secret plan.txt");
    std::fs::write(&path, "the plan, again and again, ".repeat(500)).unwrap();
    let file = alice
        .upload_to(&a, channel, &path, Default::default())
        .await
        .unwrap();
    assert!(file.sealed.is_some());
    alice
        .send_message(
            &a,
            channel,
            Draft {
                content: "here".into(),
                reply_to: None,
                attachments: vec![file],
                poll: None,
            },
        )
        .unwrap();
    wait_for_window(&alice, &a, channel, "here").await;
    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    assert_eq!(raw[0].attachments[0].filename, "encrypted.bin");
    let opened = alice
        .store()
        .instance(&a)
        .unwrap()
        .window(channel)
        .unwrap()
        .messages[0]
        .attachments[0]
        .clone();
    assert_eq!(opened.filename, "secret plan.txt");
    let bytes = alice.download(&a, &opened).await.unwrap();
    assert_eq!(
        bytes,
        "the plan, again and again, ".repeat(500).into_bytes()
    );
}

#[tokio::test]
async fn a_picture_in_a_channel_has_a_sealed_preview_beside_it() {
    let server = start_with("channel-preview", true).await;
    let (alice, _a_events, a, _, channel, _) =
        channel_owner(&server, core_in(&server.dir.join("alice"))).await;
    let path = server.dir.join("photo.png");
    let picture = image::RgbImage::from_fn(1600, 1200, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 239) as u8])
    });
    picture
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    let file = alice
        .upload_to(&a, channel, &path, Default::default())
        .await
        .unwrap();
    alice
        .send_message(
            &a,
            channel,
            Draft {
                content: "look".into(),
                reply_to: None,
                attachments: vec![file],
                poll: None,
            },
        )
        .unwrap();
    wait_for_window(&alice, &a, channel, "look").await;
    let opened = alice
        .store()
        .instance(&a)
        .unwrap()
        .window(channel)
        .unwrap()
        .messages[0]
        .attachments
        .clone();
    assert_eq!(opened.len(), 1, "the preview is no file of its own");
    assert!(opened[0].has_thumb);
    let preview = alice.thumbnail(&a, &opened[0]).await.unwrap();
    let shown = image::load_from_memory(&preview).unwrap();
    assert_eq!((shown.width(), shown.height()), (400, 300));

    // It is kept on the disk as it came: encrypted. The next time nothing is downloaded.
    let kept = || -> Vec<std::path::PathBuf> {
        let folders = std::fs::read_dir(alice.paths().unwrap().pictures());
        (folders.into_iter().flatten().flatten())
            .flat_map(|f| std::fs::read_dir(f.path()).unwrap())
            .map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_none_or(|e| e != "tmp"))
            .collect()
    };
    eventually(&alice, "the preview is kept", |_| kept().len() == 1).await;
    let file = kept().remove(0);
    let sealed = std::fs::read(&file).unwrap();
    assert!(image::load_from_memory(&sealed).is_err());
    let thumb = opened[0].sealed.as_ref().unwrap().thumb.as_ref().unwrap();
    let name = file.file_stem().unwrap().to_str().unwrap().to_owned();
    assert_eq!(name, thumb.id.to_string());
    assert_eq!(alice.thumbnail(&a, &opened[0]).await.unwrap(), preview);
    // A spoiled one is not kept: the time after that it is downloaded again.
    std::fs::write(&file, b"spoiled").unwrap();
    assert!(alice.thumbnail(&a, &opened[0]).await.is_err());
    assert_eq!(alice.thumbnail(&a, &opened[0]).await.unwrap(), preview);

    let raw = alice
        .rest(&a)
        .unwrap()
        .messages(channel, &Default::default())
        .await
        .unwrap();
    assert_eq!(raw[0].attachments.len(), 2, "the file and its preview");
    assert!(raw[0].attachments.iter().all(|a| !a.has_thumb));

    // It goes with its message, and everything goes on signing out.
    eventually(&alice, "it is kept again", |_| kept().len() == 1).await;
    alice.delete_message(&a, channel, raw[0].id).await.unwrap();
    assert_eq!(kept().len(), 0);
    alice.thumbnail(&a, &opened[0]).await.ok();
    alice.logout(&a).await.unwrap();
    let left = std::fs::read_dir(alice.paths().unwrap().pictures());
    assert_eq!(left.into_iter().flatten().count(), 0);
}

#[tokio::test]
async fn encrypted_channels_are_searched_on_the_device() {
    let server = start_with("channel-search", true).await;
    let (alice, _a_events, a, space, channel, invite) = channel_pair(&server).await;
    say(&alice, &a, channel, "the blue umbrella").await;
    say(&alice, &a, channel, "a red umbrella").await;

    let search = |core: Core, inst: String, q: &'static str| async move {
        let rest = core.rest(&inst).unwrap();
        let mut res = core
            .search_with(
                &rest,
                &inst,
                &hermes_client_core::proto::api::SearchQuery {
                    q: q.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        core.open_messages(&inst, &mut res.messages).await;
        res.messages
            .into_iter()
            .map(|m| m.content)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        search(alice.clone(), a.clone(), "umbr").await,
        ["a red umbrella", "the blue umbrella"]
    );
    assert_eq!(
        search(alice.clone(), a.clone(), "blue").await,
        ["the blue umbrella"]
    );

    // A device that joins later finds the past once its pass over the history has run.
    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    wait_for_window(&bob, &b, channel, "the blue umbrella").await;
    bob.index_history(&b).await;
    assert_eq!(
        search(bob.clone(), b.clone(), "red").await,
        ["a red umbrella"]
    );
    let _ = space;

    // A deleted message is no longer found.
    let target = alice
        .store()
        .instance(&a)
        .unwrap()
        .window(channel)
        .unwrap()
        .messages[1]
        .id;
    alice.delete_message(&a, channel, target).await.unwrap();
    assert_eq!(
        search(alice.clone(), a.clone(), "red").await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_video_is_sent_with_its_size_and_poster() {
    let server = start("video-poster").await;
    let (alice, mut events) = core();
    let a = sign_up(
        &server,
        &alice,
        &mut events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let path = server.dir.join("clip.mp4");
    std::fs::write(&path, noise(4096)).unwrap();
    let mut poster = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(48, 64, image::Rgb([200, 120, 40]))
        .write_to(&mut poster, image::ImageFormat::Png)
        .unwrap();
    let info = hermes_client_core::secure::FileInfo {
        size: Some((720, 1280)),
        poster: Some(poster.into_inner()),
        waveform: None,
        duration_ms: Some(4000),
    };
    let attachment = alice.upload_with_info(&a, &path, &info).await.unwrap();
    assert_eq!(
        (attachment.width, attachment.height),
        (Some(720), Some(1280))
    );
    assert!(attachment.has_thumb, "the poster was kept");
    let thumb = alice
        .rest(&a)
        .unwrap()
        .thumbnail(attachment.id)
        .await
        .unwrap();
    assert!(image::load_from_memory(&thumb).is_ok());
}

#[tokio::test]
async fn files_come_off_encrypted_messages_and_an_empty_one_goes() {
    let server = start_with("channel-remove-file", true).await;
    let (alice, _a_events, a, _, channel, _) = channel_pair(&server).await;
    let mut files = Vec::new();
    for name in ["one.txt", "two.txt", "three.txt"] {
        let path = server.dir.join(name);
        std::fs::write(&path, name).unwrap();
        files.push(
            alice
                .upload_to(&a, channel, &path, Default::default())
                .await
                .unwrap(),
        );
    }
    let send = |content: &str, attachments: Vec<_>| {
        alice
            .send_message(
                &a,
                channel,
                Draft {
                    content: content.into(),
                    reply_to: None,
                    attachments,
                    poll: None,
                },
            )
            .unwrap();
    };
    let message = |text: &str| {
        alice
            .store()
            .instance(&a)
            .and_then(|s| s.window(channel))
            .and_then(|w| w.messages.iter().find(|m| m.content == text).cloned())
    };

    // Text with two files: one goes, the text and the other stay.
    send("note", vec![files[0].clone(), files[1].clone()]);
    wait_for_window(&alice, &a, channel, "note").await;
    let note = message("note").unwrap();
    alice
        .remove_attachment(&a, channel, note.id, files[0].id)
        .await
        .unwrap();
    let note = message("note").unwrap();
    assert_eq!(note.attachments.len(), 1);
    assert_eq!(note.attachments[0].filename, "two.txt");
    assert!(note.edited_at.is_some());
    // The last one goes too: the text stays.
    alice
        .remove_attachment(&a, channel, note.id, files[1].id)
        .await
        .unwrap();
    let note = message("note").unwrap();
    assert!(note.attachments.is_empty() && !note.deleted);

    // A file alone: when it goes nothing is left, so the message goes (the server cannot tell).
    send("", vec![files[2].clone()]);
    wait_for_window(&alice, &a, channel, "").await;
    let only = message("").unwrap();
    alice
        .remove_attachment(&a, channel, only.id, files[2].id)
        .await
        .unwrap();
    let raw = alice
        .rest(&a)
        .unwrap()
        .message(channel, only.id)
        .await
        .unwrap();
    assert!(raw.deleted);
}

#[tokio::test]
async fn a_second_account_on_one_server_stays_beside_the_first() {
    let server = start("replace").await;
    let (alice, mut events) = core();
    let inst = sign_up(
        &server,
        &alice,
        &mut events,
        "alice",
        Some(&server.setup_code),
    )
    .await;
    let (space, _) = general(&alice, &inst);
    let invite = alice
        .rest(&inst)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap();
    let (bob, mut bob_events) = core();
    sign_up(&server, &bob, &mut bob_events, "bob", Some(&invite.code)).await;

    // The same app signs in as Bob on the same address: a second account beside Alice's
    // (#100), each with its own id, token and connection.
    let alt = alice
        .login(&server.host, "bob", "correct horse")
        .await
        .unwrap();
    assert_ne!(alt, inst);
    wait_status(&mut events, &alt, ConnStatus::Connected).await;
    assert_eq!(alice.status(&inst), ConnStatus::Connected);
    let config = alice.config();
    assert_eq!(config.instance(&inst).unwrap().username, "alice");
    assert_eq!(config.instance(&alt).unwrap().username, "bob");
    assert_eq!(
        config.accounts_on_server_of(&inst),
        [inst.clone(), alt.clone()]
    );
    assert_ne!(
        config.account_colour(&inst),
        config.account_colour(&alt),
        "each account its own colour"
    );
    for id in [&inst, &alt] {
        let sessions = alice.rest(id).unwrap().sessions().await.unwrap();
        assert!(sessions.iter().any(|s| s.current), "{id} is signed in");
    }

    // Signing in again as Alice keeps her account and ends her old session there.
    let again = alice
        .login(&server.host, "alice", "correct horse")
        .await
        .unwrap();
    assert_eq!(again, inst);
    wait_status(&mut events, &inst, ConnStatus::Connected).await;
    assert_eq!(alice.config().instances.len(), 2);

    let check = common::plain_sign_in(&server, "alice", "Check").await;
    let sessions = check.sessions().await.unwrap();
    assert_eq!(
        sessions.len(),
        2,
        "Alice's new session and the check's: the replaced one ended"
    );
}

#[tokio::test]
async fn a_linked_device_reads_the_past_once_the_numbers_match() {
    use hermes_client_core::key_recovery::LinkStage;
    let server = start("e2ee-link").await;
    let (alice, _a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    bob.load_history(&b, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    alice
        .send_message(&a, dm, draft("from before the laptop"))
        .unwrap();
    wait_for_window(&bob, &b, dm, "from before the laptop").await;

    let (laptop, _l_events, l) = new_device(&server, "bob").await;
    laptop
        .load_history(&l, dm, hermes_client_core::store::HistoryAnchor::Latest)
        .await
        .unwrap();
    assert!(!reads(&laptop, &l, dm, "from before the laptop"));

    // The laptop asks; Bob's first device hears it and answers.
    let id = laptop.ask_for_keys(&l).await.unwrap();
    wait_links(&bob, &b, "bob hears the request", |links| {
        links.iter().any(|v| v.id == id && !v.asking)
    })
    .await;
    bob.answer_key_link(&b, id).await.unwrap();
    let number = |links: &[hermes_client_core::key_recovery::KeyLinkView]| {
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
    let on_phone = wait_links(&bob, &b, "bob's device shows a number", |l| {
        number(l).is_some()
    })
    .await;
    assert_eq!(
        number(&on_laptop),
        number(&on_phone),
        "both show the same number"
    );

    bob.confirm_key_link(&b, id).await.unwrap();
    wait_links(&laptop, &l, "the keys arrive", |links| {
        links
            .iter()
            .any(|v| v.id == id && v.stage == LinkStage::Done)
    })
    .await;
    wait_for_window(&laptop, &l, dm, "from before the laptop").await;
}

#[tokio::test]
async fn a_recovery_key_brings_the_keys_back_and_a_wrong_one_does_not() {
    let server = start("e2ee-recovery").await;
    let (alice, _a_events, a, bob, _b_events, b, dm) = dm_pair(&server).await;
    alice
        .send_message(&a, dm, draft("kept by the recovery key"))
        .unwrap();
    wait_for_window(&bob, &b, dm, "kept by the recovery key").await;

    let text = Core::new_recovery_key();
    bob.turn_on_recovery_key(&b, &text).await.unwrap();
    assert!(bob.recovery_key_on(&b));
    assert!(bob.backed_up_at(&b).is_some());

    // Every device of Bob's is gone; a new one has only the key he wrote down.
    drop(bob);
    let (tablet, _t_events, t) = new_device(&server, "bob").await;
    let wrong = Core::new_recovery_key();
    assert!(tablet.restore_with_recovery_key(&t, &wrong).await.is_err());
    assert!(
        tablet
            .restore_with_recovery_key(&t, "nonsense")
            .await
            .is_err()
    );
    let new = tablet
        .restore_with_recovery_key(&t, &text.to_lowercase())
        .await
        .unwrap();
    assert!(new > 0);
    assert!(tablet.recovery_key_on(&t));
    wait_for_window(&tablet, &t, dm, "kept by the recovery key").await;

    tablet.turn_off_recovery_key(&t).await.unwrap();
    assert!(!tablet.recovery_key_on(&t));
    assert!(
        tablet
            .rest(&t)
            .unwrap()
            .key_backup()
            .await
            .unwrap()
            .is_none()
    );
}

/// What is said of a file in an encrypted channel (covered, described) reaches the reader, a search
/// by kind finds it there, who reacted can be opened, and my messages can be saved as text.
#[tokio::test]
async fn described_files_are_found_and_exported() {
    use hermes_client_core::proto::api::{SearchHas, SearchQuery};
    let server = start_with("described-files", true).await;
    let (alice, _a_events, a, _, channel, invite) = channel_pair(&server).await;
    let path = server.dir.join("cat.png");
    std::fs::write(&path, b"not really a picture").unwrap();
    let progress = std::sync::Arc::<hermes_client_core::progress::Progress>::default();
    let upload = alice.upload_to(&a, channel, &path, Default::default());
    let mut file = progress.clone().watch(upload).await.unwrap();
    assert_eq!(progress.part(), Some(1.), "all of it went up");
    let sealed = file.sealed.as_mut().unwrap();
    sealed.spoiler = true;
    sealed.alt = Some("a cat".into());
    let draft = Draft {
        content: "look".into(),
        attachments: vec![file],
        ..Draft::default()
    };
    alice.send_message(&a, channel, draft).unwrap();
    say(&alice, &a, channel, "plain words").await;

    let (bob, _b_events, b) = join(&server, &invite).await;
    bob.open_channel(&b, channel).await.unwrap();
    wait_for_window(&bob, &b, channel, "look").await;
    let message = {
        let store = bob.store();
        let window = store.instance(&b).unwrap().window(channel).unwrap();
        (window
            .messages
            .iter()
            .find(|m| m.content == "look")
            .cloned())
        .unwrap()
    };
    let sealed = message.attachments[0].sealed.as_ref().unwrap();
    assert!(sealed.spoiler);
    assert_eq!(sealed.alt.as_deref(), Some("a cat"));

    bob.index_history(&b).await;
    let rest = bob.rest(&b).unwrap();
    for (has, wanted) in [(SearchHas::Image, 1), (SearchHas::Sound, 0)] {
        let query = SearchQuery {
            has: Some(has),
            ..SearchQuery::default()
        };
        let found = bob.search_with(&rest, &b, &query).await.unwrap();
        assert_eq!(found.messages.len(), wanted, "{has:?}");
    }

    let text = alice.readable_export(&a, 0).await.unwrap();
    assert!(text.contains("look [file: cat.png]"), "{text}");
    assert!(text.contains("plain words"), "{text}");
}
