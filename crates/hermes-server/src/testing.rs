//! A real server for the clients' tests (feature `testing`): self-signed TLS on 127.0.0.1, its
//! own temporary data directory, and limits high enough never to get in a test's way.
//!
//! The server's own tests use `tests/common`, which runs without TLS and adds a JSON client.

pub mod mail;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::config::{Config, RegistrationMode, TlsMode};
use crate::state::AppState;

/// A running server; dropping it stops the server and removes its directory (at process exit at
/// the latest, see [`remove_dir`]).
pub struct TestServer {
    pub port: u16,
    /// The first-start invite link (`https://127.0.0.1:<port>/invite/<code>#<fingerprint>`).
    pub link: String,
    pub state: Arc<AppState>,
    /// Its directory; the data is in `data` inside, and tests may put files here.
    pub dir: PathBuf,
    shutdown: Arc<Notify>,
}

impl TestServer {
    /// `127.0.0.1:<port>`.
    pub fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// Runs `sql` on its database, for tests that need a server that misbehaves.
    pub async fn sql(&self, sql: String) {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&self.state.db.write)
            .await
            .expect("the test's sql runs");
    }

    /// The code of [`TestServer::link`].
    pub fn setup_code(&self) -> &str {
        let path = self.link.split('#').next().unwrap_or_default();
        path.rsplit('/').next().unwrap_or_default()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.notify_one();
        close_db(&self.state);
        remove_dir(&self.dir);
    }
}

/// Closes the server's database so that its files can be removed (Windows cannot delete an open
/// file).
///
/// The server closes it itself once it has stopped, but that happens on the test's runtime, which
/// cannot run while this drop does (the usual `#[tokio::test]` runtime has one thread) and is
/// dropped right after the test body. So the pools are closed from a thread with a runtime of its
/// own, giving up after a few seconds should a connection still be checked out.
fn close_db(state: &AppState) {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
            else {
                return;
            };
            runtime.block_on(async {
                let close = async {
                    state.db.read.close().await;
                    state.db.write.close().await;
                };
                let _ = tokio::time::timeout(Duration::from_secs(3), close).await;
            });
        });
    });
}

/// Directories of dropped servers that could not be removed yet; see [`remove_dir`].
static LEFT_OVER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Removes a dropped server's directory: now, trying again for a moment while SQLite's worker
/// threads close their files, or else when the test process exits (`atexit`, which runs once
/// every test thread has finished and its runtime has been dropped).
fn remove_dir(dir: &Path) {
    for _ in 0..10 {
        if removed(dir) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    static AT_EXIT: Once = Once::new();
    #[allow(unsafe_code)]
    AT_EXIT.call_once(|| {
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        // SAFETY: `atexit` is the C runtime's, which every Rust program links on the platforms
        // Hermes builds for; the callback is a plain `extern "C" fn` that never unwinds.
        unsafe {
            atexit(remove_left_over);
        }
    });
    LEFT_OVER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(dir.to_owned());
}

extern "C" fn remove_left_over() {
    let mut dirs = std::mem::take(&mut *LEFT_OVER.lock().unwrap_or_else(PoisonError::into_inner));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        dirs.retain(|dir| !removed(dir));
        if dirs.is_empty() || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Removes what earlier runs left behind (a run that was killed, or a directory still locked at
/// exit), as the server's own tests do: anything over an hour old belongs to a run that has ended.
fn sweep_old() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t < hour_ago);
        if old
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with("hermes-test-")
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether `dir` is gone (removed now or already).
fn removed(dir: &Path) -> bool {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => true,
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Starts a server named `name` (unique per test: it names the directory), with a voice
/// endpoint when `voice`. `configure` changes the config before it starts.
pub async fn spawn(name: &str, voice: bool, configure: impl FnOnce(&mut Config)) -> TestServer {
    let _ = rustls::crypto::ring::default_provider().install_default();
    static SWEEP: Once = Once::new();
    SWEEP.call_once(sweep_old);
    let dir = std::env::temp_dir().join(format!("hermes-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a test port");
    let port = tcp.local_addr().expect("a bound port").port();

    let mut config = Config::default();
    config.instance.name = "Test".into();
    config.instance.public_host = "127.0.0.1".into();
    config.network.port = port;
    config.storage.data_dir = dir.join("data");
    config.tls.mode = TlsMode::SelfSigned;
    config.registration.mode = RegistrationMode::Open;
    config.limits.requests_per_second = 100_000;
    config.limits.gateway_identifies_per_minute = 100_000;
    config.limits.login_attempts_per_minute = 100_000;
    config.limits.messages_per_5s = 100_000;
    configure(&mut config);

    let tls = crate::tls::load(&config).expect("test TLS");
    let fingerprint = *tls.fingerprint().expect("self-signed has a fingerprint");
    let quic = voice.then(|| {
        crate::voice::endpoint::bind(&config, "127.0.0.1:0".parse().expect("an address"))
            .expect("bind the voice endpoint")
    });
    let mut state = AppState::load(config).await.expect("load the test server");
    state.fingerprint = Some(fingerprint);
    if let Some((endpoint, cert_sha256)) = &quic {
        state.voice.set_endpoint(crate::voice::EndpointInfo {
            cert_sha256: cert_sha256.clone(),
            port: endpoint.local_addr().expect("a voice port").port(),
        });
    }
    let links = crate::setup::first_start(&state, Some(&fingerprint))
        .await
        .expect("first start")
        .expect("a new server has no users");

    let state = Arc::new(state);
    let shutdown = Arc::new(Notify::new());
    let signal = {
        let shutdown = shutdown.clone();
        async move { shutdown.notified().await }
    };
    tokio::spawn(crate::server::run(
        state.clone(),
        vec![tcp],
        tls,
        quic.map(|(endpoint, _)| endpoint).into_iter().collect(),
        signal,
    ));
    TestServer {
        port,
        link: links.web,
        state,
        shutdown,
        dir,
    }
}
