use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use stremio_debrief::app::Debrief;
use stremio_debrief::config::{BackendConfig, Config};
use stremio_debrief::infra::addons::Addons;
use stremio_debrief::infra::backends::AnyBackend;
use stremio_debrief::infra::backends::native::{NativeBackend, NativeOptions};
use stremio_debrief::infra::backends::qbittorrent::QbitBackend;
use stremio_debrief::infra::persistence::sqlite::Store;
use stremio_debrief::web::router;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

const SHUTDOWN_LIMIT: Duration = Duration::from_secs(1);

type BoxError = Box<dyn std::error::Error + Send + Sync>;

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

#[derive(Debug)]
struct StartupError {
    path: PathBuf,
    source: BoxError,
}

impl std::fmt::Display for StartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for StartupError {}

#[tokio::main]
async fn main() -> ExitCode {
    let filter = if std::env::var_os("RUST_LOG").is_some_and(|value| !value.is_empty()) {
        tracing_subscriber::EnvFilter::from_default_env()
    } else {
        tracing_subscriber::EnvFilter::new("info")
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), BoxError> {
    let cli = Cli::parse();
    let path = cli
        .config
        .or_else(|| std::env::var_os("STREMIO_DEBRIEF_CONFIG").map(PathBuf::from))
        .or_else(|| std::env::var_os("STREMIO_LOCAL_DEBRID_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("config.json"));
    let config = load_config(&path).await?;

    let listen = config.listen();
    let listener = TcpListener::bind((listen.host.as_str(), listen.port)).await?;
    let config = config.with_bound_port(listener.local_addr()?.port());
    prepare_dirs(&config)?;

    let backend = match config.backend() {
        BackendConfig::QBittorrent {
            url,
            username,
            password_file,
            category,
        } => {
            let password = match (username, password_file) {
                (Some(_), Some(path)) => tokio::fs::read_to_string(path).await?.trim().to_string(),
                _ => String::new(),
            };
            AnyBackend::QBittorrent(QbitBackend::new(
                url.clone(),
                username.clone(),
                password,
                category.clone(),
                config.cache_dir().to_path_buf(),
            ))
        }
        BackendConfig::Native {
            listen_port,
            dht,
            upnp,
            max_streams,
        } => AnyBackend::Native(
            NativeBackend::start(NativeOptions {
                listen: SocketAddr::from(([0, 0, 0, 0], *listen_port)),
                dht: *dht,
                upnp: *upnp,
                max_streams: *max_streams,
                state_dir: config.state_dir().to_path_buf(),
                cache_dir: config.cache_dir().to_path_buf(),
            })
            .await?,
        ),
    };
    let store = Store::open(&config.state_dir().join("state.db")).await?;
    restrict_state(&config)?;
    let addons = Addons::new(
        config.state_dir().to_path_buf(),
        config.sources().to_vec(),
        config.metadata_source().cloned(),
    );
    let debrief = Arc::new(Debrief::start(config.clone(), store, addons, backend).await?);
    write_status_url(&config).await?;
    tracing::info!(
        base_url = config.base_url().as_str(),
        "Stremio Debrief available"
    );

    let mut signals = Signals::new()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving =
        axum::serve(listener, router(debrief.clone())).with_graceful_shutdown(async move {
            let _ = stopped.await;
        });
    let mut serving = tokio::spawn(async move { serving.await });
    tokio::select! {
        _ = signals.next() => {}
        _ = &mut serving => return Ok(()),
    }
    tokio::spawn(async move {
        let code = signals.next().await;
        std::process::exit(code);
    });
    let _ = stop.send(());
    debrief.shutdown().await;
    debrief.backend().shutdown().await;
    if tokio::time::timeout(SHUTDOWN_LIMIT, &mut serving)
        .await
        .is_err()
    {
        serving.abort();
    }
    Ok(())
}

async fn load_config(path: &Path) -> Result<Config, StartupError> {
    let text = tokio::fs::read_to_string(path)
        .await
        .map_err(|error| StartupError {
            path: path.to_path_buf(),
            source: Box::new(error),
        })?;
    Config::from_json(&text).map_err(|error| StartupError {
        path: path.to_path_buf(),
        source: Box::new(error),
    })
}

fn prepare_dirs(config: &Config) -> std::io::Result<()> {
    create_cache_dir(config.cache_dir())?;
    std::fs::create_dir_all(config.state_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(config.state_dir(), std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn create_cache_dir(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o2770))?;
    }
    Ok(())
}

fn restrict_state(config: &Config) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let path = config.state_dir().join(format!("state.db{suffix}"));
            if path.exists() {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = config;
    Ok(())
}

async fn write_status_url(config: &Config) -> Result<(), BoxError> {
    let path = config.state_dir().join("status-url.txt");
    let content = format!(
        "{}/{}/\n",
        config.base_url().as_str(),
        config.token().as_str()
    );
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&path).await?;
    file.write_all(content.as_bytes()).await?;
    file.sync_all().await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await?;
    }
    Ok(())
}

#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) -> i32 {
        tokio::select! {
            _ = self.interrupt.recv() => 130,
            _ = self.terminate.recv() => 143,
        }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Self)
    }

    async fn next(&mut self) -> i32 {
        let _ = tokio::signal::ctrl_c().await;
        130
    }
}
