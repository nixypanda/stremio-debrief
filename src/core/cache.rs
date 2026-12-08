use std::collections::{BTreeMap, HashMap, HashSet};

use crate::backend::BackendFileStatus;
use crate::core::Timestamp;
use crate::core::prefetch::PlaybackCursor;
use crate::core::stremio::{ContentId, ContentRef, SourceId, StremioType};
use crate::core::torrent::{
    ByteLen, FileIdx, FileKey, InfoHash, MediaType, RelPath, Tracker, WebSeed,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSize(u64);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Origin {
    pub content: ContentRef,
    pub source: SourceId,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Intent {
    Playback,
    Prefetch {
        parent: crate::core::stremio::Episode,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileProgress {
    Downloading,
    Complete,
    Failed(FileFailure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileFailure {
    MetadataTimeout,
    NoDisk,
    Backend(String),
}

#[derive(Clone, Debug)]
pub struct CachedFile {
    pub idx: FileIdx,
    pub path: RelPath,
    pub len: ByteLen,
    pub media: MediaType,
    pub origin: Origin,
    pub intent: Intent,
    pub last_access: Timestamp,
    pub progress: FileProgress,
    pub paused_downloaded: ByteSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Active,
    Paused,
}

#[derive(Clone, Debug)]
pub struct PeerHints {
    pub trackers: Vec<Tracker>,
    pub web_seeds: Vec<WebSeed>,
    pub private: bool,
}

#[derive(Clone, Debug)]
pub struct NonEmptyMap<K, V>(BTreeMap<K, V>);

#[derive(Clone, Debug)]
pub struct TorrentEntry {
    hash: InfoHash,
    peers: PeerHints,
    run: RunState,
    files: NonEmptyMap<FileIdx, CachedFile>,
}

impl TorrentEntry {
    pub fn new(hash: InfoHash, peers: PeerHints, file: CachedFile) -> Self {
        todo!()
    }

    pub fn pause(self) -> Result<Self, (Self, Busy)> {
        todo!()
    }

    pub fn resume(self) -> Self {
        todo!()
    }

    pub fn upsert_file(self, f: CachedFile) -> Self {
        todo!()
    }

    pub fn without_file(self, idx: FileIdx) -> Option<Self> {
        todo!()
    }

    pub fn complete(&self) -> bool {
        todo!()
    }

    pub fn allocated(&self) -> ByteSize {
        todo!()
    }

    pub fn last_access(&self) -> Timestamp {
        todo!()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("torrent is busy")]
pub struct Busy;

#[derive(Clone, Debug, Default)]
pub struct Live {
    pub readers: HashMap<InfoHash, u32>,
    pub pending: HashMap<InfoHash, u32>,
    pub live_access: HashMap<InfoHash, Timestamp>,
    pub evicting: HashSet<InfoHash>,
}

#[derive(Clone, Copy, Debug)]
pub struct DiskUsage {
    pub free: ByteSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheLimits {
    max_cache: ByteSize,
    min_free: ByteSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Maintenance,
    Playback,
    Prefetch,
}

#[derive(Debug)]
pub struct Protected {
    pub kind: StremioType,
    pub ids: HashSet<ContentId>,
}

#[derive(Clone, Debug)]
pub struct NonEmpty<T>(Vec<T>);

#[derive(Clone, Debug)]
pub enum EvictionPlan {
    NothingNeeded,
    Evict(NonEmpty<InfoHash>),
    Insufficient { evict: Vec<InfoHash> },
}

pub fn plan_eviction(
    entries: &[TorrentEntry],
    live: &Live,
    protect: &Protected,
    usage: DiskUsage,
    limits: &CacheLimits,
    need: ByteSize,
    exclude: Option<InfoHash>,
    purpose: Purpose,
    now: Timestamp,
) -> EvictionPlan {
    todo!()
}

#[derive(Clone, Debug)]
pub enum Admission {
    Admit {
        evict: Vec<InfoHash>,
    },
    AdmitAfterDroppingPrefetch {
        drop: NonEmpty<FileKey>,
        evict: Vec<InfoHash>,
    },
    Refuse(AdmissionError),
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdmissionError {
    #[error("cache full")]
    CacheFull,
    #[error("no disk space")]
    NoDisk,
}

pub fn admit(
    entries: &[TorrentEntry],
    live: &Live,
    protect: &Protected,
    usage: DiskUsage,
    limits: &CacheLimits,
    key: FileKey,
    new_file: Option<ByteLen>,
    intent: &Intent,
    now: Timestamp,
) -> Admission {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    MarkComplete(FileKey),
    Fail(FileKey, FileFailure),
    Park(InfoHash),
    Evict(InfoHash),
    DropFile(FileKey),
    Demote(FileKey),
    StopAll(InfoHash),
    Ensure(FileKey),
    WakePrefetch,
}

pub fn maintain(
    entries: &[TorrentEntry],
    live: &Live,
    backend: &[BackendFileStatus],
    protect: &Protected,
    usage: DiskUsage,
    limits: &CacheLimits,
    idle_release: std::time::Duration,
    now: Timestamp,
) -> Vec<Action> {
    todo!()
}

pub fn on_startup(
    entries: &[TorrentEntry],
    cursor: Option<&PlaybackCursor>,
    prefetch_enabled: bool,
) -> Vec<Action> {
    todo!()
}
