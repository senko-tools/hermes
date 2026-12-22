//! Running the server until it is told to stop, then shutting down gracefully (PLAN.md 9.1).

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinError;

use crate::state::AppState;
use crate::tls::Tls;
use crate::{api, files, voice};

/// How long open requests may take to finish after the shutdown signal. Together with closing
/// the database this stays within the 10 s the plan allows.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

/// How long QUIC gets to tell clients the connection is closing.
const QUIC_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// How long the calls task gets to post the "Call ended" messages of the calls cut off by the
/// shutdown (a database write each).
const CALLS_TIMEOUT: Duration = Duration::from_secs(1);

/// Serves on every listener in `tcp` (and voice on each of `quic`, see
/// [`voice::endpoint::bind`]) until `signal`
/// completes, then stops accepting connections, closes every gateway connection with 4100 and
/// every QUIC connection, waits up to [`DRAIN_TIMEOUT`] for open requests, ends the running
/// voice rooms (posting their DM call messages) and closes the database. Logs
/// `Hermes is ready on <address>, ...` once serving.
pub async fn run(
    state: Arc<AppState>,
    tcp: Vec<TcpListener>,
    tls: Tls,
    quic: Vec<quinn::Endpoint>,
    signal: impl Future<Output = ()> + Send,
) -> io::Result<()> {
    let listening: Vec<String> = tcp
        .iter()
        .map(|l| l.local_addr().map(|a| a.to_string()))
        .collect::<io::Result<_>>()?;
    let app = api::router(state.clone());
    let cleanup = tokio::spawn(files::cleanup_task(state.clone()));
    let maintenance = tokio::spawn(crate::maintenance::task(state.clone()));
    let refresh = tokio::spawn(crate::users::refresh_task(state.clone()));
    let last_online = tokio::spawn(crate::gateway::last_online::flush_task(state.clone()));
    let limits_report = tokio::spawn(crate::ratelimit::report_task());
    let (calls_stop, calls_stopped) = oneshot::channel::<()>();
    let calls = state.voice.take_after().map(|rx| {
        let stop = async move {
            let _ = calls_stopped.await;
        };
        tokio::spawn(voice::calls::task(state.clone(), rx, stop))
    });
    let voice_tasks: Vec<_> = quic
        .iter()
        .map(|endpoint| tokio::spawn(voice::endpoint::serve(state.clone(), endpoint.clone())))
        .collect();
    let reload = tls.reloader().cloned().map(|r| tokio::spawn(r.watch()));
    let (stop, stopped) = oneshot::channel::<()>();
    let graceful = {
        let state = state.clone();
        async move {
            let _ = stopped.await;
            state.gateway.shut_down();
        }
    };
    let caps = api::conn_limit::Caps {
        total: state.config().limits.max_connections,
        per_ip: state.config().limits.max_connections_per_ip,
        trusted_proxies: state.config().network.trusted_proxies.as_slice().into(),
    };
    let mut server = tokio::spawn(async move { api::serve(tcp, &tls, app, caps, graceful).await });
    tracing::info!("Hermes is ready on {}", listening.join(", "));

    let result = tokio::select! {
        result = &mut server => joined(result),
        () = signal => {
            tracing::info!("shutting down");
            let _ = stop.send(());
            for quic in &quic {
                quic.close(0u32.into(), b"server restarting");
            }
            match tokio::time::timeout(DRAIN_TIMEOUT, &mut server).await {
                Ok(result) => joined(result),
                Err(_) => {
                    tracing::warn!(
                        "requests still running after {}s; closing them",
                        DRAIN_TIMEOUT.as_secs()
                    );
                    server.abort();
                    Ok(())
                }
            }
        }
    };
    cleanup.abort();
    maintenance.abort();
    refresh.abort();
    last_online.abort();
    limits_report.abort();
    for quic in &quic {
        quic.close(0u32.into(), b"server restarting");
    }
    // All are closing at once, so waiting for them in turn takes no longer.
    let idle = async {
        for quic in &quic {
            quic.wait_idle().await;
        }
    };
    let _ = tokio::time::timeout(QUIC_CLOSE_TIMEOUT, idle).await;
    for task in voice_tasks {
        task.abort();
    }
    // Leave every room now rather than whenever each connection's task gets to it, so the calls
    // task sees every "Call ended" before it is told to stop.
    state.voice.close_all(&state);
    let _ = calls_stop.send(());
    if let Some(mut calls) = calls
        && tokio::time::timeout(CALLS_TIMEOUT, &mut calls)
            .await
            .is_err()
    {
        tracing::warn!("call messages still being posted; dropping them");
        calls.abort();
    }
    if let Some(reload) = reload {
        reload.abort();
    }
    if let Err(err) = crate::gateway::last_online::flush(&state).await {
        tracing::warn!("could not note who was last online: {err}");
    }
    state.db.close().await;
    if result.is_ok() {
        tracing::info!("Hermes stopped");
    }
    result
}

fn joined(result: Result<io::Result<()>, JoinError>) -> io::Result<()> {
    result.unwrap_or_else(|err| Err(io::Error::other(format!("server task failed: {err}"))))
}

/// Completes on Ctrl+C / SIGINT, and on SIGTERM on unix.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!("cannot listen for Ctrl+C: {err}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
            }
            Err(err) => {
                tracing::error!("cannot listen for SIGTERM: {err}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
