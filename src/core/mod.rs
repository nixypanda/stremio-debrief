pub mod cache;
pub mod prefetch;
pub mod stremio;
pub mod torrent;

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

impl Timestamp {
    pub fn from_millis(millis: i64) -> Self {
        Self(millis)
    }

    pub fn millis(self) -> i64 {
        self.0
    }

    pub fn plus(self, d: Duration) -> Self {
        let millis = d.as_millis().min(i64::MAX as u128) as i64;
        Self(self.0.saturating_add(millis))
    }

    pub fn since(self, earlier: Self) -> Duration {
        let millis = self.0.saturating_sub(earlier.0).max(0) as u64;
        Duration::from_millis(millis)
    }
}

impl From<i64> for Timestamp {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl From<Timestamp> for i64 {
    fn from(value: Timestamp) -> Self {
        value.0
    }
}

pub const IDLE_GRACE: Duration = Duration::from_secs(60);
pub const PREFETCH_RETRY: Duration = Duration::from_secs(60);

pub use torrent::{ByteLen, FileIdx, FileKey, InfoHash};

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
