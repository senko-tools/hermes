//! Load on the server's voice registry lock (#103): several rooms of voicebots all speaking
//! (50 audio datagrams a second each) and screen sharers sending large frames at 60 fps, then
//! the lock's wait and hold times from `GET /admin/health`.
//!
//! The server runs in a process of its own, so its CPU can be watched apart from the bots':
//!
//! ```text
//! cargo run --release -p hermes-voicebot --example voice_load -- server --seconds 300
//! #   prints "link: https://127.0.0.1:<port>/invite/<code>#<fingerprint>"
//! cargo run --release -p hermes-voicebot --example voice_load -- bots --link <link> \
//!     --rooms 4 --per-room 5 --sharers 2 --frame-kb 50 --duration 60
//! ```
//! Meanwhile sample the server's CPU, e.g. `(Get-Process -Id <pid>).TotalProcessorTime` on
//! Windows or `ps -o pcpu -p <pid>` on Linux. The server also prints its health every 10 s.
//! The lock times count from the server's start, so the joins are in them too.

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use hermes_client_core::address::InviteLink;
use hermes_client_core::proto::api::{CreateChannelRequest, CreateInviteRequest};
use hermes_client_core::proto::models::ChannelKind;
use hermes_client_core::voice::ScreenFrame;
use hermes_client_core::{Core, VoiceStatus};
use hermes_voicebot::{Bot, Login, signal};

#[derive(Parser)]
#[command(about = "Hermes voice registry load test (#103)")]
struct Args {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// A scratch server with voice (as the tests start it); prints its invite link.
    Server {
        /// Seconds to run before stopping.
        #[arg(long, default_value_t = 300)]
        seconds: u64,
    },
    /// Bots against a server started with `server`.
    Bots {
        /// The link the server printed (its first-start invite: the first user is the admin).
        #[arg(long)]
        link: String,
        #[arg(long, default_value_t = 4)]
        rooms: usize,
        /// Speaking bots in each room.
        #[arg(long, default_value_t = 5)]
        per_room: usize,
        /// Screen sharers (the first bot of the first rooms); everyone else in their room
        /// watches them.
        #[arg(long, default_value_t = 2)]
        sharers: usize,
        /// Size of a screen share frame; every 120th (a keyframe) is four times as large.
        #[arg(long, default_value_t = 50)]
        frame_kb: usize,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        /// Seconds of full load.
        #[arg(long, default_value_t = 60)]
        duration: u64,
    },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "error,rustls_platform_verifier=off".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let result = match args.mode {
        Mode::Server { seconds } => runtime.block_on(server(seconds)),
        Mode::Bots {
            link,
            rooms,
            per_room,
            sharers,
            frame_kb,
            fps,
            duration,
        } => runtime.block_on(bots(Load {
            link,
            rooms,
            per_room,
            sharers,
            frame_kb,
            fps,
            duration,
        })),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn server(seconds: u64) -> Result<(), String> {
    // Every bot comes from 127.0.0.1 with a gateway and a few HTTP connections.
    let server = hermes_server::testing::spawn("voice-load", true, |c| {
        c.limits.max_connections_per_ip = 4096;
    })
    .await;
    println!("link: {}", server.link);
    println!("pid: {}", std::process::id());
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let report = hermes_server::health::report(&server.state);
        println!("{}\n", hermes_server::health::describe(&report));
    }
    Ok(())
}

struct Load {
    link: String,
    rooms: usize,
    per_room: usize,
    sharers: usize,
    frame_kb: usize,
    fps: u32,
    duration: u64,
}

async fn bots(load: Load) -> Result<(), String> {
    let link = InviteLink::parse(&load.link).map_err(|e| e.to_string())?;
    let login = |username: String, invite: &str| Login {
        server: link.host.clone(),
        fingerprint: link.fingerprint,
        username,
        password: "load test password".into(),
        register: Some(Some(invite.to_owned())),
    };
    let owner = Bot::connect(&login("owner".into(), &link.code), false).await?;
    let space = owner
        .core
        .store()
        .instance(&owner.inst)
        .and_then(|s| s.spaces.keys().next().copied())
        .ok_or("the owner is in no space")?;
    let rest = owner.core.rest(&owner.inst).map_err(|e| e.to_string())?;
    for room in 0..load.rooms {
        rest.create_channel(
            space,
            &CreateChannelRequest {
                kind: ChannelKind::Voice,
                name: format!("Load {room}"),
                parent_id: None,
                topic: None,
                bitrate: None,
                user_limit: None,
                overrides: Vec::new(),
            },
        )
        .await
        .map_err(|e| format!("cannot create a voice channel: {e}"))?;
    }
    let invite = rest
        .create_invite(
            space,
            &CreateInviteRequest {
                max_uses: Some((load.rooms * load.per_room) as u32),
                expires_in_secs: None,
            },
        )
        .await
        .map_err(|e| format!("cannot create an invite: {e}"))?
        .code;

    // A steady tone keeps every microphone sending (its 5 ms fades come once in 10 s).
    let tone = signal::bursts(1, 10_000, 0);
    let mut rooms: Vec<Vec<Bot>> = Vec::new();
    let started = Instant::now();
    for room in 0..load.rooms {
        let mut bots = Vec::new();
        for i in 0..load.per_room {
            let bot = Bot::connect(&login(format!("r{room}b{i}"), &invite), false).await?;
            bot.play(tone.clone(), true);
            bot.join(&format!("Load {room}")).await?;
            bots.push(bot);
        }
        rooms.push(bots);
    }
    eprintln!(
        "{} bots in {} rooms joined in {:.1} s",
        load.rooms * load.per_room,
        load.rooms,
        started.elapsed().as_secs_f32()
    );

    // Sharers start, and the rest of their room watches them.
    let sent = Arc::new(AtomicU64::new(0));
    let dropped = Arc::new(AtomicU64::new(0));
    let mut senders = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(load.duration);
    for bots in rooms.iter().take(load.sharers) {
        let sharer = bots[0].core.clone();
        sharer
            .start_screen_share(hermes_client_core::voice::ShareCaps::default())
            .map_err(|e| e.to_string())?;
        for watcher in &bots[1..] {
            watch_first_sharer(&watcher.core).await?;
        }
        let (sent, dropped) = (sent.clone(), dropped.clone());
        let size = load.frame_kb * 1024;
        let fps = load.fps;
        senders.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(fps)));
            let begin = Instant::now();
            let mut n = 0u64;
            while Instant::now() < deadline {
                tick.tick().await;
                let keyframe = n.is_multiple_of(120);
                let len = if keyframe { size * 4 } else { size };
                let frame = ScreenFrame {
                    keyframe,
                    width: 1920,
                    height: 1080,
                    timestamp: begin.elapsed().as_millis() as u32,
                    data: (0..len).map(|i| (i as u64 ^ n) as u8).collect(),
                    ..ScreenFrame::default()
                };
                let counter = if sharer.send_screen_frame(frame) {
                    &sent
                } else {
                    &dropped
                };
                counter.fetch_add(1, Ordering::Relaxed);
                n += 1;
            }
            sharer.stop_screen_share();
        }));
    }
    eprintln!(
        "{} sharers sending {} KB frames at {} fps; running for {} s",
        senders.len(),
        load.frame_kb,
        load.fps,
        load.duration
    );

    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let connected = rooms
            .iter()
            .flatten()
            .filter(|b| matches!(b.status(), VoiceStatus::Connected { .. }))
            .count();
        eprintln!(
            "frames sent {}, dropped {}; bots connected {connected}/{}",
            sent.load(Ordering::Relaxed),
            dropped.load(Ordering::Relaxed),
            load.rooms * load.per_room
        );
    }
    for task in senders {
        let _ = task.await;
    }

    let health = rest
        .admin_health()
        .await
        .map_err(|e| format!("cannot read the health report: {e}"))?;
    let v = &health.voice;
    let l = &v.lock;
    let us = |ns: u64| ns as f64 / 1000.0;
    println!(
        "voice: {} connections, {} rooms, {} people, {} shares",
        v.connections, v.rooms, v.members, v.shares
    );
    println!(
        "screen frames: {} sent, {} dropped by the sharers",
        sent.load(Ordering::Relaxed),
        dropped.load(Ordering::Relaxed)
    );
    println!("registry lock taken {} times", l.samples);
    println!(
        "wait: p50 {:.3} us, p99 {:.3} us, max {:.3} us",
        us(l.wait_p50_ns),
        us(l.wait_p99_ns),
        us(l.wait_max_ns)
    );
    println!(
        "hold: p50 {:.3} us, p99 {:.3} us, max {:.3} us",
        us(l.hold_p50_ns),
        us(l.hold_p99_ns),
        us(l.hold_max_ns)
    );
    for bot in rooms.iter().flatten() {
        bot.leave().await;
    }
    Ok(())
}

/// Waits until `core` sees a sharer in its room and watches them.
async fn watch_first_sharer(core: &Core) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        let sharers: Vec<_> = core
            .screen_sharers()
            .into_iter()
            .map(|(_, u)| (u, hermes_client_core::proto::voice::VideoLayer::High))
            .collect();
        if !sharers.is_empty() {
            core.watch_screens(&sharers);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("no sharer appeared".into())
}
