//! `hermes-server updates`: the update store on its own (docs/update-hosting.md). It needs no
//! config, database or certificate, so it goes on while the chat server is off.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use tokio::net::TcpListener;

use crate::api::updates::{Store, keys};
use crate::api::{self, conn_limit::Caps};
use crate::config::{Config, ProxyRange};
use crate::server::shutdown_signal;
use crate::tls::Tls;

#[derive(Debug, clap::Args)]
pub struct UpdatesArgs {
    /// Folder to keep the releases in. A web server may serve it as it is.
    #[arg(long)]
    pub dir: PathBuf,
    /// Address to listen on. Plain HTTP: keep it on this machine, behind a web server.
    #[arg(long, default_value = "127.0.0.1:7710")]
    pub bind: SocketAddr,
    /// Base64 Ed25519 key releases may be signed with; may be given more than once. Defaults to
    /// the keys this program was built with.
    #[arg(long = "public-key")]
    pub public_keys: Vec<String>,
}

pub fn run(args: UpdatesArgs) -> ExitCode {
    crate::logging::init(&Config::default().log);
    let keys = match keys(&args.public_keys) {
        Ok(keys) if keys.is_empty() => {
            tracing::error!("--public-key is missing: this program was built without a key");
            return ExitCode::FAILURE;
        }
        Ok(keys) => keys,
        Err(bad) => {
            tracing::error!("--public-key: {bad:?} is not a key");
            return ExitCode::FAILURE;
        }
    };
    let served = tokio::runtime::Runtime::new().and_then(|runtime| {
        runtime.block_on(async {
            std::fs::create_dir_all(args.dir.join("objects"))?;
            let tcp = TcpListener::bind(args.bind).await?;
            tracing::info!(
                "app updates in {} are served on http://{}{}",
                args.dir.display(),
                tcp.local_addr()?,
                hermes_proto::updates::PATH
            );
            serve(Store::new(args.dir, keys), tcp, shutdown_signal()).await
        })
    });
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("could not serve updates on {}: {err}", args.bind);
            ExitCode::FAILURE
        }
    }
}

/// Serves `store` on `tcp` until `shutdown` completes.
pub async fn serve(
    store: Store,
    tcp: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    // The web server in front of it runs on this machine and says who asks.
    let trusted: Arc<[ProxyRange]> = (["127.0.0.1", "::1"].iter())
        .filter_map(|proxy| proxy.parse().ok())
        .collect();
    let app = api::update_store_router(store, &trusted);
    let limits = Config::default().limits;
    let caps = Caps {
        total: limits.max_connections,
        per_ip: limits.max_connections_per_ip,
        trusted_proxies: trusted,
    };
    api::serve(vec![tcp], &Tls::Off, app, caps, shutdown).await
}
