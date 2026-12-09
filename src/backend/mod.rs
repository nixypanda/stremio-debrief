use std::future::Future;
use std::path::PathBuf;

use url::Url;

pub mod qbittorrent;

use crate::backend::qbittorrent::QbitBackend;
use crate::core::torrent::{
    Availability, ChosenFile, FileIdx, FileKey, InfoHash, TorrentLayout, TorrentRef,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub piece_map: bool,
    pub local_files: bool,
    pub sequential: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BackendRef(String);

impl BackendRef {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendFileStatus {
    pub key: FileKey,
    pub done: bool,
    pub selected: bool,
    pub downloaded: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TorrentPhase {
    Metadata,
    Verifying,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendTorrentStatus {
    pub hash: InfoHash,
    pub peers: u32,
    pub speed: u64,
    pub stopped: bool,
    pub phase: TorrentPhase,
    pub files: Vec<BackendFileStatus>,
}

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
}

impl DownloadBackend for AnyBackend {
    fn capabilities(&self) -> Capabilities {
        match self {
            Self::QBittorrent(backend) => backend.capabilities(),
        }
    }

    async fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> Result<BackendRef, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.ensure(t, src).await,
        }
    }

    async fn metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.metadata(r).await,
        }
    }

    async fn export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.export(r).await,
        }
    }

    async fn select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.select(r, files).await,
        }
    }

    async fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.deselect(r, files).await,
        }
    }

    async fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.availability(r, f).await,
        }
    }

    async fn locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.locate(r, f).await,
        }
    }

    async fn status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.status().await,
        }
    }

    async fn stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.stop(r).await,
        }
    }

    async fn remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        match self {
            Self::QBittorrent(backend) => backend.remove(r, delete_data).await,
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
