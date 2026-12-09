use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::{HeaderMap, Method, StatusCode};
use tokio::sync::{Mutex, Notify};

use crate::addons::Addons;
use crate::backend::{BackendError, DownloadBackend};
use crate::config::Config;
use crate::core::prefetch::Prefetch;
use crate::core::stremio::{ContentRef, Offer, PlayDescriptor, PlayKey, SourceId, StremioType};
use crate::core::torrent::InfoHash;
use crate::store::{Store, StoreError};

pub trait FreeSpace: Send + Sync + 'static {
    fn free(&self, path: &Path) -> std::io::Result<u64>;
}

pub struct Statvfs;

impl FreeSpace for Statvfs {
    fn free(&self, path: &Path) -> std::io::Result<u64> {
        let stat = rustix::fs::statvfs(path)
            .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
        Ok(stat.f_bavail.saturating_mul(stat.f_bsize))
    }
}

pub struct Debrief<B: DownloadBackend> {
    config: Config,
    store: Store,
    addons: Addons,
    backend: B,
    live: Mutex<LiveState>,
    mutation: Mutex<()>,
}

struct LiveState {
    readers: HashMap<InfoHash, u32>,
    pending: HashMap<InfoHash, u32>,
    live_access: HashMap<InfoHash, crate::core::Timestamp>,
    direct_access: HashMap<InfoHash, crate::core::Timestamp>,
    ensures: HashMap<InfoHash, Arc<Notify>>,
    evictions: HashMap<InfoHash, Arc<Notify>>,
    prefetch_generation: u64,
    prefetch: Option<Prefetch>,
}

impl<B: DownloadBackend> Debrief<B> {
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn play_key(&self) -> &PlayKey {
        self.config.play_key()
    }

    pub async fn start(
        config: Config,
        store: Store,
        addons: Addons,
        backend: B,
    ) -> Result<Self, ServiceError> {
        todo!()
    }

    pub async fn start_with_disk(
        config: Config,
        store: Store,
        addons: Addons,
        backend: B,
        disk: Arc<dyn FreeSpace>,
    ) -> Result<Self, ServiceError> {
        todo!()
    }

    pub async fn shutdown(&self) {
        todo!()
    }

    pub async fn streams(&self, content: ContentRef) -> Result<Vec<Offer>, ServiceError> {
        todo!()
    }

    pub async fn open(
        &self,
        descriptor: PlayDescriptor,
        range: Option<&str>,
        method: Method,
    ) -> Result<PlayResponse, ServiceError> {
        todo!()
    }

    pub async fn pause(&self, hash: InfoHash) -> Result<(), ServiceError> {
        todo!()
    }

    pub async fn resume(&self, hash: InfoHash) -> Result<(), ServiceError> {
        todo!()
    }

    pub async fn evict(&self, hash: InfoHash) -> Result<(), ServiceError> {
        todo!()
    }

    pub async fn downloads(&self) -> Vec<DownloadItem> {
        todo!()
    }

    pub async fn sources(&self) -> Vec<SourceInfo> {
        todo!()
    }
}

pub struct PlayResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: PlayBody,
}

pub enum PlayBody {
    Empty,
}

pub struct DownloadItem {
    pub info_hash: InfoHash,
    pub paused: bool,
    pub filename: String,
    pub status: DownloadStatus,
    pub prefetch: bool,
    pub bytes: u64,
    pub downloaded: u64,
    pub progress: f64,
    pub peers: u32,
    pub speed: u64,
    pub path: PathBuf,
    pub error: Option<String>,
}

pub enum DownloadStatus {
    Paused,
    Complete,
    Metadata,
    Verifying,
    Downloading,
    Error,
}

pub struct SourceInfo {
    pub id: Option<SourceId>,
    pub name: String,
    pub types: Vec<StremioType>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("not found")]
    NotFound,
    #[error("invalid source")]
    InvalidSource,
    #[error("invalid torrent")]
    InvalidTorrent,
    #[error("unsafe path")]
    UnsafePath,
    #[error("missing video")]
    MissingVideo,
    #[error("invalid range")]
    InvalidRange { len: u64 },
    #[error("torrent paused")]
    Paused,
    #[error("torrent busy")]
    Busy,
    #[error("eviction busy")]
    EvictBusy,
    #[error("torrent stopped")]
    Stopped,
    #[error("metadata timeout")]
    MetadataTimeout,
    #[error("cache full")]
    CacheFull,
    #[error("no disk space")]
    NoDisk,
    #[error("info hash already present outside our category")]
    ForeignTorrent,
    #[error("{0}")]
    Backend(String),
    #[error("{0}")]
    Addon(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<BackendError> for ServiceError {
    fn from(value: BackendError) -> Self {
        match value {
            BackendError::Unavailable(message) => Self::Backend(message),
            BackendError::NotFound => Self::NotFound,
            BackendError::UnsafePath => Self::UnsafePath,
            BackendError::Stopped => Self::Stopped,
            BackendError::ForeignTorrent => Self::ForeignTorrent,
        }
    }
}
