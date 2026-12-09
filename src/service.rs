use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use http_body::{Body as HttpBody, Frame};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;

use crate::addons::Addons;
use crate::backend::{
    BackendError, BackendFileStatus, BackendRef, DownloadBackend, Locator, Metadata, TorrentPhase,
    TorrentSource,
};
use crate::config::Config;
use crate::core::Timestamp;
use crate::core::cache::{
    self, Action, AdmissionStep, ByteSize, CachedFile, DiskUsage, FileFailure, FileProgress,
    Intent, Live, PeerHints, Protected, RunState, TorrentEntry,
};
use crate::core::prefetch::{self, CursorChange, PlaybackCursor, Prefetch, PrefetchStep};
use crate::core::stremio::{
    self, CachedFileView, ContentRef, Episode, Offer, PlayDescriptor, PlayKey, SourceId,
    StremioType,
};
use crate::core::torrent::{
    Availability, ByteLen, ChosenFile, FileChoice, FileIdx, FileKey, InfoHash, PieceMap,
    RangeRequest, TorrentLayout, TorrentRef,
};
use crate::store::{Store, StoreError};

const CHUNK: usize = 256 * 1024;
const CHANNEL_CAPACITY: usize = 4;
const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(1);
const METADATA_POLL: Duration = Duration::from_millis(250);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const ABORT_GRACE: Duration = Duration::from_secs(1);
const FILE_OPEN_BACKOFF: Duration = Duration::from_millis(500);

type Chunk = Result<axum::body::Bytes, std::io::Error>;
type ChunkSender = mpsc::Sender<Chunk>;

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
    inner: Arc<Inner<B>>,
}

struct Inner<B: DownloadBackend> {
    config: Config,
    store: Store,
    addons: Addons,
    backend: B,
    disk: Arc<dyn FreeSpace>,
    live: Arc<Mutex<LiveState>>,
    mutation: tokio::sync::Mutex<()>,
    prefetch_wake: Notify,
    shutdown: watch::Sender<bool>,
    closing: AtomicBool,
    tasks: Mutex<JoinSet<()>>,
}

struct LiveState {
    entries: HashMap<InfoHash, TorrentEntry>,
    order: Vec<FileKey>,
    readers: HashMap<InfoHash, u32>,
    file_readers: HashMap<FileKey, u32>,
    pending: HashMap<InfoHash, u32>,
    live_access: HashMap<InfoHash, Timestamp>,
    direct_access: HashMap<InfoHash, Timestamp>,
    ensures: HashMap<InfoHash, Arc<Ensure>>,
    evictions: HashMap<InfoHash, Arc<Notify>>,
    layouts: HashMap<InfoHash, TorrentLayout>,
    verifying: HashSet<InfoHash>,
    prefetch_generation: u64,
    prefetch: Option<Prefetch>,
}

impl LiveState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            readers: HashMap::new(),
            file_readers: HashMap::new(),
            pending: HashMap::new(),
            live_access: HashMap::new(),
            direct_access: HashMap::new(),
            ensures: HashMap::new(),
            evictions: HashMap::new(),
            layouts: HashMap::new(),
            verifying: HashSet::new(),
            prefetch_generation: 0,
            prefetch: None,
        }
    }
}

struct Ensure {
    tx: watch::Sender<Option<EnsureOutcome>>,
}

type EnsureOutcome = Result<Ready, EnsureFailure>;

#[derive(Clone, Debug)]
enum EnsureFailure {
    Backend(BackendError),
    MetadataTimeout,
    Io {
        kind: std::io::ErrorKind,
        message: String,
    },
}

#[derive(Clone)]
struct Ready {
    reference: BackendRef,
    layout: TorrentLayout,
}

impl Ensure {
    fn new() -> Self {
        let (tx, _) = watch::channel::<Option<EnsureOutcome>>(None);
        Self { tx }
    }

    fn subscribe(&self) -> watch::Receiver<Option<EnsureOutcome>> {
        self.tx.subscribe()
    }

    fn finish(&self, outcome: EnsureOutcome) {
        self.tx.send_replace(Some(outcome));
    }
}

struct EnsureTaskGuard {
    cell: Arc<Ensure>,
    live: Arc<Mutex<LiveState>>,
    hash: InfoHash,
    finished: bool,
}

impl EnsureTaskGuard {
    fn new(cell: Arc<Ensure>, live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self {
            cell,
            live,
            hash,
            finished: false,
        }
    }

    fn finish(mut self, outcome: EnsureOutcome) {
        self.finished = true;
        self.release();
        self.cell.finish(outcome);
    }

    fn release(&self) {
        let mut state = lock(&self.live);
        if state
            .ensures
            .get(&self.hash)
            .is_some_and(|current| Arc::ptr_eq(current, &self.cell))
        {
            state.ensures.remove(&self.hash);
        }
    }
}

impl Drop for EnsureTaskGuard {
    fn drop(&mut self) {
        self.release();
        if !self.finished {
            self.cell
                .finish(Err(EnsureFailure::Backend(BackendError::Unavailable(
                    "ensure cancelled".to_string(),
                ))));
        }
    }
}

enum ReadGuard {
    Backend {
        live: Arc<Mutex<LiveState>>,
        key: FileKey,
    },
    Direct {
        live: Arc<Mutex<LiveState>>,
        hash: InfoHash,
    },
}

impl ReadGuard {
    fn backend(live: Arc<Mutex<LiveState>>, key: FileKey) -> Self {
        {
            let mut state = lock(&live);
            *state.readers.entry(key.hash).or_insert(0) += 1;
            *state.file_readers.entry(key).or_insert(0) += 1;
        }
        Self::Backend { live, key }
    }

    fn direct_reserved(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self::Direct { live, hash }
    }
}

fn release_count<K: std::hash::Hash + Eq>(counts: &mut HashMap<K, u32>, key: K) {
    if let Some(count) = counts.get_mut(&key) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(&key);
        }
    }
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        let stamp = now();
        match self {
            Self::Backend { live, key } => {
                let mut state = lock(live);
                release_count(&mut state.readers, key.hash);
                release_count(&mut state.file_readers, *key);
                state.live_access.insert(key.hash, stamp);
            }
            Self::Direct { live, hash } => {
                let mut state = lock(live);
                release_count(&mut state.readers, *hash);
                state.direct_access.insert(*hash, stamp);
            }
        }
    }
}

struct EvictionGate {
    live: Arc<Mutex<LiveState>>,
    hash: InfoHash,
    gate: Arc<Notify>,
}

impl EvictionGate {
    fn close(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Option<Self> {
        let gate = {
            let mut state = lock(&live);
            if state.ensures.contains_key(&hash)
                || state.readers.get(&hash).copied().unwrap_or(0) > 0
                || state.pending.get(&hash).copied().unwrap_or(0) > 0
            {
                return None;
            }
            let gate = Arc::new(Notify::new());
            state.evictions.insert(hash, gate.clone());
            gate
        };
        Some(Self { live, hash, gate })
    }
}

impl Drop for EvictionGate {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.live);
            state.evictions.remove(&self.hash);
        }
        self.gate.notify_waiters();
    }
}

struct PendingGuard {
    live: Arc<Mutex<LiveState>>,
    hash: InfoHash,
}

impl PendingGuard {
    fn reserved(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self { live, hash }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.live);
        if let Some(count) = state.pending.get_mut(&self.hash) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.pending.remove(&self.hash);
            }
        }
    }
}

fn lock(live: &Mutex<LiveState>) -> std::sync::MutexGuard<'_, LiveState> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> Timestamp {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    Timestamp::from_millis(i64::try_from(millis).unwrap_or(i64::MAX))
}

fn range_bounds(range: &RangeRequest) -> (u64, u64) {
    match range {
        RangeRequest::Whole(range) | RangeRequest::Partial(range) => (range.start(), range.end()),
    }
}

fn range_status(range: &RangeRequest) -> StatusCode {
    match range {
        RangeRequest::Whole(_) => StatusCode::OK,
        RangeRequest::Partial(_) => StatusCode::PARTIAL_CONTENT,
    }
}

fn header_number(value: u64) -> HeaderValue {
    HeaderValue::from_str(&value.to_string()).expect("a number is a valid header value")
}

fn play_headers(filename: &str, media: &str, len: ByteLen, range: RangeRequest) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(media).expect("a media type is a valid header value"),
    );
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let (start, end) = range_bounds(&range);
    headers.insert(CONTENT_LENGTH, header_number(end - start + 1));
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "inline; filename*=UTF-8''{}",
            stremio::encode_uri_component(filename)
        ))
        .expect("a percent-encoded name is valid ASCII"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=0"),
    );
    if matches!(range, RangeRequest::Partial(_)) {
        headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{}", len.get()))
                .expect("a content range is valid ASCII"),
        );
    }
    headers
}

fn entries_snapshot(state: &LiveState) -> Vec<TorrentEntry> {
    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(state.entries.len());
    for key in &state.order {
        if seen.insert(key.hash)
            && let Some(entry) = state.entries.get(&key.hash)
        {
            entries.push(entry.clone());
        }
    }
    let mut leftover: Vec<InfoHash> = state
        .entries
        .keys()
        .copied()
        .filter(|hash| !seen.contains(hash))
        .collect();
    leftover.sort();
    for hash in leftover {
        if let Some(entry) = state.entries.get(&hash) {
            entries.push(entry.clone());
        }
    }
    entries
}

fn live_snapshot(state: &LiveState) -> Live {
    Live {
        readers: state.readers.clone(),
        pending: state.pending.clone(),
        live_access: state.live_access.clone(),
        direct_access: state.direct_access.clone(),
        evicting: state.evictions.keys().copied().collect(),
    }
}

fn access_stamp(state: &LiveState, hash: InfoHash) -> Option<Timestamp> {
    match (state.live_access.get(&hash), state.direct_access.get(&hash)) {
        (Some(live), Some(direct)) => Some((*live).max(*direct)),
        (Some(live), None) => Some(*live),
        (None, Some(direct)) => Some(*direct),
        (None, None) => None,
    }
}

fn protect(state: &LiveState) -> Protected {
    match &state.prefetch {
        None => Protected::empty(),
        Some(prefetch) => Protected::from_cursor(prefetch.cursor(), prefetch.window()),
    }
}

fn paused(state: &LiveState, hash: InfoHash) -> bool {
    state
        .entries
        .get(&hash)
        .is_some_and(|entry| entry.run() == RunState::Paused)
}

fn failure_text(progress: &FileProgress) -> Option<String> {
    match progress {
        FileProgress::Downloading | FileProgress::Complete => None,
        FileProgress::Failed(FileFailure::MetadataTimeout) => Some("metadataTimeout".to_string()),
        FileProgress::Failed(FileFailure::NoDisk) => Some("noDisk".to_string()),
        FileProgress::Failed(FileFailure::Backend(message)) => Some(message.clone()),
    }
}

fn failure_token(error: &ServiceError) -> String {
    let token = match error {
        ServiceError::NotFound => "notFound",
        ServiceError::InvalidSource => "invalidSource",
        ServiceError::InvalidTorrent => "invalidTorrent",
        ServiceError::UnsafePath => "unsafePath",
        ServiceError::MissingVideo => "missingVideo",
        ServiceError::InvalidRange { .. } => "invalidRange",
        ServiceError::Paused => "torrentPaused",
        ServiceError::Busy => "torrentBusy",
        ServiceError::EvictBusy => "evictBusy",
        ServiceError::Stopped => "torrentStopped",
        ServiceError::MetadataTimeout => "metadataTimeout",
        ServiceError::CacheFull => "cacheFull",
        ServiceError::NoDisk => "noDisk",
        ServiceError::ForeignTorrent => "foreignTorrent",
        ServiceError::Backend(message) | ServiceError::Addon(message) => return message.clone(),
        ServiceError::Store(error) => return error.to_string(),
        ServiceError::Io(error) => return error.to_string(),
    };
    token.to_string()
}

fn file_failure(error: &ServiceError) -> FileFailure {
    match error {
        ServiceError::MetadataTimeout => FileFailure::MetadataTimeout,
        ServiceError::NoDisk => FileFailure::NoDisk,
        other => FileFailure::Backend(failure_token(other)),
    }
}

fn display_name(file: &CachedFile) -> String {
    file.path
        .as_path()
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| file.path.as_path().to_string_lossy().into_owned())
}

fn torrent_ref(entry: &TorrentEntry, file: &CachedFile) -> TorrentRef {
    TorrentRef {
        hash: entry.hash(),
        choice: FileChoice::Exact(file.idx),
        trackers: entry.peers().trackers.clone(),
        web_seeds: entry.peers().web_seeds.clone(),
        private: entry.peers().private,
        filename_hint: Some(file.path.as_path().to_string_lossy().into_owned()),
    }
}

fn peer_hints(descriptor: &PlayDescriptor) -> PeerHints {
    PeerHints {
        trackers: descriptor.torrent.trackers.clone(),
        web_seeds: descriptor.torrent.web_seeds.clone(),
        private: descriptor.torrent.private,
    }
}

fn intent_for(entries: &[TorrentEntry], key: FileKey, meaningful: bool) -> Intent {
    if meaningful {
        return Intent::Playback;
    }
    entries
        .iter()
        .find(|entry| entry.hash() == key.hash)
        .and_then(|entry| entry.file(key.idx))
        .map(|file| file.intent.clone())
        .unwrap_or(Intent::Playback)
}

fn put_entry(state: &mut LiveState, entry: TorrentEntry) {
    let hash = entry.hash();
    for file in entry.files() {
        let key = FileKey {
            hash,
            idx: file.idx,
        };
        if !state.order.contains(&key) {
            state.order.push(key);
        }
    }
    state.entries.insert(hash, entry);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvictMode {
    Automatic,
    Manual,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvictionResult {
    Evicted,
    Skipped,
}

enum TryResult {
    Stale,
    Answered(bool),
}

impl<B: DownloadBackend> Debrief<B> {
    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    pub fn play_key(&self) -> &PlayKey {
        self.inner.config.play_key()
    }

    pub async fn start(
        config: Config,
        store: Store,
        addons: Addons,
        backend: B,
    ) -> Result<Self, ServiceError> {
        Self::start_with_disk(config, store, addons, backend, Arc::new(Statvfs)).await
    }

    pub async fn start_with_disk(
        config: Config,
        store: Store,
        addons: Addons,
        backend: B,
        disk: Arc<dyn FreeSpace>,
    ) -> Result<Self, ServiceError> {
        Inner::start(config, store, addons, backend, disk).await
    }

    pub async fn shutdown(&self) {
        self.inner.shutdown().await;
    }

    pub async fn streams(&self, content: ContentRef) -> Result<Vec<Offer>, ServiceError> {
        Ok(self.inner.streams_listing(&content).await)
    }

    pub async fn open(
        &self,
        descriptor: PlayDescriptor,
        range: Option<&str>,
        method: Method,
    ) -> Result<PlayResponse, ServiceError> {
        self.inner.open(&descriptor, range, &method).await
    }

    pub async fn pause(&self, hash: InfoHash) -> Result<(), ServiceError> {
        self.inner.pause(hash).await
    }

    pub async fn resume(&self, hash: InfoHash) -> Result<(), ServiceError> {
        self.inner.resume(hash).await
    }

    pub async fn evict(&self, hash: InfoHash) -> Result<(), ServiceError> {
        self.inner.evict(hash).await
    }

    pub async fn downloads(&self) -> Vec<DownloadItem> {
        self.inner.downloads().await
    }

    pub async fn sources(&self) -> Vec<SourceInfo> {
        self.inner.sources().await
    }
}

impl<B: DownloadBackend> Drop for Debrief<B> {
    fn drop(&mut self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        self.inner.shutdown.send_replace(true);
        self.inner.prefetch_wake.notify_one();
    }
}

impl<B: DownloadBackend> Inner<B> {
    fn lock(&self) -> std::sync::MutexGuard<'_, LiveState> {
        lock(&self.live)
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    fn cache_dir(&self) -> &Path {
        self.config.cache_dir()
    }

    fn torrent_path(&self, hash: InfoHash) -> PathBuf {
        self.config
            .state_dir()
            .join("torrents")
            .join(format!("{hash}.torrent"))
    }

    fn spawn(self: &Arc<Self>, future: impl Future<Output = ()> + Send + 'static) -> bool {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        while tasks.try_join_next().is_some() {}
        if self.closing() {
            return false;
        }
        tasks.spawn(future);
        true
    }

    async fn send_chunk(&self, sender: &ChunkSender, chunk: Chunk) -> bool {
        let mut shutdown = self.shutdown.subscribe();
        tokio::select! {
            result = sender.send(chunk) => result.is_ok(),
            _ = shutdown.wait_for(|value| *value) => false,
        }
    }

    async fn detached<T, F>(self: &Arc<Self>, body: F) -> Result<T, ServiceError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, ServiceError>> + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        if !self.spawn(async move {
            let _ = sender.send(body.await);
        }) {
            return Err(ServiceError::Stopped);
        }
        receiver.await.unwrap_or(Err(ServiceError::Stopped))
    }

    async fn start(
        config: Config,
        store: Store,
        addons: Addons,
        backend: B,
        disk: Arc<dyn FreeSpace>,
    ) -> Result<Debrief<B>, ServiceError> {
        create_private_dir(config.cache_dir()).await?;
        create_private_dir(&config.state_dir().join("torrents")).await?;
        let entries = store.load_torrents().await?;
        let stored_cursor = store.load_cursor().await?;
        let active_cursor = if config.prefetch().is_some() {
            stored_cursor.filter(|cursor| cursor.kind.is_episodic())
        } else {
            None
        };
        let mut state = LiveState::new();
        for entry in &entries {
            for file in entry.files() {
                state.order.push(FileKey {
                    hash: entry.hash(),
                    idx: file.idx,
                });
            }
            state.entries.insert(entry.hash(), entry.clone());
        }
        if let (Some(cursor), Some(prefetch_config)) = (active_cursor.clone(), config.prefetch()) {
            state.prefetch = Some(Prefetch::new(cursor, prefetch_config.ahead));
        }
        let (shutdown, _) = watch::channel(false);
        let inner = Arc::new(Inner {
            config,
            store,
            addons,
            backend,
            disk,
            live: Arc::new(Mutex::new(state)),
            mutation: tokio::sync::Mutex::new(()),
            prefetch_wake: Notify::new(),
            shutdown,
            closing: AtomicBool::new(false),
            tasks: Mutex::new(JoinSet::new()),
        });
        for action in cache::on_startup(&entries, active_cursor.as_ref()) {
            match action {
                Action::Demote(key) => {
                    let _mutation = inner.mutation.lock().await;
                    inner.set_intent(key, Intent::Playback).await?;
                }
                Action::DropFile(key) => {
                    let _mutation = inner.mutation.lock().await;
                    if let Err(error) = inner.drop_file_locked(key).await {
                        tracing::warn!(%error, "startup drop");
                    }
                }
                Action::Ensure(key) => {
                    let task_inner = inner.clone();
                    inner.spawn(async move { task_inner.startup_ensure(key).await });
                }
                Action::WakePrefetch => inner.wake_prefetch(),
                _ => {}
            }
        }
        inner.spawn(Self::maintenance_loop(inner.clone()));
        inner.spawn(Self::prefetch_loop(inner.clone()));
        Ok(Debrief { inner })
    }

    async fn shutdown(self: &Arc<Self>) {
        self.closing.store(true, Ordering::SeqCst);
        self.shutdown.send_replace(true);
        self.prefetch_wake.notify_one();
        let mut tasks = {
            let mut guard = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        let drained = tokio::time::timeout(SHUTDOWN_GRACE, async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            tasks.abort_all();
            let reaped = tokio::time::timeout(ABORT_GRACE, async {
                while tasks.join_next().await.is_some() {}
            })
            .await;
            if reaped.is_err() {
                tracing::warn!("tasks still running after shutdown");
            }
        }
        if tokio::time::timeout(SHUTDOWN_GRACE, self.mutation.lock())
            .await
            .is_err()
        {
            tracing::warn!("mutation still running after shutdown");
        }
    }

    fn wake_prefetch(&self) {
        {
            let mut state = self.lock();
            if let Some(prefetch) = state.prefetch.as_mut() {
                prefetch.wake();
            }
        }
        self.prefetch_wake.notify_one();
    }

    fn free_space(&self) -> Result<ByteSize, ServiceError> {
        Ok(ByteSize::new(self.disk.free(self.cache_dir())?))
    }

    async fn startup_ensure(self: Arc<Self>, key: FileKey) {
        let Some((entry, file)) = ({
            let state = self.lock();
            state.entries.get(&key.hash).and_then(|entry| {
                entry
                    .file(key.idx)
                    .map(|file| (entry.clone(), file.clone()))
            })
        }) else {
            return;
        };
        let torrent = torrent_ref(&entry, &file);
        match self.ensure_ready(&torrent).await {
            Ok(ready) => {
                let _mutation = self.mutation.lock().await;
                let current = { self.lock().entries.get(&key.hash).cloned() };
                let Some(current) = current else {
                    return;
                };
                if current.run() == RunState::Paused {
                    return;
                }
                if current.file(key.idx).is_none() {
                    return;
                }
                if let Err(error) = self.backend.select(&ready.reference, &[key.idx]).await {
                    tracing::warn!(%error, "startup select");
                    return;
                }
                self.lock().live_access.insert(key.hash, now());
            }
            Err(error) => {
                if matches!(error, ServiceError::Stopped) {
                    return;
                }
                let _mutation = self.mutation.lock().await;
                let current = { self.lock().entries.get(&key.hash).cloned() };
                let Some(current) = current else {
                    return;
                };
                if current.run() == RunState::Paused {
                    return;
                }
                let reason = file_failure(&error);
                if let Err(error) = self
                    .update_file(key, |file| file.progress = FileProgress::Failed(reason))
                    .await
                {
                    tracing::warn!(%error, "startup failure persist");
                }
            }
        }
    }

    async fn update_file(
        &self,
        key: FileKey,
        update: impl FnOnce(&mut CachedFile),
    ) -> Result<(), ServiceError> {
        let entry = {
            let mut state = self.lock();
            let Some(entry) = state.entries.get(&key.hash).cloned() else {
                return Ok(());
            };
            let Some(mut file) = entry.file(key.idx).cloned() else {
                return Ok(());
            };
            update(&mut file);
            let entry = entry.upsert_file(file);
            state.entries.insert(key.hash, entry.clone());
            entry
        };
        self.store.save_torrent(&entry).await?;
        Ok(())
    }

    async fn set_progress(&self, key: FileKey, progress: FileProgress) -> Result<(), ServiceError> {
        self.update_file(key, |file| file.progress = progress).await
    }

    async fn set_intent(&self, key: FileKey, intent: Intent) -> Result<(), ServiceError> {
        self.update_file(key, |file| file.intent = intent).await
    }

    async fn streams_listing(&self, content: &ContentRef) -> Vec<Offer> {
        let entries = {
            let state = self.lock();
            entries_snapshot(&state)
        };
        let mut cached = Vec::new();
        for entry in &entries {
            for file in entry.files() {
                if file.progress == FileProgress::Complete && file.origin.content == *content {
                    cached.push(CachedFileView {
                        hash: entry.hash(),
                        idx: file.idx,
                        filename: display_name(file),
                        len: file.len,
                        source: file.origin.source.clone(),
                        content: file.origin.content.clone(),
                        trackers: entry.peers().trackers.clone(),
                        web_seeds: entry.peers().web_seeds.clone(),
                        private: entry.peers().private,
                    });
                }
            }
        }
        let per_source = self.addons.streams(content).await;
        stremio::present(content, &cached, per_source)
    }

    async fn ensure_ready(self: &Arc<Self>, torrent: &TorrentRef) -> Result<Ready, ServiceError> {
        enum Step {
            Wait(watch::Receiver<Option<EnsureOutcome>>),
            Spawn(Arc<Ensure>, watch::Receiver<Option<EnsureOutcome>>),
        }
        let hash = torrent.hash;
        let step = {
            let mut state = self.lock();
            if state.evictions.contains_key(&hash) {
                return Err(ServiceError::EvictBusy);
            }
            if paused(&state, hash) {
                return Err(ServiceError::Paused);
            }
            if let Some(layout) = state.layouts.get(&hash) {
                return Ok(Ready {
                    reference: BackendRef::new(hash),
                    layout: layout.clone(),
                });
            }
            match state.ensures.get(&hash) {
                Some(cell) => Step::Wait(cell.subscribe()),
                None => {
                    let cell = Arc::new(Ensure::new());
                    let receiver = cell.subscribe();
                    state.ensures.insert(hash, cell.clone());
                    Step::Spawn(cell, receiver)
                }
            }
        };
        match step {
            Step::Wait(receiver) => wait_ensure(receiver).await,
            Step::Spawn(cell, receiver) => {
                let guard = EnsureTaskGuard::new(cell.clone(), self.live.clone(), hash);
                let inner = self.clone();
                let torrent = torrent.clone();
                self.spawn(async move { inner.run_ensure(torrent, cell, guard).await });
                wait_ensure(receiver).await
            }
        }
    }

    async fn run_ensure(
        self: Arc<Self>,
        torrent: TorrentRef,
        _cell: Arc<Ensure>,
        guard: EnsureTaskGuard,
    ) {
        let outcome = self.do_ensure(&torrent).await;
        guard.finish(outcome);
    }

    async fn do_ensure(&self, torrent: &TorrentRef) -> Result<Ready, EnsureFailure> {
        let hash = torrent.hash;
        let stored = tokio::fs::read(self.torrent_path(hash)).await.ok();
        let from_magnet = stored.is_none();
        let source = stored
            .map(TorrentSource::File)
            .unwrap_or(TorrentSource::Magnet);
        let mut wanted = torrent.clone();
        if !wanted.private {
            let mut seen = HashSet::new();
            wanted.trackers = self
                .config
                .default_trackers()
                .iter()
                .chain(wanted.trackers.iter())
                .filter(|tracker| seen.insert((*tracker).clone()))
                .cloned()
                .collect();
        }
        let reference = self
            .backend
            .ensure(&wanted, source)
            .await
            .map_err(EnsureFailure::from)?;
        {
            let mut state = self.lock();
            state.live_access.insert(hash, now());
        }
        let mut delay = if from_magnet {
            (self.config.metadata_timeout() / 4).clamp(MIN_BACKOFF, MAX_BACKOFF)
        } else {
            METADATA_POLL
        };
        let started = tokio::time::Instant::now();
        let layout = loop {
            if self.closing() {
                let _ = self.backend.remove(&reference, false).await;
                self.cleanup(hash, true).await;
                return Err(EnsureFailure::Backend(BackendError::Unavailable(
                    "shutting down".to_string(),
                )));
            }
            match self.backend.metadata(&reference).await {
                Ok(Metadata::Ready(layout)) => break layout,
                Ok(Metadata::Pending) => {}
                Err(BackendError::NotFound) => {
                    self.cleanup(hash, true).await;
                    return Err(EnsureFailure::Backend(BackendError::Stopped));
                }
                Err(error) => {
                    self.cleanup(hash, false).await;
                    return Err(EnsureFailure::from(error));
                }
            }
            if from_magnet && started.elapsed() >= self.config.metadata_timeout() {
                let verifying = self.backend.status().await.is_ok_and(|statuses| {
                    statuses.iter().any(|status| {
                        status.hash == hash && status.phase == TorrentPhase::Verifying
                    })
                });
                if !verifying {
                    let _ = self.backend.remove(&reference, false).await;
                    self.cleanup(hash, true).await;
                    return Err(EnsureFailure::MetadataTimeout);
                }
            }
            tokio::time::sleep(delay).await;
            if !from_magnet {
                delay = (delay * 2).min(MAX_BACKOFF);
            }
        };
        let bytes = match self.backend.export(&reference).await {
            Ok(bytes) => bytes,
            Err(error) => {
                self.cleanup(hash, false).await;
                return Err(match error {
                    BackendError::NotFound => EnsureFailure::Backend(BackendError::Stopped),
                    other => EnsureFailure::from(other),
                });
            }
        };
        if let Err(error) = self.write_torrent_file(hash, &bytes).await {
            self.cleanup(hash, false).await;
            return Err(EnsureFailure::Io {
                kind: error.kind(),
                message: error.to_string(),
            });
        }
        let verifying = self
            .backend
            .status()
            .await
            .ok()
            .and_then(|statuses| statuses.into_iter().find(|status| status.hash == hash))
            .is_some_and(|status| status.phase == TorrentPhase::Verifying);
        {
            let mut state = self.lock();
            state.layouts.insert(hash, layout.clone());
            if verifying {
                state.verifying.insert(hash);
            } else {
                state.verifying.remove(&hash);
            }
        }
        Ok(Ready { reference, layout })
    }

    fn clear_ready(&self, hash: InfoHash) {
        let mut state = self.lock();
        state.layouts.remove(&hash);
        state.verifying.remove(&hash);
        state.live_access.remove(&hash);
    }

    async fn cleanup(&self, hash: InfoHash, removed: bool) {
        {
            let mut state = self.lock();
            state.layouts.remove(&hash);
            state.verifying.remove(&hash);
            state.live_access.remove(&hash);
        }
        if !removed {
            let _ = self.backend.remove(&BackendRef::new(hash), false).await;
        }
    }

    async fn write_torrent_file(&self, hash: InfoHash, bytes: &[u8]) -> std::io::Result<()> {
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options.open(self.torrent_path(hash)).await?;
        file.write_all(bytes).await?;
        file.sync_all().await?;
        Ok(())
    }

    async fn open(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
        range: Option<&str>,
        method: &Method,
    ) -> Result<PlayResponse, ServiceError> {
        if let Some(response) = self.try_open_cached(descriptor, range, method).await? {
            return Ok(response);
        }
        let hash = descriptor.torrent.hash;
        let pending = {
            let mut state = self.lock();
            if state.evictions.contains_key(&hash) {
                return Err(ServiceError::EvictBusy);
            }
            if paused(&state, hash) {
                return Err(ServiceError::Paused);
            }
            *state.pending.entry(hash).or_insert(0) += 1;
            PendingGuard::reserved(self.live.clone(), hash)
        };
        let ready = self.ensure_ready(&descriptor.torrent).await?;
        let chosen = ready
            .layout
            .choose(&descriptor.torrent.choice)
            .map_err(|_| ServiceError::MissingVideo)?;
        let parsed =
            RangeRequest::parse(range, chosen.len()).map_err(|_| ServiceError::InvalidRange {
                len: chosen.len().get(),
            })?;
        let meaningful = *method == Method::GET && prefetch::meaningful(&parsed, chosen.len());
        if meaningful {
            self.record_playback(descriptor).await?;
        }
        let guard = if *method == Method::GET {
            let key = FileKey {
                hash,
                idx: chosen.idx,
            };
            let intent = {
                let state = self.lock();
                intent_for(&entries_snapshot(&state), key, meaningful)
            };
            Some(
                self.select_file(
                    descriptor,
                    &chosen,
                    &ready.reference,
                    intent,
                    Intent::Playback,
                )
                .await?,
            )
        } else {
            None
        };
        if *method == Method::GET && meaningful {
            self.wake_prefetch();
        }
        drop(pending);
        let status = range_status(&parsed);
        let filename = chosen
            .path
            .as_path()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("video");
        let headers = play_headers(filename, chosen.media.as_str(), chosen.len(), parsed);
        if *method != Method::GET {
            return Ok(PlayResponse {
                status,
                headers,
                body: PlayBody::Empty,
            });
        }
        let locator = match self.backend.locate(&ready.reference, &chosen).await {
            Ok(locator) => locator,
            Err(BackendError::NotFound) => {
                self.clear_ready(hash);
                return Err(ServiceError::Stopped);
            }
            Err(error) => return Err(ServiceError::from(error)),
        };
        let guard = guard.expect("a GET selects a file");
        match locator {
            Locator::LocalPath(path) => {
                let body =
                    self.spawn_backend_producer(hash, ready.reference, chosen, path, parsed, guard);
                Ok(PlayResponse {
                    status,
                    headers,
                    body: PlayBody::Stream(body),
                })
            }
            Locator::Http(_) | Locator::Redirect(_) => Err(ServiceError::Backend(
                "this backend uses a locator the service does not support".to_string(),
            )),
        }
    }

    async fn try_open_cached(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
        range: Option<&str>,
        method: &Method,
    ) -> Result<Option<PlayResponse>, ServiceError> {
        let FileChoice::Exact(idx) = descriptor.torrent.choice else {
            return Ok(None);
        };
        let hash = descriptor.torrent.hash;
        let (file, guard, handle) = loop {
            let (gate, reserved) = {
                let mut state = self.lock();
                match state.evictions.get(&hash).cloned() {
                    Some(gate) => (Some(gate), None),
                    None => {
                        let matches: Vec<CachedFile> = state
                            .entries
                            .get(&hash)
                            .into_iter()
                            .flat_map(|entry| entry.files())
                            .filter(|file| {
                                file.idx == idx && file.progress == FileProgress::Complete
                            })
                            .cloned()
                            .collect();
                        if matches.len() != 1 {
                            return Ok(None);
                        }
                        *state.readers.entry(hash).or_insert(0) += 1;
                        state.direct_access.insert(hash, now());
                        (None, matches.into_iter().next())
                    }
                }
            };
            if let Some(gate) = gate {
                let notified = gate.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let current = { self.lock().evictions.get(&hash).cloned() };
                if !current.is_some_and(|current| Arc::ptr_eq(&current, &gate)) {
                    continue;
                }
                notified.await;
                continue;
            }
            let file = reserved.expect("a claim without a gate reserves a file");
            let guard = ReadGuard::direct_reserved(self.live.clone(), hash);
            match open_cached_file(self.cache_dir(), hash, &file).await {
                Some(handle) => break (file, guard, handle),
                None => {
                    drop(guard);
                    return Ok(None);
                }
            }
        };
        let parsed =
            RangeRequest::parse(range, file.len).map_err(|_| ServiceError::InvalidRange {
                len: file.len.get(),
            })?;
        let meaningful = *method == Method::GET && prefetch::meaningful(&parsed, file.len);
        if *method == Method::GET {
            if meaningful {
                self.record_playback(descriptor).await?;
            }
            self.touch_file(
                FileKey {
                    hash,
                    idx: file.idx,
                },
                !meaningful,
            )
            .await?;
            if meaningful {
                self.wake_prefetch();
            }
        }
        let status = range_status(&parsed);
        let headers = play_headers(&display_name(&file), file.media.as_str(), file.len, parsed);
        let body = if *method == Method::GET {
            PlayBody::Stream(self.spawn_direct_producer(
                handle,
                parsed,
                guard,
                FileKey {
                    hash,
                    idx: file.idx,
                },
            ))
        } else {
            drop(guard);
            drop(handle);
            PlayBody::Empty
        };
        Ok(Some(PlayResponse {
            status,
            headers,
            body,
        }))
    }

    async fn touch_file(
        self: &Arc<Self>,
        key: FileKey,
        preserve_intent: bool,
    ) -> Result<(), ServiceError> {
        let inner = self.clone();
        self.detached(async move { inner.touch_file_locked(key, preserve_intent).await })
            .await
    }

    async fn touch_file_locked(
        &self,
        key: FileKey,
        preserve_intent: bool,
    ) -> Result<(), ServiceError> {
        let _mutation = self.mutation.lock().await;
        self.update_file(key, |file| {
            file.last_access = now();
            if !preserve_intent {
                file.intent = Intent::Playback;
            }
        })
        .await
    }

    async fn touch_after_stream(self: &Arc<Self>, key: FileKey) {
        let inner = self.clone();
        let _ = self
            .detached(async move {
                inner.touch_after_stream_locked(key).await;
                Ok(())
            })
            .await;
    }

    async fn touch_after_stream_locked(&self, key: FileKey) {
        let _mutation = self.mutation.lock().await;
        if let Err(error) = self.update_file(key, |file| file.last_access = now()).await {
            tracing::warn!(%error, "stream touch");
        }
    }

    async fn select_file(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
        chosen: &ChosenFile,
        reference: &BackendRef,
        intent: Intent,
        admission: Intent,
    ) -> Result<ReadGuard, ServiceError> {
        let inner = self.clone();
        let descriptor = descriptor.clone();
        let chosen = chosen.clone();
        let reference = *reference;
        self.detached(async move {
            let _mutation = inner.mutation.lock().await;
            inner
                .select_file_locked(&descriptor, &chosen, &reference, intent, admission)
                .await
        })
        .await
    }

    async fn run_admission_steps(
        &self,
        steps: Vec<AdmissionStep>,
        excluded: &mut HashSet<InfoHash>,
    ) -> Result<usize, ServiceError> {
        let mut moved = 0;
        for step in steps {
            match step {
                AdmissionStep::Evict(hash) => {
                    if excluded.contains(&hash) {
                        continue;
                    }
                    match self.evict_locked(hash, EvictMode::Automatic).await {
                        Ok(EvictionResult::Evicted) => moved += 1,
                        Ok(EvictionResult::Skipped) => {
                            excluded.insert(hash);
                        }
                        Err(error) => {
                            tracing::warn!(%error, "admission evict");
                            excluded.insert(hash);
                        }
                    }
                }
                AdmissionStep::DropFile(key) => {
                    self.drop_file_locked(key).await?;
                    let gone = {
                        let state = self.lock();
                        state
                            .entries
                            .get(&key.hash)
                            .and_then(|entry| entry.file(key.idx))
                            .is_none()
                    };
                    if gone {
                        moved += 1;
                    }
                }
            }
        }
        Ok(moved)
    }

    async fn select_file_locked(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
        chosen: &ChosenFile,
        reference: &BackendRef,
        intent: Intent,
        admission: Intent,
    ) -> Result<ReadGuard, ServiceError> {
        let hash = descriptor.torrent.hash;
        let key = FileKey {
            hash,
            idx: chosen.idx,
        };
        {
            let state = self.lock();
            if state.evictions.contains_key(&hash) {
                return Err(ServiceError::EvictBusy);
            }
            if paused(&state, hash) {
                return Err(ServiceError::Paused);
            }
        }
        let entries = {
            let state = self.lock();
            entries_snapshot(&state)
        };
        let backend_done = entries
            .iter()
            .filter(|entry| entry.hash() == hash)
            .find_map(|entry| entry.file(key.idx))
            .is_some_and(|file| file.progress == FileProgress::Complete);
        let usage = DiskUsage {
            free: self.free_space()?,
        };
        let admission_plan = {
            let state = self.lock();
            cache::admit(
                &entries,
                &live_snapshot(&state),
                &protect(&state),
                usage,
                self.config.limits(),
                key,
                chosen.len(),
                backend_done,
                &admission,
                now(),
            )
        };
        let mut excluded = HashSet::new();
        let mut plan = admission_plan;
        loop {
            let outcome = plan.outcome;
            let empty = plan.steps.is_empty();
            let before = excluded.len();
            let moved = self.run_admission_steps(plan.steps, &mut excluded).await?;
            if let Err(error) = outcome {
                return Err(match error {
                    cache::AdmissionError::CacheFull => ServiceError::CacheFull,
                    cache::AdmissionError::NoDisk => ServiceError::NoDisk,
                });
            }
            if empty {
                break;
            }
            if moved == 0 && excluded.len() == before {
                return Err(ServiceError::CacheFull);
            }
            let usage = DiskUsage {
                free: self.free_space()?,
            };
            plan = {
                let state = self.lock();
                let mut live = live_snapshot(&state);
                live.evicting.extend(excluded.iter().copied());
                cache::admit(
                    &entries_snapshot(&state),
                    &live,
                    &protect(&state),
                    usage,
                    self.config.limits(),
                    key,
                    chosen.len(),
                    backend_done,
                    &admission,
                    now(),
                )
            };
        }
        if let Err(error) = self.backend.select(reference, &[chosen.idx]).await {
            if matches!(error, BackendError::NotFound) {
                self.clear_ready(hash);
                return Err(ServiceError::Stopped);
            }
            return Err(ServiceError::from(error));
        }
        let done_after = match self.backend.availability(reference, chosen).await {
            Ok(Availability::Complete) => true,
            Ok(Availability::Opaque { done }) => done,
            Ok(Availability::Pieces(map)) => {
                map.readable_from(0, chosen.len().get() - 1) == chosen.len().get()
            }
            Err(BackendError::NotFound) => {
                self.clear_ready(hash);
                false
            }
            Err(_) => false,
        };
        let file = CachedFile {
            idx: chosen.idx,
            path: chosen.path.clone(),
            len: chosen.len(),
            media: chosen.media,
            origin: descriptor.origin.clone(),
            intent,
            last_access: now(),
            added_at: now(),
            progress: if done_after {
                FileProgress::Complete
            } else {
                FileProgress::Downloading
            },
            paused_downloaded: ByteSize::new(0),
        };
        let entry = {
            let mut state = self.lock();
            let mut entry =
                state.entries.get(&hash).cloned().unwrap_or_else(|| {
                    TorrentEntry::new(hash, peer_hints(descriptor), file.clone())
                });
            entry = entry.upsert_file(file);
            put_entry(&mut state, entry.clone());
            state.live_access.insert(hash, now());
            entry
        };
        self.store.save_torrent(&entry).await?;
        Ok(ReadGuard::backend(self.live.clone(), key))
    }

    async fn try_prefetch_select(
        self: &Arc<Self>,
        candidate: &PlayDescriptor,
        parent: &Episode,
        generation: u64,
    ) -> TryResult {
        let ready = match self.ensure_ready(&candidate.torrent).await {
            Ok(ready) => ready,
            Err(_) => return TryResult::Answered(false),
        };
        let _mutation = self.mutation.lock().await;
        {
            let state = self.lock();
            if state.prefetch_generation != generation || self.closing() {
                return TryResult::Stale;
            }
            if state.evictions.contains_key(&candidate.torrent.hash)
                || paused(&state, candidate.torrent.hash)
            {
                return TryResult::Answered(false);
            }
        }
        let chosen = match ready.layout.choose(&candidate.torrent.choice) {
            Ok(chosen) => chosen,
            Err(_) => return TryResult::Answered(false),
        };
        let intent = Intent::Prefetch {
            parent: parent.clone(),
        };
        match self
            .select_file_locked(candidate, &chosen, &ready.reference, intent.clone(), intent)
            .await
        {
            Ok(guard) => {
                drop(guard);
                TryResult::Answered(true)
            }
            Err(_) => TryResult::Answered(false),
        }
    }

    async fn record_playback(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
    ) -> Result<(), ServiceError> {
        let inner = self.clone();
        let descriptor = descriptor.clone();
        self.detached(async move { inner.record_playback_locked(&descriptor).await })
            .await
    }

    async fn record_playback_locked(
        &self,
        descriptor: &PlayDescriptor,
    ) -> Result<(), ServiceError> {
        let Some(prefetch_config) = self.config.prefetch() else {
            return Ok(());
        };
        let _mutation = self.mutation.lock().await;
        let current = {
            let state = self.lock();
            state
                .prefetch
                .as_ref()
                .map(|prefetch| prefetch.cursor().clone())
        };
        match prefetch::on_play(current.as_ref(), descriptor, Some(prefetch_config)) {
            CursorChange::Unchanged => {}
            CursorChange::Cleared => {
                {
                    let mut state = self.lock();
                    state.prefetch_generation += 1;
                    state.prefetch = None;
                }
                self.cancel_obsolete_locked(None).await?;
                self.store.save_cursor(None).await?;
            }
            CursorChange::Moved(cursor) => {
                {
                    let mut state = self.lock();
                    state.prefetch_generation += 1;
                    state.prefetch = Some(Prefetch::new(cursor.clone(), prefetch_config.ahead));
                }
                self.cancel_obsolete_locked(Some(&cursor)).await?;
                self.store.save_cursor(Some(&cursor)).await?;
            }
        }
        self.wake_prefetch();
        Ok(())
    }

    async fn cancel_obsolete_locked(
        &self,
        cursor: Option<&PlaybackCursor>,
    ) -> Result<(), ServiceError> {
        let entries = {
            let state = self.lock();
            entries_snapshot(&state)
        };
        let backend_files: Vec<BackendFileStatus> = match self.backend.status().await {
            Ok(statuses) => statuses
                .into_iter()
                .flat_map(|torrent| torrent.files)
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "prefetch cancel status");
                return Ok(());
            }
        };
        for action in prefetch::obsolete_prefetches(&entries, cursor, &backend_files) {
            match action {
                Action::MarkComplete(key) => {
                    self.set_progress(key, FileProgress::Complete).await?;
                }
                Action::DropFile(key) => self.drop_file_locked(key).await?,
                _ => {}
            }
        }
        Ok(())
    }

    async fn evict_locked(
        &self,
        hash: InfoHash,
        mode: EvictMode,
    ) -> Result<EvictionResult, ServiceError> {
        let Some(gate) = EvictionGate::close(self.live.clone(), hash) else {
            return Ok(EvictionResult::Skipped);
        };
        let reference = BackendRef::new(hash);
        let outcome = async {
            match self.backend.remove(&reference, true).await {
                Ok(()) | Err(BackendError::NotFound) => {}
                Err(error) => return Err(ServiceError::from(error)),
            }
            let directory = remove_cache_dir(self.cache_dir(), hash).await;
            if mode == EvictMode::Manual {
                let _ = tokio::fs::remove_file(self.torrent_path(hash)).await;
            }
            {
                let mut state = self.lock();
                state.entries.remove(&hash);
                state.order.retain(|key| key.hash != hash);
                state.layouts.remove(&hash);
                state.verifying.remove(&hash);
                state.live_access.remove(&hash);
                state.direct_access.remove(&hash);
                let dropped: Vec<FileKey> = state
                    .file_readers
                    .keys()
                    .filter(|key| key.hash == hash)
                    .copied()
                    .collect();
                for key in dropped {
                    state.file_readers.remove(&key);
                }
            }
            self.store.delete_torrent(hash).await?;
            directory
        }
        .await;
        drop(gate);
        outcome.map(|()| EvictionResult::Evicted)
    }

    async fn drop_file_locked(&self, key: FileKey) -> Result<(), ServiceError> {
        let entry = {
            let state = self.lock();
            state
                .entries
                .get(&key.hash)
                .cloned()
                .ok_or(ServiceError::NotFound)?
        };
        entry.file(key.idx).ok_or(ServiceError::NotFound)?;
        if { self.lock().file_readers.get(&key).copied().unwrap_or(0) } > 0 {
            return Ok(());
        }
        let reference = BackendRef::new(key.hash);
        let last = entry.files().count() == 1;
        let result = if last {
            self.backend.remove(&reference, false).await
        } else {
            self.backend.deselect(&reference, &[key.idx]).await
        };
        match result {
            Ok(()) | Err(BackendError::NotFound) => {}
            Err(error) => return Err(ServiceError::from(error)),
        }
        let kept = entry.without_file(key.idx);
        {
            let mut state = self.lock();
            state.order.retain(|existing| *existing != key);
            state.file_readers.remove(&key);
            match &kept {
                Some(entry) => {
                    state.entries.insert(key.hash, entry.clone());
                }
                None => {
                    state.entries.remove(&key.hash);
                    state.layouts.remove(&key.hash);
                    state.verifying.remove(&key.hash);
                    state.live_access.remove(&key.hash);
                    state.direct_access.remove(&key.hash);
                }
            }
        }
        match kept {
            Some(entry) => self.store.save_torrent(&entry).await?,
            None => self.store.delete_torrent(key.hash).await?,
        }
        Ok(())
    }

    async fn pause(self: &Arc<Self>, hash: InfoHash) -> Result<(), ServiceError> {
        let inner = self.clone();
        self.detached(async move { inner.pause_locked(hash).await })
            .await
    }

    async fn pause_locked(&self, hash: InfoHash) -> Result<(), ServiceError> {
        let _mutation = self.mutation.lock().await;
        let entry = { self.lock().entries.get(&hash).cloned() }.ok_or(ServiceError::NotFound)?;
        {
            let state = self.lock();
            if state.readers.get(&hash).copied().unwrap_or(0) > 0
                || state.pending.get(&hash).copied().unwrap_or(0) > 0
            {
                return Err(ServiceError::Busy);
            }
        }
        let statuses = self.backend.status().await.unwrap_or_default();
        let by_idx: HashMap<FileIdx, BackendFileStatus> = statuses
            .into_iter()
            .find(|status| status.hash == hash)
            .map(|status| {
                status
                    .files
                    .into_iter()
                    .map(|file| (file.key.idx, file))
                    .collect()
            })
            .unwrap_or_default();
        let reference = BackendRef::new(hash);
        match self.backend.stop(&reference).await {
            Ok(()) | Err(BackendError::NotFound) => {}
            Err(error) => return Err(ServiceError::from(error)),
        }
        let mut entry = entry;
        let files: Vec<CachedFile> = entry.files().cloned().collect();
        for file in files {
            let status = by_idx.get(&file.idx);
            let progress = if status.is_some_and(|status| status.done) {
                FileProgress::Complete
            } else {
                file.progress.clone()
            };
            let paused_downloaded = status
                .map(|status| ByteSize::new(status.downloaded))
                .unwrap_or(file.paused_downloaded);
            entry = entry.upsert_file(CachedFile {
                progress,
                paused_downloaded,
                ..file
            });
        }
        entry = entry.pause();
        self.lock().entries.insert(hash, entry.clone());
        self.store.save_torrent(&entry).await?;
        Ok(())
    }

    async fn resume(self: &Arc<Self>, hash: InfoHash) -> Result<(), ServiceError> {
        let inner = self.clone();
        self.detached(async move { inner.resume_locked(hash).await })
            .await
    }

    async fn resume_locked(self: &Arc<Self>, hash: InfoHash) -> Result<(), ServiceError> {
        let wanted = {
            let _mutation = self.mutation.lock().await;
            let entry =
                { self.lock().entries.get(&hash).cloned() }.ok_or(ServiceError::NotFound)?;
            let entry = entry.resume();
            self.lock().entries.insert(hash, entry.clone());
            self.store.save_torrent(&entry).await?;
            entry
                .files()
                .filter(|file| file.progress != FileProgress::Complete)
                .map(|file| file.idx)
                .collect::<Vec<FileIdx>>()
        };
        if wanted.is_empty() {
            self.wake_prefetch();
            return Ok(());
        }
        let torrent = {
            let state = self.lock();
            let entry = state.entries.get(&hash).ok_or(ServiceError::NotFound)?;
            let file = entry.file(wanted[0]).ok_or(ServiceError::NotFound)?;
            torrent_ref(entry, file)
        };
        let ready = match self.ensure_ready(&torrent).await {
            Ok(ready) => ready,
            Err(ServiceError::Paused) => return Ok(()),
            Err(error) => return Err(error),
        };
        {
            let _mutation = self.mutation.lock().await;
            let current =
                { self.lock().entries.get(&hash).cloned() }.ok_or(ServiceError::Stopped)?;
            if current.run() == RunState::Paused {
                return Ok(());
            }
            for idx in wanted {
                let Some(file) = current.file(idx).cloned() else {
                    continue;
                };
                let chosen = ready
                    .layout
                    .choose(&FileChoice::Exact(idx))
                    .map_err(|_| ServiceError::MissingVideo)?;
                let descriptor = PlayDescriptor {
                    torrent: torrent_ref(&current, &file),
                    origin: file.origin.clone(),
                };
                let intent = file.intent.clone();
                match self
                    .select_file_locked(
                        &descriptor,
                        &chosen,
                        &ready.reference,
                        intent.clone(),
                        intent,
                    )
                    .await
                {
                    Ok(guard) => drop(guard),
                    Err(error) => return Err(error),
                }
            }
            self.lock().live_access.insert(hash, now());
        }
        self.wake_prefetch();
        Ok(())
    }

    async fn evict(self: &Arc<Self>, hash: InfoHash) -> Result<(), ServiceError> {
        let inner = self.clone();
        self.detached(async move { inner.evict_locked_pub(hash).await })
            .await
    }

    async fn evict_locked_pub(&self, hash: InfoHash) -> Result<(), ServiceError> {
        let _mutation = self.mutation.lock().await;
        {
            self.lock()
                .entries
                .get(&hash)
                .ok_or(ServiceError::NotFound)?;
        }
        {
            let state = self.lock();
            if state.evictions.contains_key(&hash)
                || state.ensures.contains_key(&hash)
                || state.readers.get(&hash).copied().unwrap_or(0) > 0
                || state.pending.get(&hash).copied().unwrap_or(0) > 0
            {
                return Err(ServiceError::EvictBusy);
            }
        }
        match self.evict_locked(hash, EvictMode::Manual).await? {
            EvictionResult::Evicted => Ok(()),
            EvictionResult::Skipped => Err(ServiceError::EvictBusy),
        }
    }

    async fn downloads(&self) -> Vec<DownloadItem> {
        let (entries, ensuring, layouts, verifying) = {
            let state = self.lock();
            (
                entries_snapshot(&state),
                state.ensures.keys().copied().collect::<HashSet<InfoHash>>(),
                state.layouts.keys().copied().collect::<HashSet<InfoHash>>(),
                state.verifying.clone(),
            )
        };
        let statuses = self.backend.status().await.unwrap_or_default();
        let mut items = Vec::new();
        for entry in &entries {
            let hash = entry.hash();
            let status = statuses.iter().find(|status| status.hash == hash);
            let phase = if verifying.contains(&hash) {
                DownloadStatus::Verifying
            } else if ensuring.contains(&hash) && !layouts.contains(&hash) {
                DownloadStatus::Metadata
            } else {
                DownloadStatus::Downloading
            };
            for file in entry.files() {
                let backend_file = status.and_then(|status| {
                    status
                        .files
                        .iter()
                        .find(|candidate| candidate.key.idx == file.idx)
                });
                let is_paused = entry.run() == RunState::Paused;
                let download_status = if is_paused {
                    DownloadStatus::Paused
                } else if file.progress == FileProgress::Complete {
                    DownloadStatus::Complete
                } else if phase == DownloadStatus::Metadata {
                    DownloadStatus::Metadata
                } else if phase == DownloadStatus::Verifying {
                    DownloadStatus::Verifying
                } else if backend_file.is_some_and(|candidate| candidate.done) {
                    DownloadStatus::Complete
                } else if matches!(file.progress, FileProgress::Failed(_)) {
                    DownloadStatus::Error
                } else {
                    DownloadStatus::Downloading
                };
                let downloaded = if is_paused && file.progress != FileProgress::Complete {
                    file.paused_downloaded.get()
                } else if backend_file.is_some_and(|candidate| candidate.done)
                    || file.progress == FileProgress::Complete
                {
                    file.len.get()
                } else {
                    backend_file
                        .map(|candidate| candidate.downloaded)
                        .unwrap_or(0)
                };
                let error = match download_status {
                    DownloadStatus::Metadata | DownloadStatus::Verifying => None,
                    _ => failure_text(&file.progress),
                };
                items.push(DownloadItem {
                    info_hash: hash,
                    paused: is_paused,
                    filename: display_name(file),
                    status: download_status,
                    prefetch: matches!(file.intent, Intent::Prefetch { .. }),
                    bytes: file.len.get(),
                    downloaded,
                    progress: downloaded as f64 / file.len.get() as f64,
                    peers: if is_paused {
                        0
                    } else {
                        status.map(|status| status.peers).unwrap_or(0)
                    },
                    speed: if is_paused {
                        0
                    } else {
                        status.map(|status| status.speed).unwrap_or(0)
                    },
                    path: self
                        .cache_dir()
                        .join(hash.to_string())
                        .join(file.path.as_path()),
                    error,
                });
            }
        }
        items
    }

    async fn sources(&self) -> Vec<SourceInfo> {
        self.addons
            .configured_manifests()
            .into_iter()
            .map(|(id, manifest)| {
                let mut seen = HashSet::new();
                let mut types = Vec::new();
                for scope in manifest.stream.iter().chain(manifest.meta.iter()) {
                    for kind in scope.types.iter().flatten() {
                        if seen.insert(kind.as_str().to_string()) {
                            types.push(kind.clone());
                        }
                    }
                }
                SourceInfo {
                    id,
                    name: manifest.name.clone(),
                    types,
                }
            })
            .collect()
    }

    async fn maintenance_loop(self: Arc<Self>) {
        let period = self.config.maintenance_interval();
        let mut shutdown = self.shutdown.subscribe();
        if *shutdown.borrow() {
            return;
        }
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => return,
            }
            if *shutdown.borrow() {
                return;
            }
            if let Err(error) = self.maintenance_tick().await {
                tracing::warn!(%error, "maintenance");
            }
        }
    }

    async fn maintenance_tick(self: &Arc<Self>) -> Result<(), ServiceError> {
        if self.closing() {
            return Ok(());
        }
        let _mutation = self.mutation.lock().await;
        let statuses = match self.backend.status().await {
            Ok(statuses) => statuses,
            Err(error) => {
                tracing::warn!(%error, "maintenance status");
                return Ok(());
            }
        };
        let at = now();
        let idle_release = self.config.idle_release();
        let ready: HashSet<InfoHash> = {
            let mut state = self.lock();
            let reported: HashSet<InfoHash> = statuses.iter().map(|status| status.hash).collect();
            for status in &statuses {
                if status.phase == TorrentPhase::Verifying {
                    state.verifying.insert(status.hash);
                } else {
                    state.verifying.remove(&status.hash);
                }
            }
            state.verifying.retain(|hash| reported.contains(hash));
            state
                .entries
                .iter()
                .filter(|(_, entry)| entry.run() == RunState::Active)
                .filter(|(hash, _)| state.layouts.contains_key(hash))
                .map(|(hash, _)| *hash)
                .collect()
        };
        let orphans: Vec<InfoHash> = {
            let mut state = self.lock();
            let mut orphans = Vec::new();
            for hash in statuses.iter().map(|status| status.hash) {
                if state.entries.contains_key(&hash)
                    || state.ensures.contains_key(&hash)
                    || state.readers.get(&hash).copied().unwrap_or(0) > 0
                    || state.pending.get(&hash).copied().unwrap_or(0) > 0
                    || state.evictions.contains_key(&hash)
                {
                    continue;
                }
                let stamp = access_stamp(&state, hash);
                match stamp {
                    Some(stamp) if at.since(stamp) > idle_release => orphans.push(hash),
                    Some(_) => {}
                    None => {
                        state.live_access.insert(hash, at);
                    }
                }
            }
            orphans
        };
        for hash in orphans {
            let Some(gate) = EvictionGate::close(self.live.clone(), hash) else {
                continue;
            };
            let still_orphan = {
                let state = self.lock();
                !state.entries.contains_key(&hash)
                    && access_stamp(&state, hash)
                        .is_some_and(|stamp| at.since(stamp) > idle_release)
            };
            if !still_orphan {
                drop(gate);
                continue;
            }
            match self.backend.remove(&BackendRef::new(hash), false).await {
                Ok(()) | Err(BackendError::NotFound) => {
                    let mut state = self.lock();
                    state.layouts.remove(&hash);
                    state.verifying.remove(&hash);
                    state.live_access.remove(&hash);
                    state.direct_access.remove(&hash);
                }
                Err(error) => tracing::warn!(%error, "maintenance orphan"),
            }
            drop(gate);
        }
        let entries = {
            let state = self.lock();
            entries_snapshot(&state)
        };
        let backend_files: Vec<BackendFileStatus> = statuses
            .iter()
            .filter(|status| ready.contains(&status.hash))
            .flat_map(|status| status.files.clone())
            .collect();
        let usage = match self.free_space() {
            Ok(free) => DiskUsage { free },
            Err(error) => {
                tracing::warn!(%error, "maintenance disk");
                return Ok(());
            }
        };
        let (live, protect) = {
            let state = self.lock();
            (live_snapshot(&state), protect(&state))
        };
        let actions = cache::maintain(
            &entries,
            &live,
            &backend_files,
            &protect,
            usage,
            self.config.limits(),
            idle_release,
            at,
        );
        for action in &actions {
            match action {
                Action::MarkComplete(key) => {
                    if let Err(error) = self.set_progress(*key, FileProgress::Complete).await {
                        tracing::warn!(%error, "maintenance mark");
                    }
                }
                Action::Fail(key, reason) => {
                    if let Err(error) = self
                        .set_progress(*key, FileProgress::Failed(reason.clone()))
                        .await
                    {
                        tracing::warn!(%error, "maintenance fail");
                    }
                }
                Action::Demote(key) => {
                    if let Err(error) = self.set_intent(*key, Intent::Playback).await {
                        tracing::warn!(%error, "maintenance demote");
                    }
                }
                _ => {}
            }
        }
        for action in actions {
            match action {
                Action::Park(hash) => {
                    match self.backend.stop(&BackendRef::new(hash)).await {
                        Ok(()) | Err(BackendError::NotFound) => {}
                        Err(error) => tracing::warn!(%error, "park"),
                    }
                    let mut state = self.lock();
                    state.live_access.remove(&hash);
                    state.direct_access.remove(&hash);
                }
                Action::Evict(hash) => {
                    if let Err(error) = self.evict_locked(hash, EvictMode::Automatic).await {
                        tracing::warn!(%error, "maintenance evict");
                    }
                }
                Action::DropFile(key) => {
                    if let Err(error) = self.drop_file_locked(key).await {
                        tracing::warn!(%error, "maintenance drop");
                    }
                }
                Action::StopAll(hash) => match self.backend.stop(&BackendRef::new(hash)).await {
                    Ok(()) | Err(BackendError::NotFound) => {}
                    Err(error) => tracing::warn!(%error, "maintenance stop"),
                },
                Action::WakePrefetch => self.wake_prefetch(),
                _ => {}
            }
        }
        {
            let mut state = self.lock();
            let readers = state.readers.clone();
            state.direct_access.retain(|hash, stamp| {
                readers.contains_key(hash) || at.since(*stamp) <= idle_release
            });
        }
        Ok(())
    }

    async fn prefetch_loop(self: Arc<Self>) {
        let mut shutdown = self.shutdown.subscribe();
        if *shutdown.borrow() {
            return;
        }
        loop {
            if *shutdown.borrow() {
                return;
            }
            let (generation, cursor, step) = {
                let cursor_state = {
                    let state = self.lock();
                    state
                        .prefetch
                        .as_ref()
                        .map(|prefetch| (prefetch.cursor().clone(), state.prefetch_generation))
                };
                let Some((cursor, generation)) = cursor_state else {
                    tokio::select! {
                        _ = self.prefetch_wake.notified() => {}
                        _ = shutdown.changed() => {}
                    }
                    continue;
                };
                let meta_sources = self
                    .addons
                    .meta_sources(&cursor.kind, cursor.episode.series.as_str())
                    .await;
                let mut state = self.lock();
                if state.prefetch_generation != generation {
                    continue;
                }
                let entries = entries_snapshot(&state);
                let Some(prefetch) = state.prefetch.as_mut() else {
                    continue;
                };
                let step = prefetch.step(&entries, &meta_sources, now());
                (generation, cursor, step)
            };
            match step {
                PrefetchStep::RetryAt(at) => {
                    let delay = at.since(now());
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.prefetch_wake.notified() => {}
                        _ = shutdown.changed() => return,
                    }
                }
                PrefetchStep::NeedMeta { source } => {
                    let meta = self
                        .addons
                        .meta(&source, &cursor.kind, cursor.episode.series.as_str())
                        .await;
                    let update = {
                        let mut state = self.lock();
                        if state.prefetch_generation != generation {
                            continue;
                        }
                        let Some(prefetch) = state.prefetch.as_mut() else {
                            continue;
                        };
                        prefetch.on_meta(&source, meta.as_ref().ok());
                        prefetch.take_cursor_update()
                    };
                    if let Some(cursor) = update {
                        let _mutation = self.mutation.lock().await;
                        let stale = { self.lock().prefetch_generation != generation };
                        if !stale && let Err(error) = self.store.save_cursor(Some(&cursor)).await {
                            tracing::warn!(%error, "prefetch cursor");
                        }
                    }
                }
                PrefetchStep::NeedStreams { episode } => {
                    let content = ContentRef {
                        kind: cursor.kind.clone(),
                        id: episode.clone(),
                    };
                    let descriptors: Vec<PlayDescriptor> = self
                        .streams_listing(&content)
                        .await
                        .into_iter()
                        .map(|offer| offer.link)
                        .collect();
                    let mut state = self.lock();
                    if state.prefetch_generation != generation {
                        continue;
                    }
                    if let Some(prefetch) = state.prefetch.as_mut() {
                        prefetch.on_streams(&episode, Some(descriptors));
                    }
                }
                PrefetchStep::NeedLayout { candidate } => {
                    let layout = match self.ensure_ready(&candidate.torrent).await {
                        Ok(ready) => Some(ready.layout),
                        Err(_) => None,
                    };
                    let mut state = self.lock();
                    if state.prefetch_generation != generation {
                        continue;
                    }
                    if let Some(prefetch) = state.prefetch.as_mut() {
                        prefetch.on_layout(&candidate, layout.as_ref());
                    }
                }
                PrefetchStep::Try { candidate, parent } => {
                    match self
                        .try_prefetch_select(&candidate, &parent, generation)
                        .await
                    {
                        TryResult::Stale => {}
                        TryResult::Answered(ok) => {
                            let mut state = self.lock();
                            if state.prefetch_generation != generation {
                                continue;
                            }
                            if let Some(prefetch) = state.prefetch.as_mut() {
                                prefetch.on_selected(&candidate, ok);
                            }
                        }
                    }
                }
            }
        }
    }

    fn spawn_direct_producer(
        self: &Arc<Self>,
        mut handle: tokio::fs::File,
        range: RangeRequest,
        guard: ReadGuard,
        key: FileKey,
    ) -> PlayStream {
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        let (start, end) = range_bounds(&range);
        let inner = self.clone();
        self.spawn(async move {
            let outcome = async {
                handle.seek(SeekFrom::Start(start)).await?;
                let mut remaining = end - start + 1;
                let mut buffer = vec![0u8; CHUNK];
                while remaining > 0 {
                    if sender.is_closed() {
                        return Ok(());
                    }
                    if inner.closing() {
                        return Err(std::io::Error::other("shutting down"));
                    }
                    let take = CHUNK.min(remaining as usize);
                    let slice = &mut buffer[..take];
                    handle.read_exact(slice).await?;
                    if !inner
                        .send_chunk(&sender, Ok(axum::body::Bytes::copy_from_slice(slice)))
                        .await
                    {
                        return Ok(());
                    }
                    remaining -= take as u64;
                }
                Ok(())
            }
            .await;
            if let Err(error) = outcome {
                let _ = inner.send_chunk(&sender, Err(error)).await;
            }
            drop(guard);
            inner.touch_after_stream(key).await;
        });
        PlayStream::new(receiver, end - start + 1)
    }

    fn spawn_backend_producer(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: BackendRef,
        chosen: ChosenFile,
        path: PathBuf,
        range: RangeRequest,
        guard: ReadGuard,
    ) -> PlayStream {
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        let (start, end) = range_bounds(&range);
        let inner = self.clone();
        self.spawn(async move {
            inner
                .backend_producer(hash, reference, chosen, path, range, sender)
                .await;
            drop(guard);
        });
        PlayStream::new(receiver, end - start + 1)
    }

    async fn backend_producer(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: BackendRef,
        chosen: ChosenFile,
        path: PathBuf,
        range: RangeRequest,
        sender: ChunkSender,
    ) {
        let (start, end) = range_bounds(&range);
        let mut position = start;
        let mut file: Option<tokio::fs::File> = None;
        let mut piece_map: Option<PieceMap> = None;
        let mut backoff = MIN_BACKOFF;
        let mut last_status: Option<tokio::time::Instant> = None;
        while position <= end {
            if sender.is_closed() {
                return;
            }
            if self.closing() {
                let _ = self
                    .send_chunk(&sender, Err(std::io::Error::other("shutting down")))
                    .await;
                return;
            }
            let mut available = piece_map
                .as_ref()
                .map_or(0, |map| map.readable_from(position, end));
            if available == 0 {
                match self.backend.availability(&reference, &chosen).await {
                    Ok(Availability::Complete) => available = end - position + 1,
                    Ok(Availability::Pieces(map)) => {
                        available = map.readable_from(position, end);
                        piece_map = Some(map);
                    }
                    Ok(Availability::Opaque { done: true }) => available = end - position + 1,
                    Ok(Availability::Opaque { done: false }) => available = 0,
                    Err(BackendError::NotFound) => {
                        self.clear_ready(hash);
                        let _ = self
                            .send_chunk(&sender, Err(std::io::Error::other("torrent stopped")))
                            .await;
                        return;
                    }
                    Err(error) => {
                        let _ = self
                            .send_chunk(&sender, Err(std::io::Error::other(error.to_string())))
                            .await;
                        return;
                    }
                }
            }
            if available == 0 {
                let due = last_status.is_none_or(|at| at.elapsed() >= MAX_BACKOFF);
                if due {
                    last_status = Some(tokio::time::Instant::now());
                    if let Ok(statuses) = self.backend.status().await {
                        let current = statuses.iter().find(|status| status.hash == hash);
                        if current.is_none_or(|status| status.stopped) {
                            self.clear_ready(hash);
                            let _ = sender
                                .send(Err(std::io::Error::other("torrent stopped")))
                                .await;
                            return;
                        }
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = sender.closed() => return,
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
            backoff = MIN_BACKOFF;
            if file.is_none() {
                match self
                    .open_backend_file(hash, &reference, &chosen, path.clone(), &sender)
                    .await
                {
                    Ok(opened) => file = Some(opened),
                    Err(()) => return,
                }
            }
            let Some(handle) = file.as_mut() else {
                return;
            };
            let take = available.min(end - position + 1).min(CHUNK as u64);
            let mut buffer = vec![0u8; take as usize];
            let read = async {
                handle.seek(SeekFrom::Start(position)).await?;
                handle.read_exact(&mut buffer).await
            }
            .await;
            if let Err(error) = read {
                let _ = self.send_chunk(&sender, Err(error)).await;
                return;
            }
            if !self
                .send_chunk(&sender, Ok(axum::body::Bytes::from(buffer)))
                .await
            {
                return;
            }
            position += take;
        }
        self.mark_complete_if_backend_done(hash, &reference, &chosen)
            .await;
    }

    async fn open_backend_file(
        &self,
        hash: InfoHash,
        reference: &BackendRef,
        chosen: &ChosenFile,
        first: PathBuf,
        sender: &ChunkSender,
    ) -> Result<tokio::fs::File, ()> {
        let mut candidate = Some(first);
        let mut delay = MIN_BACKOFF;
        loop {
            if self.closing() || sender.is_closed() {
                return Err(());
            }
            let path = match candidate.take() {
                Some(path) => path,
                None => match self.backend.locate(reference, chosen).await {
                    Ok(Locator::LocalPath(found)) => found,
                    Ok(Locator::Http(_) | Locator::Redirect(_)) => {
                        let _ = self
                            .send_chunk(sender, Err(std::io::Error::other("unsupported locator")))
                            .await;
                        return Err(());
                    }
                    Err(BackendError::NotFound) => {
                        self.clear_ready(hash);
                        let _ = self
                            .send_chunk(sender, Err(std::io::Error::other("torrent stopped")))
                            .await;
                        return Err(());
                    }
                    Err(error) => {
                        let _ = self
                            .send_chunk(sender, Err(std::io::Error::other(error.to_string())))
                            .await;
                        return Err(());
                    }
                },
            };
            match open_contained(self.cache_dir(), hash, &path, None).await {
                Ok(Some(file)) => return Ok(file),
                Ok(None) => {
                    let _ = self
                        .send_chunk(sender, Err(std::io::Error::other("unsafe path")))
                        .await;
                    return Err(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    let _ = self.send_chunk(sender, Err(error)).await;
                    return Err(());
                }
            }
            if !{ self.lock().entries.contains_key(&hash) } {
                let _ = self
                    .send_chunk(sender, Err(std::io::Error::other("torrent stopped")))
                    .await;
                return Err(());
            }
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = sender.closed() => return Err(()),
            }
            delay = (delay * 2).min(FILE_OPEN_BACKOFF);
        }
    }

    async fn mark_complete_if_backend_done(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: &BackendRef,
        chosen: &ChosenFile,
    ) {
        let inner = self.clone();
        let reference = *reference;
        let chosen = chosen.clone();
        let _ = self
            .detached(async move { inner.mark_complete_locked(hash, &reference, &chosen).await })
            .await;
    }

    async fn mark_complete_locked(
        &self,
        hash: InfoHash,
        reference: &BackendRef,
        chosen: &ChosenFile,
    ) -> Result<(), ServiceError> {
        match self.backend.availability(reference, chosen).await {
            Ok(Availability::Complete) => {}
            Err(BackendError::NotFound) => {
                self.clear_ready(hash);
                return Ok(());
            }
            _ => return Ok(()),
        }
        let _mutation = self.mutation.lock().await;
        let already = {
            let state = self.lock();
            state
                .entries
                .get(&hash)
                .and_then(|entry| entry.file(chosen.idx))
                .is_some_and(|file| file.progress == FileProgress::Complete)
        };
        if already {
            return Ok(());
        }
        let key = FileKey {
            hash,
            idx: chosen.idx,
        };
        if let Err(error) = self
            .update_file(key, |file| file.progress = FileProgress::Complete)
            .await
        {
            tracing::warn!(%error, "mark complete");
            return Ok(());
        }
        drop(_mutation);
        self.wake_prefetch();
        Ok(())
    }
}

async fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        builder.mode(0o700);
    }
    builder.create(path).await
}

async fn wait_ensure(
    mut receiver: watch::Receiver<Option<EnsureOutcome>>,
) -> Result<Ready, ServiceError> {
    let outcome = loop {
        if let Some(outcome) = receiver.borrow_and_update().clone() {
            break outcome;
        }
        if receiver.changed().await.is_err() {
            return Err(ServiceError::Stopped);
        }
    };
    outcome.map_err(ServiceError::from)
}

async fn open_cached_file(
    cache_dir: &Path,
    hash: InfoHash,
    file: &CachedFile,
) -> Option<tokio::fs::File> {
    let absolute = cache_dir.join(hash.to_string()).join(file.path.as_path());
    match open_contained(cache_dir, hash, &absolute, Some(file.len.get())).await {
        Ok(Some(file)) => Some(file),
        _ => None,
    }
}

async fn open_contained(
    cache_dir: &Path,
    hash: InfoHash,
    path: &Path,
    expected_len: Option<u64>,
) -> std::io::Result<Option<tokio::fs::File>> {
    let root = cache_dir.join(hash.to_string());
    let real_cache = tokio::fs::canonicalize(cache_dir).await?;
    let real_root = tokio::fs::canonicalize(&root).await?;
    if real_root.parent() != Some(real_cache.as_path()) {
        return Ok(None);
    }
    let real_file = tokio::fs::canonicalize(path).await?;
    if !real_file.starts_with(&real_root) || real_file == real_root {
        return Ok(None);
    }
    let fd = match rustix::fs::open(
        &real_file,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(error) => return Err(std::io::Error::from_raw_os_error(error.raw_os_error())),
    };
    let std_file = std::fs::File::from(fd);
    let metadata = std_file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    if let Some(expected) = expected_len
        && metadata.len() != expected
    {
        return Ok(None);
    }
    Ok(Some(tokio::fs::File::from_std(std_file)))
}

async fn remove_cache_dir(cache_dir: &Path, hash: InfoHash) -> Result<(), ServiceError> {
    let directory = cache_dir.join(hash.to_string());
    match tokio::fs::symlink_metadata(&directory).await {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => return Err(ServiceError::UnsafePath),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ServiceError::Io(error)),
    }
    let Ok(real_cache) = tokio::fs::canonicalize(cache_dir).await else {
        return Ok(());
    };
    let Ok(real_dir) = tokio::fs::canonicalize(&directory).await else {
        return Ok(());
    };
    if real_dir.parent() != Some(real_cache.as_path()) {
        return Err(ServiceError::UnsafePath);
    }
    match tokio::fs::remove_dir_all(&real_dir).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            tracing::warn!(%error, "cache directory removal");
            Ok(())
        }
    }
}

impl From<BackendError> for EnsureFailure {
    fn from(value: BackendError) -> Self {
        Self::Backend(value)
    }
}

impl From<EnsureFailure> for ServiceError {
    fn from(value: EnsureFailure) -> Self {
        match value {
            EnsureFailure::Backend(error) => Self::from(error),
            EnsureFailure::MetadataTimeout => Self::MetadataTimeout,
            EnsureFailure::Io { kind, message } => Self::Io(std::io::Error::new(kind, message)),
        }
    }
}

pub struct PlayResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: PlayBody,
}

pub enum PlayBody {
    Empty,
    Stream(PlayStream),
}

impl PlayBody {
    pub fn into_axum(self) -> axum::body::Body {
        match self {
            Self::Empty => axum::body::Body::empty(),
            Self::Stream(stream) => axum::body::Body::new(stream),
        }
    }
}

pub struct PlayStream {
    rx: mpsc::Receiver<Chunk>,
    expected: u64,
    delivered: u64,
    failed: bool,
}

impl PlayStream {
    fn new(rx: mpsc::Receiver<Chunk>, expected: u64) -> Self {
        Self {
            rx,
            expected,
            delivered: 0,
            failed: false,
        }
    }
}

impl HttpBody for PlayStream {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(data))) => {
                this.delivered += data.len() as u64;
                Poll::Ready(Some(Ok(Frame::data(data))))
            }
            Poll::Ready(Some(Err(error))) => {
                this.failed = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) if !this.failed && this.delivered < this.expected => {
                this.failed = true;
                Poll::Ready(Some(Err(std::io::Error::other(
                    "stream ended before its declared length",
                ))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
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
