use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use stremio_debrief::addons::Addons;
use stremio_debrief::backend::AnyBackend;
use stremio_debrief::backend::qbittorrent::QbitBackend;
use stremio_debrief::config::{BackendConfig, Config};
use stremio_debrief::http::router;
use stremio_debrief::service::Debrief;
use stremio_debrief::store::Store;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const SHUTDOWN_LIMIT: Duration = Duration::from_secs(10);

#[derive(Parser)]
#[command(
    name = "stremio-debrief",
    version,
    about = "Local torrent cache and HTTP streamer for Stremio"
)]
struct Cli {
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().init();
    let cli = Cli::parse();
    let path = cli
        .config
        .or_else(|| std::env::var_os("STREMIO_DEBRIEF_CONFIG").map(PathBuf::from))
        .or_else(|| std::env::var_os("STREMIO_LOCAL_DEBRID_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("config.json"));
    let config = Config::from_json(&tokio::fs::read_to_string(&path).await?)?;

    let listen = config.listen();
    let listener = TcpListener::bind((listen.host.as_str(), listen.port)).await?;
    let config = config.with_bound_port(listener.local_addr()?.port());

    let backend = match config.backend() {
        BackendConfig::QBittorrent {
            url,
            username,
            password_file,
            category,
        } => {
            let password = match password_file {
                Some(path) => tokio::fs::read_to_string(path).await?.trim().to_string(),
                None => String::new(),
            };
            AnyBackend::QBittorrent(QbitBackend::new(
                url.clone(),
                username.clone(),
                password,
                category.clone(),
                config.cache_dir().to_path_buf(),
            ))
        }
    };
    tokio::fs::create_dir_all(config.state_dir()).await?;
    let store = Store::open(&config.state_dir().join("state.db")).await?;
    let addons = Addons::new(
        config.state_dir().to_path_buf(),
        config.sources().to_vec(),
        config.metadata_source().cloned(),
    );
    let debrief = Arc::new(Debrief::start(config.clone(), store, addons, backend).await?);
    tracing::info!(
        base_url = config.base_url().as_str(),
        "Local Cache available"
    );

    let (stop, stopped) = oneshot::channel::<()>();
    let serving =
        axum::serve(listener, router(debrief.clone())).with_graceful_shutdown(async move {
            let _ = stopped.await;
        });
    let mut serving = tokio::spawn(async move { serving.await });
    tokio::select! {
        _ = shutdown_signal() => {}
        _ = &mut serving => return Ok(()),
    }
    let _ = stop.send(());
    debrief.shutdown().await;
    if tokio::time::timeout(SHUTDOWN_LIMIT, &mut serving)
        .await
        .is_err()
    {
        serving.abort();
    }
    Ok(())
}

async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c()
            .await
            .expect("installing the SIGINT handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("installing the SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = interrupt => {}
        _ = terminate => {}
    }
}
