//! The voice server's QUIC connection: finding and reaching its endpoint (Happy Eyeballs, the
//! pinned certificate), transport settings, and the control stream's frames.

use super::*;

/// Resolves the endpoint of a `/voice/join` answer and connects with the pinned certificate.
pub(super) async fn connect(
    join: &VoiceJoinResponse,
) -> std::result::Result<quinn::Connection, String> {
    let started = std::time::Instant::now();
    connect_quic(&join.quic)
        .await
        .map(|(addr, conn)| {
            tracing::info!(
                "voice: connected to {addr} in {} ms",
                started.elapsed().as_millis()
            );
            conn
        })
        .map_err(|e| e.to_string())
}

/// Why a voice (QUIC) connection could not be made.
#[derive(Debug, Clone)]
pub enum QuicError {
    /// The host did not resolve, or the certificate fingerprint was not valid.
    Setup(String),
    /// Every address failed: each with why.
    Addresses(Vec<(SocketAddr, String)>),
}

impl std::fmt::Display for QuicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QuicError::Setup(e) => write!(f, "Voice connection failed: {e}"),
            QuicError::Addresses(failed) => {
                let all_timed_out = failed.iter().all(|(_, e)| e == TIMED_OUT);
                if all_timed_out {
                    write!(f, "Voice connection timed out (is UDP blocked?)")?;
                } else {
                    write!(f, "Voice connection failed")?;
                }
                for (n, (addr, e)) in failed.iter().enumerate() {
                    write!(f, "{} {addr}: {e}", if n == 0 { ":" } else { ";" })?;
                }
                Ok(())
            }
        }
    }
}

pub(super) const TIMED_OUT: &str = "timed out";

/// The addresses `host` resolves to, without repeats, in the order to try them (see `net`).
pub async fn resolve(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    crate::net::resolve(host, port).await
}

/// Connects to the voice endpoint `quic` with Happy Eyeballs (`net::happy_connect`): a server
/// whose IPv6 does not reach it is still reached over IPv4 a quarter second later, as the
/// gateway is. Returns the address that answered.
pub async fn connect_quic(
    quic: &hermes_proto::api::QuicEndpoint,
) -> std::result::Result<(SocketAddr, quinn::Connection), QuicError> {
    let host = quic.host.as_str();
    let addrs = resolve(host, quic.port)
        .await
        .map_err(|e| QuicError::Setup(e.to_string()))?;
    if addrs.is_empty() {
        return Err(QuicError::Setup("no address".into()));
    }
    // The attempts overlap, so each may take the whole timeout.
    connect_any(quic, &addrs, CONNECT_TIMEOUT).await
}

/// [`connect_quic`] over `addrs` (as resolved), giving each `each` to answer.
pub async fn connect_any(
    quic: &hermes_proto::api::QuicEndpoint,
    addrs: &[SocketAddr],
    each: Duration,
) -> std::result::Result<(SocketAddr, quinn::Connection), QuicError> {
    let connect = |addr| connect_addr(quic, addr, each);
    crate::net::happy_connect(&quic.host, addrs, each, connect)
        .await
        .map_err(|failed| {
            let why: Vec<String> = failed.iter().map(|(a, e)| format!("{a}: {e}")).collect();
            crate::net::connect_failed(&quic.host, &format!("voice: {}", why.join("; ")));
            QuicError::Addresses(failed)
        })
}

/// Connects to the voice endpoint `quic` at `addr` only, with the pinned certificate.
pub async fn connect_addr(
    quic: &hermes_proto::api::QuicEndpoint,
    addr: SocketAddr,
    timeout: Duration,
) -> std::result::Result<quinn::Connection, String> {
    let fingerprint = Fingerprint::parse(&quic.cert_sha256).map_err(|e| e.to_string())?;
    let crypto = crate::tls::voice_config(fingerprint).map_err(|e| e.to_string())?;
    let crypto = QuicClientConfig::try_from(crypto).map_err(|e| e.to_string())?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport_config()));
    let bind: SocketAddr = if addr.is_ipv6() {
        "[::]:0".parse().expect("valid")
    } else {
        "0.0.0.0:0".parse().expect("valid")
    };
    let mut endpoint = client_endpoint(bind).map_err(|e| e.to_string())?;
    endpoint.set_default_client_config(config);
    let host = quic.host.as_str();
    let server_name = if host.parse::<std::net::IpAddr>().is_ok() || host.is_empty() {
        "hermes-voice"
    } else {
        host
    };
    let connecting = endpoint
        .connect(addr, server_name)
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(timeout, connecting).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err(TIMED_OUT.to_owned()),
    }
}

/// The voice connection's endpoint. In debug builds `HERMES_NET_SHAPE` puts a network shaper
/// under its socket (see `shaper`); release builds do not have it.
fn client_endpoint(bind: SocketAddr) -> std::io::Result<quinn::Endpoint> {
    #[cfg(debug_assertions)]
    if let Some(shape) = super::shaper::from_env() {
        return super::shaper::client_endpoint(bind, &shape);
    }
    quinn::Endpoint::client(bind)
}

pub(super) fn transport_config() -> quinn::TransportConfig {
    let mut transport = quinn::TransportConfig::default();
    if let Ok(idle) = quinn::IdleTimeout::try_from(Duration::from_millis(voice::IDLE_TIMEOUT_MS)) {
        transport.max_idle_timeout(Some(idle));
    }
    transport.keep_alive_interval(Some(Duration::from_millis(voice::KEEP_ALIVE_MS)));
    // One stream per screen share frame; the server writes them one at a time.
    transport.max_concurrent_uni_streams(32u32.into());
    transport.stream_receive_window(voice::VIDEO_STREAM_WINDOW.into());
    transport.receive_window(voice::VIDEO_CONNECTION_WINDOW.into());
    transport.send_window(u64::from(voice::VIDEO_SEND_WINDOW));
    if let Some(congestion) = congestion_from_env() {
        transport.congestion_controller_factory(congestion);
    }
    transport
}

/// `HERMES_CONGESTION=bbr` (or `newreno`, `cubic`) picks the voice connection's congestion
/// controller, to compare them on poor links (with the debug network shaper). Unset: quinn's
/// default, Cubic.
fn congestion_from_env() -> Option<Arc<dyn quinn::congestion::ControllerFactory + Send + Sync>> {
    let name = std::env::var("HERMES_CONGESTION").ok()?;
    let factory: Arc<dyn quinn::congestion::ControllerFactory + Send + Sync> =
        match name.trim().to_ascii_lowercase().as_str() {
            "bbr" => Arc::new(quinn::congestion::BbrConfig::default()),
            "newreno" => Arc::new(quinn::congestion::NewRenoConfig::default()),
            "cubic" => Arc::new(quinn::congestion::CubicConfig::default()),
            other => {
                tracing::warn!("HERMES_CONGESTION={other} is not bbr, newreno or cubic: ignored");
                return None;
            }
        };
    tracing::info!("voice connection congestion control: {name}");
    Some(factory)
}

pub(super) async fn write(
    send: &mut quinn::SendStream,
    msg: &ClientControl,
) -> std::result::Result<(), ()> {
    send.write_all(&voice::encode_frame(msg))
        .await
        .map_err(|_| ())
}

/// Reads control frames until the stream ends or a frame is invalid.
pub(super) async fn read_frames(mut recv: quinn::RecvStream, frames: mpsc::Sender<ServerControl>) {
    loop {
        let mut prefix = [0u8; 4];
        if recv.read_exact(&mut prefix).await.is_err() {
            return;
        }
        let Some(len) = voice::frame_len(prefix) else {
            return;
        };
        let mut body = vec![0u8; len];
        if recv.read_exact(&mut body).await.is_err() {
            return;
        }
        // Frames this client does not know (newer servers) are skipped.
        if let Ok(msg) = serde_json::from_slice(&body)
            && frames.send(msg).await.is_err()
        {
            return;
        }
    }
}
