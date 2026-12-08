use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use crate::backend::BackendFileStatus;
use crate::core::Timestamp;
use crate::core::prefetch::PlaybackCursor;
use crate::core::stremio::{ContentId, ContentRef, SourceId, StremioType};
use crate::core::torrent::{
    ByteLen, FileIdx, FileKey, InfoHash, MediaType, RelPath, Tracker, WebSeed,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSize(u64);

impl ByteSize {
    pub fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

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

impl<K: Ord, V> NonEmptyMap<K, V> {
    fn new(map: BTreeMap<K, V>) -> Option<Self> {
        if map.is_empty() {
            None
        } else {
            Some(Self(map))
        }
    }
}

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

    pub fn hash(&self) -> InfoHash {
        self.hash
    }

    pub fn peers(&self) -> &PeerHints {
        &self.peers
    }

    pub fn run(&self) -> RunState {
        self.run
    }

    pub fn files(&self) -> impl Iterator<Item = &CachedFile> {
        self.files.0.values()
    }

    pub fn file(&self, idx: FileIdx) -> Option<&CachedFile> {
        self.files.0.get(&idx)
    }

    pub fn restore(
        hash: InfoHash,
        peers: PeerHints,
        run: RunState,
        files: Vec<CachedFile>,
    ) -> Option<Self> {
        let mut map = BTreeMap::new();
        for file in files {
            if map.insert(file.idx, file).is_some() {
                return None;
            }
        }
        NonEmptyMap::new(map).map(|files| Self {
            hash,
            peers,
            run,
            files,
        })
    }

    pub fn pause(self) -> Self {
        Self {
            run: RunState::Paused,
            ..self
        }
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

#[derive(Clone, Debug, Default)]
pub struct Live {
    pub readers: HashMap<InfoHash, u32>,
    pub pending: HashMap<InfoHash, u32>,
    pub live_access: HashMap<InfoHash, Timestamp>,
    pub direct_access: HashMap<InfoHash, Timestamp>,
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

impl CacheLimits {
    pub fn new(max_cache: ByteSize, min_free: ByteSize) -> Result<Self, CacheLimitsError> {
        if max_cache.get() == 0 {
            return Err(CacheLimitsError::ZeroMaxCache);
        }
        Ok(Self {
            max_cache,
            min_free,
        })
    }

    pub fn max_cache(&self) -> ByteSize {
        self.max_cache
    }

    pub fn min_free(&self) -> ByteSize {
        self.min_free
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CacheLimitsError {
    #[error("max cache must be greater than zero")]
    ZeroMaxCache,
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

impl<T> NonEmpty<T> {
    pub fn new(items: Vec<T>) -> Option<Self> {
        if items.is_empty() {
            None
        } else {
            Some(Self(items))
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter()
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug)]
pub enum EvictionPlan {
    NothingNeeded,
    Evict(NonEmpty<InfoHash>),
    Insufficient { evict: Vec<InfoHash> },
}

#[expect(clippy::too_many_arguments)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Candidate {
    New(ByteLen),
    Tracked { done: bool },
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
    Refuse {
        error: AdmissionError,
        evict: Vec<InfoHash>,
        drop: Vec<FileKey>,
    },
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdmissionError {
    #[error("cache full")]
    CacheFull,
    #[error("no disk space")]
    NoDisk,
}

#[expect(clippy::too_many_arguments)]
pub fn admit(
    entries: &[TorrentEntry],
    live: &Live,
    protect: &Protected,
    usage: DiskUsage,
    limits: &CacheLimits,
    key: FileKey,
    candidate: Candidate,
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

#[expect(clippy::too_many_arguments)]
pub fn maintain(
    entries: &[TorrentEntry],
    live: &Live,
    backend: &[BackendFileStatus],
    protect: &Protected,
    usage: DiskUsage,
    limits: &CacheLimits,
    idle_release: Duration,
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
