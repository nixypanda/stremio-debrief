use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use crate::backend::BackendFileStatus;
use crate::core::prefetch::PlaybackCursor;
use crate::core::stremio::{ContentId, ContentRef, SourceId, StremioType};
use crate::core::torrent::{
    ByteLen, FileIdx, FileKey, InfoHash, MediaType, RelPath, Tracker, WebSeed,
};
use crate::core::{IDLE_GRACE, Timestamp};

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

impl CachedFile {
    fn key(&self, hash: InfoHash) -> FileKey {
        FileKey {
            hash,
            idx: self.idx,
        }
    }

    fn prefetch(&self) -> bool {
        matches!(self.intent, Intent::Prefetch { .. })
    }

    fn complete(&self) -> bool {
        self.progress == FileProgress::Complete
    }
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

    fn get(&self, key: &K) -> Option<&V> {
        self.0.get(key)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.0.get_mut(key)
    }

    fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.0.insert(key, value)
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        self.0.remove(key)
    }

    fn values(&self) -> impl Iterator<Item = &V> {
        self.0.values()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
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
        let mut map = BTreeMap::new();
        map.insert(file.idx, file);
        Self {
            hash,
            peers,
            run: RunState::Active,
            files: NonEmptyMap::new(map).expect("one file is not empty"),
        }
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
        Self {
            run: RunState::Active,
            ..self
        }
    }

    pub fn upsert_file(mut self, f: CachedFile) -> Self {
        self.files.insert(f.idx, f);
        self
    }

    pub fn without_file(mut self, idx: FileIdx) -> Option<Self> {
        self.files.remove(&idx);
        (!self.files.is_empty()).then_some(self)
    }

    pub fn complete(&self) -> bool {
        self.files.values().all(CachedFile::complete)
    }

    pub fn allocated(&self) -> ByteSize {
        ByteSize(self.files.values().map(|f| f.len.get()).sum())
    }

    pub fn last_access(&self) -> Timestamp {
        self.files
            .values()
            .map(|f| f.last_access)
            .max()
            .expect("a torrent has at least one file")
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

impl Live {
    fn readers(&self, hash: InfoHash) -> u32 {
        self.readers.get(&hash).copied().unwrap_or(0)
    }

    fn pending(&self, hash: InfoHash) -> u32 {
        self.pending.get(&hash).copied().unwrap_or(0)
    }

    fn idle_since(&self, hash: InfoHash) -> Timestamp {
        let live = self.live_access.get(&hash).copied();
        let direct = self.direct_access.get(&hash).copied();
        match (live, direct) {
            (Some(live), Some(direct)) => live.max(direct),
            (Some(live), None) => live,
            (None, Some(direct)) => direct,
            (None, None) => Timestamp::from_millis(0),
        }
    }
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

    fn fits(&self, allocated: u64, free: u64, need: ByteSize) -> bool {
        allocated.saturating_add(need.get()) <= self.max_cache.get()
            && free >= need.get().saturating_add(self.min_free.get())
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

impl Protected {
    fn matches(&self, origin: &Origin) -> bool {
        origin.content.kind == self.kind && self.ids.contains(&origin.content.id)
    }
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

fn eviction_order(
    entries: &[TorrentEntry],
    purpose: Purpose,
    exclude: Option<InfoHash>,
) -> Vec<InfoHash> {
    let playback = purpose == Purpose::Playback;
    let mut files = Vec::new();
    let mut position = 0;
    for entry in entries {
        for file in entry.files() {
            let here = position;
            position += 1;
            if !file.complete() || exclude == Some(entry.hash()) {
                continue;
            }
            let group = if playback && file.prefetch() { 0 } else { 1 };
            files.push((group, file.last_access, here, entry.hash()));
        }
    }
    files.sort_by_key(|(group, access, here, _)| (*group, *access, *here));
    let mut seen = HashSet::new();
    files
        .into_iter()
        .filter_map(|(_, _, _, hash)| seen.insert(hash).then_some(hash))
        .collect()
}

fn alloc(entry: &TorrentEntry) -> u64 {
    entry.allocated().get()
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
    let by_hash: HashMap<InfoHash, &TorrentEntry> =
        entries.iter().map(|entry| (entry.hash(), entry)).collect();
    let total: u64 = entries.iter().map(alloc).sum();
    let mut alloc_left = total;
    let mut free = usage.free.get();
    let mut evicted = Vec::new();
    for hash in eviction_order(entries, purpose, exclude) {
        if limits.fits(alloc_left, free, need) {
            break;
        }
        let Some(entry) = by_hash.get(&hash) else {
            continue;
        };
        if live.evicting.contains(&hash)
            || live.readers(hash) > 0
            || entry.run == RunState::Paused
            || live.pending(hash) > 0
        {
            continue;
        }
        let speculative =
            purpose == Purpose::Playback && entry.files().all(|f| f.complete() && f.prefetch());
        if let Some(access) = live.live_access.get(&hash)
            && now.since(*access) < IDLE_GRACE
            && !speculative
        {
            continue;
        }
        if !entry.complete() {
            continue;
        }
        if purpose != Purpose::Playback && entry.files().any(|f| protect.matches(&f.origin)) {
            continue;
        }
        let len = alloc(entry);
        alloc_left -= len;
        free += len;
        evicted.push(hash);
    }
    if evicted.is_empty() {
        return if limits.fits(total, usage.free.get(), need) {
            EvictionPlan::NothingNeeded
        } else {
            EvictionPlan::Insufficient { evict: evicted }
        };
    }
    if limits.fits(alloc_left, free, need) {
        EvictionPlan::Evict(NonEmpty::new(evicted).expect("checked non-empty"))
    } else {
        EvictionPlan::Insufficient { evict: evicted }
    }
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

fn droppable(entries: &[TorrentEntry], key: FileKey) -> Vec<FileKey> {
    let mut drop = Vec::new();
    for entry in entries {
        if entry.run != RunState::Active {
            continue;
        }
        for file in entry.files() {
            let file_key = file.key(entry.hash());
            if file_key != key && file.prefetch() && !file.complete() {
                drop.push(file_key);
            }
        }
    }
    drop
}

fn after_dropping(
    entries: &[TorrentEntry],
    drop: &[FileKey],
    evicted: &[InfoHash],
) -> Vec<TorrentEntry> {
    let dropped: HashSet<FileKey> = drop.iter().copied().collect();
    entries
        .iter()
        .filter(|entry| !evicted.contains(&entry.hash()))
        .filter_map(|entry| {
            let mut kept = Some(entry.clone());
            for file in entry.files() {
                if dropped.contains(&file.key(entry.hash())) {
                    kept = kept.and_then(|entry| entry.without_file(file.idx));
                }
            }
            kept
        })
        .collect()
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
    let len = match candidate {
        Candidate::Tracked { done } => {
            return if !done && usage.free.get() < limits.min_free.get() {
                Admission::Refuse {
                    error: AdmissionError::NoDisk,
                    evict: Vec::new(),
                    drop: Vec::new(),
                }
            } else {
                Admission::Admit { evict: Vec::new() }
            };
        }
        Candidate::New(len) => len,
    };
    let purpose = match intent {
        Intent::Playback => Purpose::Playback,
        Intent::Prefetch { .. } => Purpose::Prefetch,
    };
    let need = ByteSize::new(len.get());
    let first = plan_eviction(
        entries,
        live,
        protect,
        usage,
        limits,
        need,
        Some(key.hash),
        purpose,
        now,
    );
    let evict = match first {
        EvictionPlan::NothingNeeded => return Admission::Admit { evict: Vec::new() },
        EvictionPlan::Evict(hs) => {
            return Admission::Admit {
                evict: hs.into_vec(),
            };
        }
        EvictionPlan::Insufficient { evict } => evict,
    };
    if purpose == Purpose::Prefetch {
        return Admission::Refuse {
            error: AdmissionError::CacheFull,
            evict,
            drop: Vec::new(),
        };
    }
    let drop = droppable(entries, key);
    if drop.is_empty() {
        return Admission::Refuse {
            error: AdmissionError::CacheFull,
            evict,
            drop: Vec::new(),
        };
    }
    let freed: u64 = evict
        .iter()
        .map(|hash| {
            entries
                .iter()
                .find(|entry| entry.hash() == *hash)
                .map_or(0, alloc)
        })
        .sum();
    let retry = DiskUsage {
        free: ByteSize::new(usage.free.get().saturating_add(freed)),
    };
    let retry_entries = after_dropping(entries, &drop, &evict);
    let second = plan_eviction(
        &retry_entries,
        live,
        protect,
        retry,
        limits,
        need,
        Some(key.hash),
        Purpose::Playback,
        now,
    );
    let drop = NonEmpty::new(drop).expect("checked non-empty");
    match second {
        EvictionPlan::NothingNeeded => Admission::AdmitAfterDroppingPrefetch { drop, evict },
        EvictionPlan::Evict(hs) => {
            let mut all = evict;
            all.extend(hs.into_vec());
            Admission::AdmitAfterDroppingPrefetch { drop, evict: all }
        }
        EvictionPlan::Insufficient { evict: second } => {
            let mut all = evict;
            all.extend(second);
            Admission::Refuse {
                error: AdmissionError::CacheFull,
                evict: all,
                drop: drop.into_vec(),
            }
        }
    }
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

fn backend_file(backend: &[BackendFileStatus], key: FileKey) -> Option<&BackendFileStatus> {
    backend.iter().find(|status| status.key == key)
}

fn selected_all_done(backend: &[BackendFileStatus], hash: InfoHash) -> bool {
    backend
        .iter()
        .filter(|status| status.key.hash == hash && status.selected)
        .all(|status| status.done)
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
    let mut work = entries.to_vec();
    let mut live = live.clone();
    let mut actions = Vec::new();
    let mut changed = false;
    for entry in &mut work {
        let hash = entry.hash();
        if live.evicting.contains(&hash) || !backend.iter().any(|s| s.key.hash == hash) {
            continue;
        }
        let indices: Vec<FileIdx> = entry.files().map(|file| file.idx).collect();
        for idx in indices {
            let file_key = FileKey { hash, idx };
            if !backend_file(backend, file_key).is_some_and(|s| s.selected && s.done) {
                continue;
            }
            let Some(file) = entry.files.get_mut(&idx) else {
                continue;
            };
            if file.progress != FileProgress::Complete {
                file.progress = FileProgress::Complete;
                actions.push(Action::MarkComplete(file_key));
                changed = true;
            }
        }
        let idle =
            live.live_access.contains_key(&hash) && now.since(live.idle_since(hash)) > idle_release;
        if live.readers(hash) == 0
            && live.pending(hash) == 0
            && selected_all_done(backend, hash)
            && idle
        {
            actions.push(Action::Park(hash));
            live.live_access.remove(&hash);
            live.direct_access.remove(&hash);
        }
    }
    if changed {
        actions.push(Action::WakePrefetch);
    }
    if usage.free.get() < limits.min_free.get() {
        let plan = plan_eviction(
            &work,
            &live,
            protect,
            usage,
            limits,
            ByteSize::new(0),
            None,
            Purpose::Maintenance,
            now,
        );
        let evicted: Vec<InfoHash> = match &plan {
            EvictionPlan::NothingNeeded => Vec::new(),
            EvictionPlan::Evict(hs) => hs.iter().copied().collect(),
            EvictionPlan::Insufficient { evict } => evict.clone(),
        };
        for hash in &evicted {
            actions.push(Action::Evict(*hash));
        }
        work.retain(|entry| !evicted.contains(&entry.hash()));
        for hash in &evicted {
            live.live_access.remove(hash);
            live.direct_access.remove(hash);
        }
        if matches!(plan, EvictionPlan::Insufficient { .. }) {
            for entry in &work {
                let hash = entry.hash();
                if live.evicting.contains(&hash) || !live.live_access.contains_key(&hash) {
                    continue;
                }
                for file in entry.files() {
                    if file.progress != FileProgress::Complete {
                        actions.push(Action::Fail(file.key(hash), FileFailure::NoDisk));
                    }
                }
                actions.push(Action::StopAll(hash));
            }
        }
    }
    actions
}

pub fn on_startup(
    entries: &[TorrentEntry],
    cursor: Option<&PlaybackCursor>,
    prefetch_enabled: bool,
) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut dropped = HashSet::new();
    for entry in entries {
        if entry.run == RunState::Paused {
            continue;
        }
        for file in entry.files() {
            let Intent::Prefetch { parent } = &file.intent else {
                continue;
            };
            let stale = !prefetch_enabled || cursor.is_none_or(|c| *parent != c.episode);
            if !stale {
                continue;
            }
            let file_key = file.key(entry.hash());
            if file.complete() {
                actions.push(Action::Demote(file_key));
            } else {
                actions.push(Action::DropFile(file_key));
                dropped.insert(file_key);
            }
        }
    }
    for entry in entries {
        if entry.run == RunState::Paused {
            continue;
        }
        for file in entry.files() {
            if dropped.contains(&file.key(entry.hash())) {
                continue;
            }
            if file.progress == FileProgress::Downloading
                || file.progress == FileProgress::Failed(FileFailure::MetadataTimeout)
            {
                actions.push(Action::Ensure(file.key(entry.hash())));
            }
        }
    }
    actions.push(Action::WakePrefetch);
    actions
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use proptest::prelude::*;

    use super::*;
    use crate::core::stremio::{Episode, ImdbId};

    const NOW: i64 = 1_000_000;
    const A: u8 = b'A';
    const B: u8 = b'B';
    const C: u8 = b'C';
    const D: u8 = b'D';
    const H: u8 = b'H';
    const K: u8 = b'K';
    const L: u8 = b'L';
    const M: u8 = b'M';
    const X: u8 = b'X';
    const Z: u8 = b'Z';
    const COMPLETE: FileProgress = FileProgress::Complete;
    const DOWNLOADING: FileProgress = FileProgress::Downloading;

    fn ts(ms: i64) -> Timestamp {
        Timestamp::from_millis(ms)
    }

    fn hash(code: u8) -> InfoHash {
        format!("{code:02x}").repeat(20).parse().expect("hex hash")
    }

    fn key(code: u8, idx: u32) -> FileKey {
        FileKey {
            hash: hash(code),
            idx: FileIdx::new(idx),
        }
    }

    fn episode(raw: &str) -> Episode {
        let mut parts = raw.split(':');
        Episode {
            series: ImdbId::parse(parts.next().expect("series")).expect("imdb id"),
            season: parts.next().expect("season").parse().expect("season"),
            number: parts.next().expect("number").parse().expect("number"),
        }
    }

    fn q(parent: &str) -> Intent {
        Intent::Prefetch {
            parent: episode(parent),
        }
    }

    fn failed(reason: FileFailure) -> FileProgress {
        FileProgress::Failed(reason)
    }

    fn origin(kind: &str, id: &str) -> Origin {
        Origin {
            content: ContentRef {
                kind: StremioType::parse(kind).expect("kind"),
                id: id.parse().expect("content id"),
            },
            source: SourceId::new("source"),
        }
    }

    struct F(CachedFile);

    fn f(idx: u32, len: u64) -> F {
        F(CachedFile {
            idx: FileIdx::new(idx),
            path: RelPath::parse(&format!("file{idx}.mp4")).expect("path"),
            len: ByteLen::new(len).expect("non-zero length"),
            media: MediaType::from_path(Path::new("file.mp4")),
            origin: origin("series", "tt1:1:1"),
            intent: Intent::Playback,
            last_access: ts(10),
            progress: COMPLETE,
            paused_downloaded: ByteSize::new(0),
        })
    }

    impl F {
        fn progress(mut self, progress: FileProgress) -> Self {
            self.0.progress = progress;
            self
        }

        fn intent(mut self, intent: Intent) -> Self {
            self.0.intent = intent;
            self
        }

        fn la(mut self, last_access: i64) -> Self {
            self.0.last_access = ts(last_access);
            self
        }

        fn origin(mut self, kind: &str, id: &str) -> Self {
            self.0.origin = origin(kind, id);
            self
        }

        fn build(self) -> CachedFile {
            self.0
        }
    }

    fn peers() -> PeerHints {
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        }
    }

    fn torrent(code: u8, run: RunState, files: Vec<CachedFile>) -> TorrentEntry {
        TorrentEntry::restore(hash(code), peers(), run, files).expect("non-empty unique files")
    }

    fn active(code: u8, files: Vec<CachedFile>) -> TorrentEntry {
        torrent(code, RunState::Active, files)
    }

    fn protect(kind: &str, ids: &[&str]) -> Protected {
        Protected {
            kind: StremioType::parse(kind).expect("kind"),
            ids: ids.iter().map(|id| id.parse().expect("id")).collect(),
        }
    }

    fn status(code: u8, idx: u32, done: bool, selected: bool) -> BackendFileStatus {
        BackendFileStatus {
            key: key(code, idx),
            done,
            selected,
            downloaded: 0,
        }
    }

    fn done(code: u8, idx: u32) -> BackendFileStatus {
        status(code, idx, true, true)
    }

    fn seen(code: u8, ms: i64) -> Live {
        Live {
            live_access: HashMap::from([(hash(code), ts(ms))]),
            ..Live::default()
        }
    }

    fn cursor(raw: &str) -> PlaybackCursor {
        PlaybackCursor {
            kind: StremioType::parse("series").expect("kind"),
            episode: episode(raw),
            hash: hash(A),
            source: SourceId::new("source"),
            metadata_source: None,
        }
    }

    fn mark(code: u8, idx: u32) -> Action {
        Action::MarkComplete(key(code, idx))
    }

    fn fail(code: u8, idx: u32) -> Action {
        Action::Fail(key(code, idx), FileFailure::NoDisk)
    }

    fn stop(code: u8) -> Action {
        Action::StopAll(hash(code))
    }

    fn park(code: u8) -> Action {
        Action::Park(hash(code))
    }

    fn evict(code: u8) -> Action {
        Action::Evict(hash(code))
    }

    fn drop_file(code: u8, idx: u32) -> Action {
        Action::DropFile(key(code, idx))
    }

    fn demote(code: u8, idx: u32) -> Action {
        Action::Demote(key(code, idx))
    }

    fn ensure(code: u8, idx: u32) -> Action {
        Action::Ensure(key(code, idx))
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Nothing,
        Evict(Vec<u8>),
        Insufficient(Vec<u8>),
    }

    fn outcome(plan: EvictionPlan) -> Outcome {
        fn codes(hashes: impl Iterator<Item = InfoHash>) -> Vec<u8> {
            hashes.map(|h| h.as_bytes()[0]).collect()
        }
        match plan {
            EvictionPlan::NothingNeeded => Outcome::Nothing,
            EvictionPlan::Evict(hs) => Outcome::Evict(codes(hs.into_vec().into_iter())),
            EvictionPlan::Insufficient { evict } => Outcome::Insufficient(codes(evict.into_iter())),
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Admitted {
        Admit(Vec<u8>),
        Dropped {
            drop: Vec<(u8, u32)>,
            evict: Vec<u8>,
        },
        Refused {
            error: AdmissionError,
            evict: Vec<u8>,
            drop: Vec<(u8, u32)>,
        },
    }

    fn admitted(admission: Admission) -> Admitted {
        fn codes(hashes: impl Iterator<Item = InfoHash>) -> Vec<u8> {
            hashes.map(|h| h.as_bytes()[0]).collect()
        }
        fn keys<'a>(keys: impl Iterator<Item = &'a FileKey>) -> Vec<(u8, u32)> {
            keys.map(|k| (k.hash.as_bytes()[0], k.idx.get())).collect()
        }
        match admission {
            Admission::Admit { evict } => Admitted::Admit(codes(evict.into_iter())),
            Admission::AdmitAfterDroppingPrefetch { drop, evict } => Admitted::Dropped {
                drop: keys(drop.iter()),
                evict: codes(evict.into_iter()),
            },
            Admission::Refuse { error, evict, drop } => Admitted::Refused {
                error,
                evict: codes(evict.into_iter()),
                drop: keys(drop.iter()),
            },
        }
    }

    struct Scenario {
        entries: Vec<TorrentEntry>,
        live: Live,
        protect: Protected,
        purpose: Purpose,
        exclude: Option<InfoHash>,
        free: u64,
        max: u64,
        min_free: u64,
        need: u64,
        idle_release: Duration,
    }

    impl Default for Scenario {
        fn default() -> Self {
            Self {
                entries: Vec::new(),
                live: Live::default(),
                protect: protect("series", &[]),
                purpose: Purpose::Maintenance,
                exclude: None,
                free: 10_000_000,
                max: 1_000_000_000,
                min_free: 0,
                need: 0,
                idle_release: Duration::from_secs(60),
            }
        }
    }

    impl Scenario {
        fn limits(&self) -> CacheLimits {
            CacheLimits::new(ByteSize::new(self.max), ByteSize::new(self.min_free))
                .expect("max > 0")
        }

        fn usage(&self) -> DiskUsage {
            DiskUsage {
                free: ByteSize::new(self.free),
            }
        }

        fn eviction(&self) -> Outcome {
            outcome(plan_eviction(
                &self.entries,
                &self.live,
                &self.protect,
                self.usage(),
                &self.limits(),
                ByteSize::new(self.need),
                self.exclude,
                self.purpose,
                ts(NOW),
            ))
        }

        fn admission(&self, k: FileKey, candidate: Candidate, intent: Intent) -> Admitted {
            admitted(admit(
                &self.entries,
                &self.live,
                &self.protect,
                self.usage(),
                &self.limits(),
                k,
                candidate,
                &intent,
                ts(NOW),
            ))
        }

        fn maintenance(&self, backend: &[BackendFileStatus]) -> Vec<Action> {
            maintain(
                &self.entries,
                &self.live,
                backend,
                &self.protect,
                self.usage(),
                &self.limits(),
                self.idle_release,
                ts(NOW),
            )
        }

        fn startup(&self, cursor: Option<&PlaybackCursor>, prefetch_enabled: bool) -> Vec<Action> {
            on_startup(&self.entries, cursor, prefetch_enabled)
        }
    }

    fn forced() -> Scenario {
        Scenario {
            max: 500,
            free: 0,
            ..Scenario::default()
        }
    }

    fn evict_case(files: Vec<CachedFile>) -> Scenario {
        Scenario {
            entries: vec![active(H, files)],
            ..forced()
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_evict_eligibility_table() {
        let rows: Vec<(&str, Scenario, Outcome)> = vec![
            ("baseline", evict_case(vec![f(0, 1000).build()]), Outcome::Evict(vec![H])),
            ("backend readers", Scenario { live: Live { readers: HashMap::from([(hash(H), 1)]), ..Live::default() }, ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("pending request", Scenario { live: Live { pending: HashMap::from([(hash(H), 1)]), ..Live::default() }, ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("evicting", Scenario { live: Live { evicting: HashSet::from([hash(H)]), ..Live::default() }, ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("paused", Scenario { entries: vec![torrent(H, RunState::Paused, vec![f(0, 1000).build()])], ..forced() }, Outcome::Insufficient(vec![])),
            ("live 59 999 ms", Scenario { live: seen(H, 940_001), ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("live exactly 60 000 ms", Scenario { live: seen(H, 940_000), ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Evict(vec![H])),
            ("speculative playback", Scenario { live: seen(H, 940_001), purpose: Purpose::Playback, ..evict_case(vec![f(0, 1000).intent(q("tt1:1:1")).build()]) }, Outcome::Evict(vec![H])),
            ("recent playback but not prefetch", Scenario { live: seen(H, 940_001), purpose: Purpose::Playback, ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("speculative needs every file prefetch", Scenario { live: seen(H, 940_001), purpose: Purpose::Playback, ..evict_case(vec![f(0, 1000).intent(q("tt1:1:1")).build(), f(1, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("speculative only for playback admission", Scenario { live: seen(H, 940_001), purpose: Purpose::Prefetch, ..evict_case(vec![f(0, 1000).intent(q("tt1:1:1")).build()]) }, Outcome::Insufficient(vec![])),
            ("speculative only for playback maintenance", Scenario { live: seen(H, 940_001), ..evict_case(vec![f(0, 1000).intent(q("tt1:1:1")).build()]) }, Outcome::Insufficient(vec![])),
            ("recent file access without a live entry", evict_case(vec![f(0, 1000).la(NOW).build()]), Outcome::Evict(vec![H])),
            ("live access is the grace, not file access", Scenario { live: seen(H, 900_000), ..evict_case(vec![f(0, 1000).la(NOW).build()]) }, Outcome::Evict(vec![H])),
            ("incomplete torrent", evict_case(vec![f(0, 1000).build(), f(1, 100).progress(DOWNLOADING).build()]), Outcome::Insufficient(vec![])),
            ("only incomplete files", evict_case(vec![f(0, 1000).progress(DOWNLOADING).build()]), Outcome::Insufficient(vec![])),
            ("protected current, maintenance", Scenario { protect: protect("series", &["tt1:1:1"]), ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
            ("protected current, playback", Scenario { protect: protect("series", &["tt1:1:1"]), purpose: Purpose::Playback, ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Evict(vec![H])),
            ("protected window, maintenance", Scenario { protect: protect("series", &["tt1:1:1", "tt1:1:2"]), ..evict_case(vec![f(0, 1000).origin("series", "tt1:1:2").build()]) }, Outcome::Insufficient(vec![])),
            ("protected window, playback", Scenario { protect: protect("series", &["tt1:1:1", "tt1:1:2"]), purpose: Purpose::Playback, ..evict_case(vec![f(0, 1000).origin("series", "tt1:1:2").build()]) }, Outcome::Evict(vec![H])),
            ("protection requires the kind", Scenario { protect: protect("series", &["tt1:1:1"]), ..evict_case(vec![f(0, 1000).origin("anime", "tt1:1:1").build()]) }, Outcome::Evict(vec![H])),
            ("exclude", Scenario { exclude: Some(hash(H)), ..evict_case(vec![f(0, 1000).build()]) }, Outcome::Insufficient(vec![])),
        ];
        for (name, scenario, expected) in rows {
            assert_eq!(scenario.eviction(), expected, "{name}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_evict_order_table() {
        let four = || vec![
            active(A, vec![f(0, 1000).la(5).build()]),
            active(B, vec![f(0, 1000).intent(q("tt1:1:1")).la(30).build()]),
            active(C, vec![f(0, 1000).intent(q("tt1:1:1")).la(10).build()]),
            active(D, vec![f(0, 1000).la(1).build()]),
        ];
        let rows: Vec<(&str, Scenario, Outcome)> = vec![
            ("multi-file uses the earliest file", Scenario { entries: vec![active(A, vec![f(0, 1000).la(50).build(), f(1, 1000).la(10).build()]), active(B, vec![f(0, 1000).la(30).build()])], max: 1, free: 0, ..Scenario::default() }, Outcome::Evict(vec![A, B])),
            ("playback prefetch group first", Scenario { entries: four(), purpose: Purpose::Playback, max: 1, free: 0, ..Scenario::default() }, Outcome::Evict(vec![C, B, D, A])),
            ("maintenance ignores prefetch", Scenario { entries: four(), max: 1, free: 0, ..Scenario::default() }, Outcome::Evict(vec![D, A, C, B])),
            ("prefetch purpose ignores prefetch", Scenario { entries: four(), purpose: Purpose::Prefetch, max: 1, free: 0, ..Scenario::default() }, Outcome::Evict(vec![D, A, C, B])),
            ("torrent with one prefetch file", Scenario { entries: vec![active(A, vec![f(0, 1000).intent(q("tt1:1:1")).la(100).build(), f(1, 1000).la(5).build()]), active(B, vec![f(0, 1000).la(1).build()]), active(C, vec![f(0, 1000).intent(q("tt1:1:1")).la(50).build()])], purpose: Purpose::Playback, max: 1, free: 0, ..Scenario::default() }, Outcome::Evict(vec![C, A, B])),
            ("stable tie across torrents", Scenario { entries: vec![active(B, vec![f(0, 1000).la(10).build()]), active(A, vec![f(0, 1000).la(10).build()])], max: 1, free: 0, ..Scenario::default() }, Outcome::Evict(vec![B, A])),
            ("skip is not an eviction", Scenario { entries: vec![active(B, vec![f(0, 1000).la(10).build()]), active(A, vec![f(0, 1000).la(20).build()]), active(C, vec![f(0, 1000).la(30).build()])], live: seen(B, 940_001), max: 1500, free: 0, ..Scenario::default() }, Outcome::Evict(vec![A, C])),
            ("exclude before order", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()]), active(B, vec![f(0, 1000).la(20).build()]), active(C, vec![f(0, 1000).la(30).build()])], exclude: Some(hash(B)), max: 1500, free: 0, ..Scenario::default() }, Outcome::Evict(vec![A, C])),
            ("stop before a later candidate", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()]), active(B, vec![f(0, 1000).la(20).build()])], max: 1500, free: 0, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("insufficient keeps walk order", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()]), active(B, vec![f(0, 1000).la(20).build()])], max: 1, need: 1000, free: 0, ..Scenario::default() }, Outcome::Insufficient(vec![A, B])),
        ];
        for (name, scenario, expected) in rows {
            assert_eq!(scenario.eviction(), expected, "{name}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_evict_fit_table() {
        let one = || vec![active(A, vec![f(0, 1000).build()])];
        let two = || vec![active(A, vec![f(0, 1000).la(10).build()]), active(B, vec![f(0, 1000).la(20).build()])];
        let rows: Vec<(&str, Scenario, Outcome)> = vec![
            ("fits now, candidates exist", Scenario { entries: one(), max: 1000, free: 0, ..Scenario::default() }, Outcome::Nothing),
            ("max boundary", Scenario { entries: one(), max: 1500, free: 500, need: 500, ..Scenario::default() }, Outcome::Nothing),
            ("max one over", Scenario { entries: one(), max: 1499, free: 500, need: 500, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("free boundary", Scenario { entries: one(), free: 500, need: 500, ..Scenario::default() }, Outcome::Nothing),
            ("free one under", Scenario { entries: one(), free: 499, need: 500, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("min_free boundary", Scenario { entries: one(), free: 1000, min_free: 1000, ..Scenario::default() }, Outcome::Nothing),
            ("min_free one under", Scenario { entries: one(), free: 999, min_free: 1000, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("only max short", Scenario { entries: two(), max: 1500, free: 1_000_000_000, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("only free short", Scenario { entries: two(), max: 1_000_000_000, free: 500, need: 100, min_free: 1000, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("skip then fit", Scenario { entries: vec![active(A, vec![f(0, 400).build()]), active(B, vec![f(0, 1000).la(20).build()])], live: seen(A, 940_001), max: 500, free: 0, ..Scenario::default() }, Outcome::Evict(vec![B])),
            ("no candidates", Scenario { entries: vec![active(A, vec![f(0, 1000).progress(DOWNLOADING).build()])], max: 500, ..Scenario::default() }, Outcome::Insufficient(vec![])),
            ("all ineligible", Scenario { entries: vec![torrent(A, RunState::Paused, vec![f(0, 1000).build()])], max: 500, ..Scenario::default() }, Outcome::Insufficient(vec![])),
            ("still short after all", Scenario { entries: two(), max: 100, need: 1000, free: 0, min_free: 5000, ..Scenario::default() }, Outcome::Insufficient(vec![A, B])),
            ("need counted in free", Scenario { entries: one(), free: 0, need: 1000, ..Scenario::default() }, Outcome::Evict(vec![A])),
            ("estimate includes all evicted", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()]), active(B, vec![f(0, 1000).la(20).build()]), active(C, vec![f(0, 1000).la(30).build()])], free: 0, min_free: 2500, ..Scenario::default() }, Outcome::Evict(vec![A, B, C])),
            ("exclude prevents progress", Scenario { entries: vec![active(A, vec![f(0, 1000).build()]), torrent(B, RunState::Paused, vec![f(0, 1000).build()])], exclude: Some(hash(A)), max: 500, ..Scenario::default() }, Outcome::Insufficient(vec![])),
        ];
        for (name, scenario, expected) in rows {
            assert_eq!(scenario.eviction(), expected, "{name}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_admission_table() {
        let x = || active(X, vec![f(0, 400).build(), f(1, 600).intent(q("tt1:1:1")).progress(DOWNLOADING).build()]);
        let d = || active(D, vec![f(0, 700).intent(q("tt1:1:1")).progress(DOWNLOADING).build()]);
        let rows: Vec<(&str, Scenario, FileKey, Candidate, Intent, Admitted)> = vec![
            ("new fits", Scenario { max: 1000, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Admit(vec![])),
            ("new needs one", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()])], max: 1500, free: 1000, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Admit(vec![A])),
            ("prefetch admission", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()])], max: 1500, free: 1000, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), q("tt1:1:1"), Admitted::Admit(vec![A])),
            ("drop retry fits without evicting", Scenario { entries: vec![x(), d()], max: 2000, free: 1000, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Dropped { drop: vec![(X, 1), (D, 0)], evict: vec![] }),
            ("drop retry needs an eviction", Scenario { entries: vec![x(), d(), active(Z, vec![f(0, 500).la(20).build()])], max: 1_000_000_000, free: 200, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Dropped { drop: vec![(X, 1), (D, 0)], evict: vec![Z, X] }),
            ("attempt 1 already evicts", Scenario { entries: vec![active(A, vec![f(0, 1000).la(10).build()]), active(D, vec![f(0, 700).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], max: 2000, free: 1000, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Admit(vec![A])),
            ("prefetch never drops", Scenario { entries: vec![x(), active(Z, vec![f(0, 500).la(20).build()])], max: 1_000_000_000, free: 200, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), q("tt1:1:1"), Admitted::Refused { error: AdmissionError::CacheFull, evict: vec![Z], drop: vec![] }),
            ("no droppable", Scenario { entries: vec![active(A, vec![f(0, 1000).build()]), torrent(K, RunState::Paused, vec![f(0, 500).intent(q("tt1:1:1")).progress(DOWNLOADING).build()]), active(Z, vec![f(0, 500).intent(q("tt1:1:1")).build()])], live: Live { live_access: HashMap::from([(hash(A), ts(940_001)), (hash(Z), ts(940_001))]), ..Live::default() }, max: 500, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Refused { error: AdmissionError::CacheFull, evict: vec![Z], drop: vec![] }),
            ("tracked, low disk", Scenario { free: 0, min_free: 1, ..Scenario::default() }, key(K, 0), Candidate::Tracked { done: false }, Intent::Playback, Admitted::Refused { error: AdmissionError::NoDisk, evict: vec![], drop: vec![] }),
            ("tracked complete, low disk", Scenario { free: 0, min_free: 1, ..Scenario::default() }, key(K, 0), Candidate::Tracked { done: true }, Intent::Playback, Admitted::Admit(vec![])),
            ("tracked, free == min_free", Scenario { free: 1, min_free: 1, ..Scenario::default() }, key(K, 0), Candidate::Tracked { done: false }, Intent::Playback, Admitted::Admit(vec![])),
            ("tracked failed is not complete", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(failed(FileFailure::NoDisk)).build()])], free: 0, min_free: 1, ..Scenario::default() }, key(K, 0), Candidate::Tracked { done: false }, Intent::Playback, Admitted::Refused { error: AdmissionError::NoDisk, evict: vec![], drop: vec![] }),
            ("drop is per file", Scenario { entries: vec![active(X, vec![f(0, 300).intent(q("tt1:1:1")).progress(DOWNLOADING).build(), f(1, 300).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], max: 100, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Refused { error: AdmissionError::CacheFull, evict: vec![], drop: vec![(X, 0), (X, 1)] }),
            ("drop may hit the new hash", Scenario { entries: vec![active(H, vec![f(0, 300).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], max: 1000, ..Scenario::default() }, key(H, 1), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Dropped { drop: vec![(H, 0)], evict: vec![] }),
            ("drop list excludes the new key", Scenario { entries: vec![active(H, vec![f(0, 1000).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], max: 1000, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Refused { error: AdmissionError::CacheFull, evict: vec![], drop: vec![] }),
            ("refused after drops", Scenario { entries: vec![x(), d()], max: 500, free: 0, ..Scenario::default() }, key(H, 0), Candidate::New(ByteLen::new(1000).expect("len")), Intent::Playback, Admitted::Refused { error: AdmissionError::CacheFull, evict: vec![X], drop: vec![(X, 1), (D, 0)] }),
        ];
        for (name, scenario, k, candidate, intent, expected) in rows {
            assert_eq!(scenario.admission(k, candidate, intent), expected, "{name}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_maint_table() {
        let rows: Vec<(&str, Scenario, Vec<BackendFileStatus>, Vec<Action>)> = vec![
            ("mark complete", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(DOWNLOADING).build()])], live: seen(K, 940_001), ..Scenario::default() }, vec![done(K, 0)], vec![mark(K, 0), Action::WakePrefetch]),
            ("backend not done", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(DOWNLOADING).build()])], live: seen(K, 940_001), ..Scenario::default() }, vec![status(K, 0, false, true)], vec![]),
            ("unselected done file", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(DOWNLOADING).build()])], live: seen(K, 940_001), ..Scenario::default() }, vec![status(K, 0, true, false)], vec![]),
            ("already complete", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: seen(K, 940_001), ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("failed becomes complete", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(failed(FileFailure::NoDisk)).build()])], live: seen(K, 940_001), ..Scenario::default() }, vec![done(K, 0)], vec![mark(K, 0), Action::WakePrefetch]),
            ("park after completion", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(DOWNLOADING).build()])], live: seen(K, 939_999), ..Scenario::default() }, vec![done(K, 0)], vec![mark(K, 0), park(K), Action::WakePrefetch]),
            ("idle exactly 60 000", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: seen(K, 940_000), ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("idle 60 001", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: seen(K, 939_999), ..Scenario::default() }, vec![done(K, 0)], vec![park(K)]),
            ("idle_release shorter", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: seen(K, 970_000), idle_release: Duration::from_secs(10), ..Scenario::default() }, vec![done(K, 0)], vec![park(K)]),
            ("idle_release longer", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: seen(K, 970_000), idle_release: Duration::from_secs(45), ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("eviction grace is fixed", Scenario { entries: vec![active(K, vec![f(0, 1000).la(5).build()]), active(M, vec![f(0, 200).la(10).build()])], live: seen(K, 940_001), idle_release: Duration::from_millis(1), free: 0, min_free: 100, ..Scenario::default() }, vec![], vec![evict(M)]),
            ("direct read recent", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: Live { live_access: HashMap::from([(hash(K), ts(900_000))]), direct_access: HashMap::from([(hash(K), ts(999_000))]), ..Live::default() }, ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("readers", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: Live { readers: HashMap::from([(hash(K), 1)]), live_access: HashMap::from([(hash(K), ts(939_999))]), ..Live::default() }, ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("pending", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: Live { pending: HashMap::from([(hash(K), 1)]), live_access: HashMap::from([(hash(K), ts(939_999))]), ..Live::default() }, ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("evicting skips all", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: Live { evicting: HashSet::from([hash(K)]), live_access: HashMap::from([(hash(K), ts(939_999))]), ..Live::default() }, ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("not ready", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], live: seen(K, 939_999), ..Scenario::default() }, vec![], vec![]),
            ("not live", Scenario { entries: vec![active(K, vec![f(0, 1000).build()])], ..Scenario::default() }, vec![done(K, 0)], vec![]),
            ("incomplete blocks park", Scenario { entries: vec![active(K, vec![f(0, 1000).build(), f(1, 1000).progress(DOWNLOADING).build()])], live: seen(K, 939_999), ..Scenario::default() }, vec![done(K, 0), status(K, 1, false, true)], vec![]),
            ("low disk one victim", Scenario { entries: vec![active(K, vec![f(0, 1000).la(10).build()])], free: 0, min_free: 100, ..Scenario::default() }, vec![], vec![evict(K)]),
            ("low disk evicts just-completed", Scenario { entries: vec![active(K, vec![f(0, 1000).progress(DOWNLOADING).build()])], live: seen(K, 939_999), free: 0, min_free: 100, ..Scenario::default() }, vec![done(K, 0)], vec![mark(K, 0), park(K), Action::WakePrefetch, evict(K)]),
            ("low disk all evictable", Scenario { entries: vec![active(K, vec![f(0, 1000).la(10).build()]), active(L, vec![f(0, 1000).la(20).build()])], live: Live { live_access: HashMap::from([(hash(K), ts(939_999)), (hash(L), ts(939_999))]), ..Live::default() }, free: 0, min_free: 1500, ..Scenario::default() }, vec![done(K, 0), done(L, 0)], vec![park(K), park(L), evict(K), evict(L)]),
            ("low disk insufficient", Scenario { entries: vec![active(K, vec![f(0, 100).la(10).build()]), active(L, vec![f(0, 1000).progress(DOWNLOADING).build()])], live: seen(L, 939_999), free: 0, min_free: 1000, ..Scenario::default() }, vec![], vec![evict(K), fail(L, 0), stop(L)]),
            ("low disk no live", Scenario { entries: vec![active(K, vec![f(0, 1000).la(10).build()])], free: 0, min_free: 1000, ..Scenario::default() }, vec![], vec![evict(K)]),
            ("noDisk marks every incomplete file", Scenario { entries: vec![active(L, vec![f(0, 1000).progress(DOWNLOADING).build(), f(1, 1000).progress(failed(FileFailure::NoDisk)).build(), f(2, 1000).build()])], live: seen(L, 939_999), free: 0, min_free: 100, ..Scenario::default() }, vec![status(L, 0, false, true), status(L, 1, false, true), done(L, 2)], vec![fail(L, 0), fail(L, 1), stop(L)]),
            ("noDisk stops complete torrents", Scenario { entries: vec![active(L, vec![f(0, 1000).build()])], live: seen(L, 940_001), free: 0, min_free: 100, ..Scenario::default() }, vec![done(L, 0)], vec![stop(L)]),
            ("free == min_free", Scenario { free: 100, min_free: 100, ..Scenario::default() }, vec![], vec![]),
            ("nothing to do", Scenario::default(), vec![], vec![]),
        ];
        for (name, scenario, backend, expected) in rows {
            assert_eq!(scenario.maintenance(&backend), expected, "{name}");
        }
    }

    type StartRow = (
        &'static str,
        Vec<TorrentEntry>,
        Option<PlaybackCursor>,
        bool,
        Vec<Action>,
    );

    #[test]
    #[rustfmt::skip]
    fn s_start_table() {
        let cursor = cursor("tt1:1:1");
        let rows: Vec<StartRow> = vec![
            ("stale incomplete", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:2")).progress(DOWNLOADING).build()])], Some(cursor.clone()), true, vec![drop_file(K, 0), Action::WakePrefetch]),
            ("stale complete", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:2")).build()])], Some(cursor.clone()), true, vec![demote(K, 0), Action::WakePrefetch]),
            ("stale metadata timeout", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:2")).progress(failed(FileFailure::MetadataTimeout)).build()])], Some(cursor.clone()), true, vec![drop_file(K, 0), Action::WakePrefetch]),
            ("paused stale", vec![torrent(K, RunState::Paused, vec![f(0, 1000).intent(q("tt1:1:2")).progress(DOWNLOADING).build()])], Some(cursor.clone()), true, vec![Action::WakePrefetch]),
            ("matching parent incomplete", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], Some(cursor.clone()), true, vec![ensure(K, 0), Action::WakePrefetch]),
            ("matching parent complete", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:1")).build()])], Some(cursor.clone()), true, vec![Action::WakePrefetch]),
            ("disabled complete", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:1")).build()])], None, false, vec![demote(K, 0), Action::WakePrefetch]),
            ("disabled incomplete", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], None, false, vec![drop_file(K, 0), Action::WakePrefetch]),
            ("no cursor, enabled", vec![active(K, vec![f(0, 1000).intent(q("tt1:1:1")).progress(DOWNLOADING).build()])], None, true, vec![drop_file(K, 0), Action::WakePrefetch]),
            ("plain download", vec![active(K, vec![f(0, 1000).progress(DOWNLOADING).build()])], Some(cursor.clone()), true, vec![ensure(K, 0), Action::WakePrefetch]),
            ("metadata timeout retry", vec![active(K, vec![f(0, 1000).progress(failed(FileFailure::MetadataTimeout)).build()])], Some(cursor.clone()), true, vec![ensure(K, 0), Action::WakePrefetch]),
            ("other failures", vec![active(K, vec![f(0, 1000).progress(failed(FileFailure::NoDisk)).build()]), active(L, vec![f(0, 1000).progress(failed(FileFailure::Backend(String::from("boom")))).build()])], Some(cursor.clone()), true, vec![Action::WakePrefetch]),
            ("complete", vec![active(K, vec![f(0, 1000).build()])], Some(cursor.clone()), true, vec![Action::WakePrefetch]),
            ("two-pass order", vec![active(A, vec![f(0, 1000).intent(q("tt1:1:2")).progress(failed(FileFailure::MetadataTimeout)).build()]), active(B, vec![f(0, 1000).progress(DOWNLOADING).build()])], Some(cursor.clone()), true, vec![drop_file(A, 0), ensure(B, 0), Action::WakePrefetch]),
            ("paused failed timeout", vec![torrent(K, RunState::Paused, vec![f(0, 1000).progress(failed(FileFailure::MetadataTimeout)).build()])], Some(cursor.clone()), true, vec![Action::WakePrefetch]),
            ("multiple files order", vec![active(A, vec![f(0, 1000).intent(q("tt1:1:2")).progress(DOWNLOADING).build(), f(1, 1000).intent(q("tt1:1:2")).progress(DOWNLOADING).build()])], Some(cursor.clone()), true, vec![drop_file(A, 0), drop_file(A, 1), Action::WakePrefetch]),
        ];
        for (name, entries, cursor, enabled, expected) in rows {
            assert_eq!(on_startup(&entries, cursor.as_ref(), enabled), expected, "{name}");
        }
    }

    const POOL: [&str; 3] = ["tt1:1:1", "tt2:2:2", "tt3:3:3"];

    fn content_at(index: usize) -> ContentId {
        POOL[index % POOL.len()].parse().expect("pool id")
    }

    fn millis() -> impl Strategy<Value = i64> {
        prop_oneof![
            Just(NOW - 120_000),
            Just(NOW - 60_000),
            Just(NOW - 59_999),
            Just(NOW),
        ]
    }

    type FileSpec = (u64, u8, bool, i64);
    type TorrentSpec = (
        Vec<FileSpec>,
        bool,
        u8,
        u8,
        Option<i64>,
        Option<i64>,
        bool,
        usize,
    );

    fn file_spec() -> impl Strategy<Value = FileSpec> {
        (
            1u64..=64,
            prop_oneof![2 => Just(0u8), 1 => Just(1u8), 1 => Just(2u8)],
            any::<bool>(),
            millis(),
        )
    }

    fn torrent_spec() -> impl Strategy<Value = TorrentSpec> {
        (
            prop::collection::vec(file_spec(), 1..=2),
            prop_oneof![3 => Just(false), 1 => Just(true)],
            prop_oneof![3 => Just(0u8), 1 => Just(1u8)],
            prop_oneof![3 => Just(0u8), 1 => Just(1u8)],
            proptest::option::of(millis()),
            proptest::option::of(millis()),
            prop_oneof![3 => Just(false), 1 => Just(true)],
            0usize..3,
        )
    }

    fn plan_key(entry: &TorrentEntry, purpose: Purpose) -> (u8, Timestamp) {
        let playback = purpose == Purpose::Playback;
        entry
            .files()
            .filter(|file| file.complete())
            .map(|file| {
                let group = if playback && file.prefetch() { 0 } else { 1 };
                (group, file.last_access)
            })
            .min()
            .expect("a candidate has a complete file")
    }

    fn eligible(entry: &TorrentEntry, live: &Live, protect: &Protected, purpose: Purpose) -> bool {
        let hash = entry.hash();
        if !entry.files().any(|file| file.complete())
            || live.evicting.contains(&hash)
            || live.readers(hash) > 0
            || entry.run == RunState::Paused
            || live.pending(hash) > 0
        {
            return false;
        }
        let speculative =
            purpose == Purpose::Playback && entry.files().all(|f| f.complete() && f.prefetch());
        if let Some(access) = live.live_access.get(&hash)
            && ts(NOW).since(*access) < IDLE_GRACE
            && !speculative
        {
            return false;
        }
        entry.complete()
            && (purpose == Purpose::Playback
                || !entry.files().any(|file| protect.matches(&file.origin)))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn s_evict_plan_safety(
            specs in prop::collection::vec(torrent_spec(), 0..=4),
            exclude_pick in proptest::option::of(0usize..4),
            max_cache in 1u64..=300,
            min_free in 0u64..=50,
            free in 0u64..=300,
            need in 0u64..=100,
            purpose_code in 0u8..3,
            protect_mask in 0u8..8,
        ) {
            let purpose = [Purpose::Maintenance, Purpose::Playback, Purpose::Prefetch][usize::from(purpose_code)];
            let mut entries = Vec::new();
            let mut live = Live::default();
            for (index, (files, paused, readers, pending, live_at, direct_at, evicting, origin_pick)) in specs.into_iter().enumerate() {
                let code = A + index as u8;
                let id = content_at(origin_pick);
                let mut cached = Vec::new();
                for (file_index, (len, progress_code, prefetch, last_access)) in files.into_iter().enumerate() {
                    let progress = match progress_code {
                        0 => FileProgress::Complete,
                        1 => FileProgress::Downloading,
                        _ => FileProgress::Failed(FileFailure::NoDisk),
                    };
                    let intent = if prefetch { q(POOL[0]) } else { Intent::Playback };
                    let mut file = f(file_index as u32, len).progress(progress).intent(intent).la(last_access).build();
                    file.origin.content.id = id.clone();
                    cached.push(file);
                }
                entries.push(torrent(code, if paused { RunState::Paused } else { RunState::Active }, cached));
                if readers > 0 { live.readers.insert(hash(code), u32::from(readers)); }
                if pending > 0 { live.pending.insert(hash(code), u32::from(pending)); }
                if let Some(at) = live_at { live.live_access.insert(hash(code), ts(at)); }
                if let Some(at) = direct_at { live.direct_access.insert(hash(code), ts(at)); }
                if evicting { live.evicting.insert(hash(code)); }
            }
            let exclude = exclude_pick.and_then(|pick| entries.get(pick).map(TorrentEntry::hash));
            let protect = Protected {
                kind: StremioType::parse("series").expect("kind"),
                ids: (0..3).filter(|index| protect_mask & (1 << index) != 0).map(content_at).collect(),
            };
            let limits = CacheLimits::new(ByteSize::new(max_cache), ByteSize::new(min_free)).expect("max > 0");
            let usage = DiskUsage { free: ByteSize::new(free) };
            let need = ByteSize::new(need);
            let plan = plan_eviction(&entries, &live, &protect, usage, &limits, need, exclude, purpose, ts(NOW));
            let planned: Vec<InfoHash> = match &plan {
                EvictionPlan::NothingNeeded => Vec::new(),
                EvictionPlan::Evict(hs) => hs.iter().copied().collect(),
                EvictionPlan::Insufficient { evict } => evict.clone(),
            };
            let alloc_of = |hash: InfoHash| entries.iter().find(|entry| entry.hash() == hash).map(alloc).expect("planned hash is an entry");
            let total: u64 = entries.iter().map(alloc).sum();
            let fits = |used: u64, space: u64| used + need.get() <= max_cache && space >= need.get() + min_free;
            for (position, hash) in planned.iter().enumerate() {
                prop_assert_ne!(Some(*hash), exclude);
                prop_assert_eq!(planned.iter().filter(|other| *other == hash).count(), 1);
                let entry = entries.iter().find(|entry| entry.hash() == *hash).expect("planned hash is an entry");
                prop_assert_eq!(entry.run, RunState::Active);
                prop_assert!(entry.complete());
                prop_assert!(!live.evicting.contains(hash));
                prop_assert_eq!(live.readers(*hash), 0);
                prop_assert_eq!(live.pending(*hash), 0);
                if purpose != Purpose::Playback {
                    prop_assert!(!entry.files().any(|file| protect.matches(&file.origin)));
                }
                if let Some(access) = live.live_access.get(hash)
                    && ts(NOW).since(*access) < IDLE_GRACE
                {
                    prop_assert_eq!(purpose, Purpose::Playback);
                    prop_assert!(entry.files().all(|file| file.complete() && file.prefetch()));
                }
                if position > 0 {
                    let previous = entries.iter().find(|entry| entry.hash() == planned[position - 1]).expect("previous hash is an entry");
                    let previous_key = plan_key(previous, purpose);
                    let current_key = plan_key(entry, purpose);
                    prop_assert!(previous_key <= current_key);
                    if previous_key == current_key {
                        let previous_position = entries.iter().position(|entry| entry.hash() == planned[position - 1]).expect("previous position");
                        let current_position = entries.iter().position(|entry| entry.hash() == *hash).expect("current position");
                        prop_assert!(previous_position <= current_position);
                    }
                }
            }
            let evicted_total: u64 = planned.iter().map(|hash| alloc_of(*hash)).sum();
            match &plan {
                EvictionPlan::NothingNeeded => prop_assert!(fits(total, free)),
                EvictionPlan::Evict(_) => {
                    prop_assert!(fits(total - evicted_total, free + evicted_total));
                    let last = alloc_of(*planned.last().expect("non-empty"));
                    prop_assert!(!fits(total - (evicted_total - last), free + (evicted_total - last)));
                }
                EvictionPlan::Insufficient { evict } => {
                    prop_assert!(!fits(total - evicted_total, free + evicted_total));
                    let expected: HashSet<InfoHash> = entries.iter()
                        .filter(|entry| Some(entry.hash()) != exclude && eligible(entry, &live, &protect, purpose))
                        .map(TorrentEntry::hash)
                        .collect();
                    prop_assert_eq!(evict.iter().copied().collect::<HashSet<_>>(), expected);
                }
            }
        }
    }
}
