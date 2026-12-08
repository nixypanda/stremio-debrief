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
    pub downloaded: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendTorrentStatus {
    pub hash: InfoHash,
    pub peers: u32,
    pub speed: u64,
    pub stopped: bool,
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

#[derive(Debug, thiserror::Error)]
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
