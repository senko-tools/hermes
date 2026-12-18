//! Voice end to end (PLAN.md section 19, "Voice"): two voicebots in one room on a real server,
//! one playing tone bursts and the other recording, measuring loss and latency; then the same
//! with the `hermes-voicebot` binary and WAV files.
//!
//! Tests named `timing_*` depend on how fast the machine is; CI runs them in a step of their own
//! that only warns when they fail (`.github/workflows/ci.yml`).

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_client_core::address::{Fingerprint, HostPort, InviteLink};
use hermes_client_core::proto::api::CreateInviteRequest;
use hermes_client_core::{Core, CoreOptions};
use hermes_server::config::RegistrationMode;
use hermes_server::state::AppState;
use hermes_voicebot::{Bot, Login, signal, wav};

/// A server with voice from `hermes_server::testing`, with what these tests use of its invite
/// link.
struct TestServer {
    host: HostPort,
    setup_code: String,
    fingerprint: Fingerprint,
    state: Arc<AppState>,
    dir: PathBuf,
    _server: hermes_server::testing::TestServer,
}

async fn start(name: &str) -> TestServer {
    let server = hermes_server::testing::spawn(&format!("voicebot-{name}"), true, |c| {
        c.registration.mode = RegistrationMode::InviteOnly;
    })
    .await;
    let link = InviteLink::parse(&server.link).unwrap();
    TestServer {
        host: HostPort::parse(&server.host()).unwrap(),
        setup_code: link.code,
        fingerprint: link.fingerprint.unwrap(),
        state: server.state.clone(),
        dir: server.dir.clone(),
        _server: server,
    }
}

fn login(server: &TestServer, username: &str, invite: &str) -> Login {
    Login {
        server: server.host.clone(),
        fingerprint: Some(server.fingerprint),
        username: username.into(),
        password: "correct horse".into(),
        register: Some(Some(invite.into())),
    }
}

/// A user who owns the space and hands out invites.
async fn owner(server: &TestServer) -> (Core, String) {
    let (core, _events) = Core::new(Default::default(), CoreOptions::in_memory("test"));
    core.trust_fingerprint(&server.host, server.fingerprint)
        .unwrap();
    let inst = core
        .register(
            &server.host,
            "owner",
            "correct horse",
            Some(&server.setup_code),
        )
        .await
        .unwrap();
    (core, inst)
}

async fn invite(core: &Core, inst: &str, server: &TestServer) -> String {
    let space = *server.state.cache().spaces.keys().next().unwrap();
    core.rest(inst)
        .unwrap()
        .create_invite(space, &CreateInviteRequest::default())
        .await
        .unwrap()
        .code
}

/// Two voicebots in one room: `speaker` plays six tone bursts and `listener` records them.
///
/// A loaded machine (a full parallel `cargo test --workspace` runs several heavy test binaries
/// at once) can stall the bots long enough to miss a burst or hear two late, so a measurement
/// that misses the limits is taken once more with fresh bots, and only the second one fails the
/// test. A real regression misses both; both reports are printed.
#[tokio::test]
async fn timing_two_voicebots_measure_loss_and_latency() {
    let server = start("bots").await;
    let (owner, inst) = owner(&server).await;
    let first = measure(&server, &owner, &inst, 1).await;
    println!("attempt 1: {first:?}");
    let Err(why) = within_limits(&first) else {
        return;
    };
    println!("attempt 1 missed the limits ({why}); measuring again with fresh bots");
    let second = measure(&server, &owner, &inst, 2).await;
    println!("attempt 2: {second:?}");
    if let Err(why) = within_limits(&second) {
        panic!("{why}\nattempt 1: {first:?}\nattempt 2: {second:?}");
    }
}

/// Whether a measurement is within the limits for this machine.
fn within_limits(report: &signal::Report) -> Result<(), String> {
    // Shared CI runners (two clients and a server on two slow vCPUs) can stall for a moment;
    // the strict numbers are for real machines.
    let ci = std::env::var_os("CI").is_some();
    // One burst of six lost is 10-17 % loss, so the loss limit follows the bursts allowed.
    let (min_heard, max_loss, max_median) = if ci {
        (5, 20.0, 750.0)
    } else {
        (6, 10.0, 250.0)
    };
    if report.heard_bursts < min_heard {
        return Err(format!(
            "heard {} bursts, fewer than {min_heard}",
            report.heard_bursts
        ));
    }
    if report.loss_pct >= max_loss {
        return Err(format!("{} % loss, {max_loss} % allowed", report.loss_pct));
    }
    // Locally: jitter buffer (40–60 ms) + a frame + scheduling.
    match report.median_latency_ms() {
        Some(median) if (0.0..max_median).contains(&median) => Ok(()),
        median => Err(format!(
            "median latency {median:?} ms, under {max_median} ms allowed"
        )),
    }
}

/// One measurement with a fresh pair of bots (named after `attempt`), who leave afterwards.
async fn measure(server: &TestServer, owner: &Core, inst: &str, attempt: u32) -> signal::Report {
    let code = invite(owner, inst, server).await;
    let listener = Bot::connect(&login(server, &format!("listener{attempt}"), &code), false)
        .await
        .unwrap();
    let speaker = Bot::connect(&login(server, &format!("speaker{attempt}"), &code), false)
        .await
        .unwrap();
    listener.join("General").await.unwrap();

    let sent = signal::bursts(6, 160, 340);
    speaker.play(sent.clone(), false);
    speaker.join("general").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !speaker.finished_playing() {
        assert!(Instant::now() < deadline, "playing takes too long");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await;

    let (heard, heard_at) = listener.recording();
    let sent_at = speaker.source_start().unwrap();
    let heard_at = heard_at.unwrap();
    let ms = |t: Instant| t.duration_since(heard_at.min(sent_at)).as_secs_f64() * 1000.0;
    let report = signal::compare(&sent, ms(sent_at), &heard, ms(heard_at));
    // Not timing: wrong in every attempt, so not retried.
    assert_eq!(report.sent_bursts, 6, "{report:?}");
    assert!(matches!(
        listener.status(),
        hermes_client_core::VoiceStatus::Connected { .. }
    ));
    speaker.leave().await;
    listener.leave().await;
    report
}

#[tokio::test]
async fn the_voicebot_binary_plays_and_records_wav_files() {
    let server = start("cli").await;
    let (owner, inst) = owner(&server).await;
    let dir = server.dir.clone();
    let tone = dir.join("tone.wav");
    let out = dir.join("out.wav");
    // A 44.1 kHz stereo file, to go through the resampler too.
    let bursts = hermes_voicebot::signal::bursts(4, 200, 300);
    let resampled: Vec<f32> = (0..bursts.len() * 441 / 480)
        .flat_map(|i| {
            let s = bursts[i * 480 / 441];
            [s, s]
        })
        .collect();
    wav::write(
        &tone,
        &wav::Wav {
            rate: 44_100,
            channels: 2,
            samples: resampled,
        },
    )
    .unwrap();

    let bot = |user: &str, code: &str| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_hermes-voicebot"));
        cmd.args([
            "--server",
            &server.host.to_string(),
            "--fingerprint",
            &server.fingerprint.to_string(),
            "--user",
            user,
            "--password",
            "correct horse",
            "--register",
            "--invite",
            code,
            "--join",
            "General",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
        cmd
    };
    let code = invite(&owner, &inst, &server).await;
    let mut listener = bot("listener", &code)
        .args(["--record", out.to_str().unwrap(), "--duration", "6"])
        .spawn()
        .unwrap();
    // Start the speaker once the listener is in the room.
    let deadline = Instant::now() + Duration::from_secs(20);
    while server.state.cache().voice_states.is_empty() {
        assert!(Instant::now() < deadline, "the listener did not join");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut speaker = bot("speaker", &code)
        .args(["--play", tone.to_str().unwrap()])
        .spawn()
        .unwrap();
    let (speaker, listener) =
        tokio::task::spawn_blocking(move || (speaker.wait(), listener.wait()))
            .await
            .unwrap();
    assert!(speaker.unwrap().success());
    assert!(listener.unwrap().success());

    let recorded = wav::read(&out).unwrap();
    assert_eq!((recorded.rate, recorded.channels), (48_000, 1));
    let (onsets, _) = signal::onsets(&recorded.samples);
    assert_eq!(onsets.len(), 4, "{onsets:?}");
}
