use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use url::Url;

pub mod native;
pub mod qbittorrent;

use crate::backend::native::NativeBackend;
use crate::backend::qbittorrent::QbitBackend;
use crate::core::torrent::{
    Availability, ChosenFile, FileIdx, InfoHash, TorrentLayout, TorrentRef,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub piece_map: bool,
    pub local_files: bool,
    pub sequential: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BackendRef(InfoHash);

impl BackendRef {
    pub fn new(hash: InfoHash) -> Self {
        Self(hash)
    }

    pub fn hash(&self) -> InfoHash {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Locator {
    LocalPath(PathBuf),
    Http(Url),
    Redirect(Url),
}

#[derive(Clone, Debug)]
pub enum Metadata {
    Pending,
    Ready(TorrentLayout),
}

pub use crate::core::{BackendFileStatus, BackendTorrentStatus, TorrentPhase};

pub type BackendStream = Pin<Box<dyn tokio::io::AsyncRead + Send>>;

pub trait DownloadBackend: Send + Sync + 'static {
    fn capabilities(&self) -> Capabilities;

    fn ensure(
        &self,
        t: &TorrentRef,
        src: TorrentSource,
    ) -> impl Future<Output = Result<BackendRef, BackendError>> + Send;

    fn metadata(
        &self,
        r: &BackendRef,
    ) -> impl Future<Output = Result<Metadata, BackendError>> + Send;

    fn export(&self, r: &BackendRef) -> impl Future<Output = Result<Vec<u8>, BackendError>> + Send;

    fn select(
        &self,
        r: &BackendRef,
        files: &[FileIdx],
    ) -> impl Future<Output = Result<(), BackendError>> + Send;

    fn deselect(
        &self,
        r: &BackendRef,
        files: &[FileIdx],
    ) -> impl Future<Output = Result<(), BackendError>> + Send;

    fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> impl Future<Output = Result<Availability, BackendError>> + Send;

    fn locate(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> impl Future<Output = Result<Locator, BackendError>> + Send;

    fn open_stream(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
        start: u64,
    ) -> impl Future<Output = Result<Option<BackendStream>, BackendError>> + Send;

    fn status(
        &self,
    ) -> impl Future<Output = Result<Vec<BackendTorrentStatus>, BackendError>> + Send;

    fn stop(&self, r: &BackendRef) -> impl Future<Output = Result<(), BackendError>> + Send;

    fn remove(
        &self,
        r: &BackendRef,
        delete_data: bool,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
}

#[derive(Clone, Debug)]
pub enum TorrentSource {
    Magnet,
    File(Vec<u8>),
}

pub enum AnyBackend {
    QBittorrent(QbitBackend),
    Native(NativeBackend),
}

impl AnyBackend {
    pub async fn shutdown(&self) {
        match self {
            Self::QBittorrent(_) => {}
            Self::Native(backend) => backend.shutdown().await,
        }
    }
}

impl DownloadBackend for AnyBackend {
    fn capabilities(&self) -> Capabilities {
        match self {
            Self::QBittorrent(backend) => backend.capabilities(),
            Self::Native(backend) => backend.capabilities(),
        }
    }

    async fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> Result<BackendRef, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.ensure(t, src).await,
            Self::Native(backend) => backend.ensure(t, src).await,
        }
    }

    async fn metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.metadata(r).await,
            Self::Native(backend) => backend.metadata(r).await,
        }
    }

    async fn export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.export(r).await,
            Self::Native(backend) => backend.export(r).await,
        }
    }

    async fn select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.select(r, files).await,
            Self::Native(backend) => backend.select(r, files).await,
        }
    }

    async fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.deselect(r, files).await,
            Self::Native(backend) => backend.deselect(r, files).await,
        }
    }

    async fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.availability(r, f).await,
            Self::Native(backend) => backend.availability(r, f).await,
        }
    }

    async fn locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.locate(r, f).await,
            Self::Native(backend) => backend.locate(r, f).await,
        }
    }

    async fn open_stream(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
        start: u64,
    ) -> Result<Option<BackendStream>, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.open_stream(r, f, start).await,
            Self::Native(backend) => backend.open_stream(r, f, start).await,
        }
    }

    async fn status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.status().await,
            Self::Native(backend) => backend.status().await,
        }
    }

    async fn stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.stop(r).await,
            Self::Native(backend) => backend.stop(r).await,
        }
    }

    async fn remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.remove(r, delete_data).await,
            Self::Native(backend) => backend.remove(r, delete_data).await,
        }
    }
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum BackendError {
    #[error("{0}")]
    Unavailable(String),
    #[error("not found")]
    NotFound,
    #[error("unsafe path")]
    UnsafePath,
    #[error("torrent stopped")]
    Stopped,
    #[error("info hash already present outside our category")]
    ForeignTorrent,
}

pub(crate) async fn remove_cache_dir(cache_dir: &Path, hash: InfoHash) -> Result<(), BackendError> {
    let dir = cache_dir.join(hash.to_string());
    let metadata = match tokio::fs::symlink_metadata(&dir).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(BackendError::Unavailable(error.to_string()));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(BackendError::UnsafePath);
    }
    let cache = tokio::fs::canonicalize(cache_dir)
        .await
        .map_err(|error| BackendError::Unavailable(error.to_string()))?;
    let resolved = tokio::fs::canonicalize(&dir)
        .await
        .map_err(|error| BackendError::Unavailable(error.to_string()))?;
    if resolved != cache.join(hash.to_string()) {
        return Err(BackendError::UnsafePath);
    }
    tokio::fs::remove_dir_all(&dir)
        .await
        .map_err(|error| BackendError::Unavailable(error.to_string()))
}
