pub mod cache;
pub mod prefetch;
pub mod stremio;
pub mod torrent;

use std::time::Duration;

pub const IDLE_GRACE: Duration = Duration::from_secs(60);
pub const PREFETCH_RETRY: Duration = Duration::from_secs(60);

pub use torrent::{FileIdx, FileKey, InfoHash};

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
