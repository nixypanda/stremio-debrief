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
    BackendError, BackendFileStatus, BackendRef, BackendTorrentStatus, DownloadBackend, Locator,
    Metadata, TorrentPhase, TorrentSource,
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

mod maintenance;
mod streaming;

pub use streaming::{PlayBody, PlayStream};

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

#[derive(Default)]
struct Slot {
    entry: Option<TorrentEntry>,
    readers: u32,
    pending: u32,
    live_access: Option<Timestamp>,
    direct_access: Option<Timestamp>,
    ensure: Option<Arc<Ensure>>,
    eviction: Option<Arc<Notify>>,
    layout: Option<TorrentLayout>,
    verifying: bool,
    files: HashMap<FileIdx, u32>,
}

impl Slot {
    fn tracked(&self) -> bool {
        self.entry.is_some()
            || self.ensure.is_some()
            || self.eviction.is_some()
            || self.readers > 0
            || self.pending > 0
    }

    fn access(&self) -> Option<Timestamp> {
        self.live_access.max(self.direct_access)
    }

    fn release_file(&mut self, idx: FileIdx) {
        if let Some(count) = self.files.get_mut(&idx) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.files.remove(&idx);
            }
        }
    }

    fn forget_ready(&mut self) {
        self.layout = None;
        self.verifying = false;
        self.live_access = None;
    }

    fn forget_access(&mut self) {
        self.live_access = None;
        self.direct_access = None;
    }

    fn is_empty(&self) -> bool {
        !self.tracked()
            && self.live_access.is_none()
            && self.direct_access.is_none()
            && self.layout.is_none()
            && !self.verifying
            && self.files.is_empty()
    }
}

#[derive(Default)]
struct LiveState {
    slots: HashMap<InfoHash, Slot>,
    order: Vec<InfoHash>,
    prefetch_generation: u64,
    prefetch: Option<Prefetch>,
}

impl LiveState {
    fn slot(&self, hash: InfoHash) -> Option<&Slot> {
        self.slots.get(&hash)
    }

    fn slot_mut(&mut self, hash: InfoHash) -> &mut Slot {
        self.slots.entry(hash).or_default()
    }

    fn entry(&self, hash: InfoHash) -> Option<&TorrentEntry> {
        self.slot(hash)?.entry.as_ref()
    }

    fn entries(&self) -> impl Iterator<Item = &TorrentEntry> {
        self.slots.values().filter_map(|slot| slot.entry.as_ref())
    }

    fn paused(&self, hash: InfoHash) -> bool {
        self.entry(hash)
            .is_some_and(|entry| entry.run() == RunState::Paused)
    }

    fn busy(&self, hash: InfoHash) -> bool {
        self.slot(hash)
            .is_some_and(|slot| slot.readers > 0 || slot.pending > 0)
    }

    fn tracked(&self, hash: InfoHash) -> bool {
        self.slot(hash).is_some_and(Slot::tracked)
    }

    fn access(&self, hash: InfoHash) -> Option<Timestamp> {
        self.slot(hash).and_then(Slot::access)
    }
}

struct Ensure {
    tx: watch::Sender<Option<EnsureOutcome>>,
    live: Arc<Mutex<LiveState>>,
    hash: InfoHash,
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
    fn new(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Arc<Self> {
        let (tx, _) = watch::channel::<Option<EnsureOutcome>>(None);
        Arc::new(Self { tx, live, hash })
    }

    fn subscribe(&self) -> watch::Receiver<Option<EnsureOutcome>> {
        self.tx.subscribe()
    }

    fn finish(&self, outcome: EnsureOutcome) {
        self.release();
        self.tx.send_replace(Some(outcome));
    }

    fn release(&self) {
        let mut state = lock(&self.live);
        if state
            .slot(self.hash)
            .and_then(|slot| slot.ensure.as_ref())
            .is_some_and(|current| std::ptr::eq(current.as_ref(), self))
        {
            state.slot_mut(self.hash).ensure = None;
        }
    }
}

impl Drop for Ensure {
    fn drop(&mut self) {
        self.release();
        if self.tx.borrow().is_none() {
            self.tx.send_replace(Some(Err(EnsureFailure::Backend(
                BackendError::Unavailable("ensure cancelled".to_string()),
            ))));
        }
    }
}

enum Lease {
    Read(FileIdx),
    Direct,
    Pending,
}

struct LeaseGuard {
    live: Arc<Mutex<LiveState>>,
    hash: InfoHash,
    lease: Lease,
}

impl LeaseGuard {
    fn read(live: Arc<Mutex<LiveState>>, key: FileKey) -> Self {
        {
            let mut state = lock(&live);
            let slot = state.slot_mut(key.hash);
            slot.readers += 1;
            *slot.files.entry(key.idx).or_insert(0) += 1;
        }
        Self {
            live,
            hash: key.hash,
            lease: Lease::Read(key.idx),
        }
    }

    fn direct_reserved(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self {
            live,
            hash,
            lease: Lease::Direct,
        }
    }

    fn pending_reserved(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self {
            live,
            hash,
            lease: Lease::Pending,
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let stamp = now();
        let mut state = lock(&self.live);
        let slot = state.slot_mut(self.hash);
        match self.lease {
            Lease::Read(idx) => {
                slot.readers = slot.readers.saturating_sub(1);
                slot.release_file(idx);
                slot.live_access = Some(stamp);
            }
            Lease::Direct => {
                slot.readers = slot.readers.saturating_sub(1);
                slot.direct_access = Some(stamp);
            }
            Lease::Pending => slot.pending = slot.pending.saturating_sub(1),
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
            if state
                .slot(hash)
                .is_some_and(|slot| slot.ensure.is_some() || slot.readers > 0 || slot.pending > 0)
            {
                return None;
            }
            let gate = Arc::new(Notify::new());
            state.slot_mut(hash).eviction = Some(gate.clone());
            gate
        };
        Some(Self { live, hash, gate })
    }
}

impl Drop for EvictionGate {
    fn drop(&mut self) {
        if let Some(slot) = lock(&self.live).slots.get_mut(&self.hash) {
            slot.eviction = None;
        }
        self.gate.notify_waiters();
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
    let mut entries = Vec::with_capacity(state.slots.len());
    for hash in &state.order {
        if seen.insert(*hash)
            && let Some(entry) = state.entry(*hash)
        {
            entries.push(entry.clone());
        }
    }
    let mut leftover: Vec<InfoHash> = state
        .entries()
        .map(TorrentEntry::hash)
        .filter(|hash| !seen.contains(hash))
        .collect();
    leftover.sort();
    entries.extend(
        leftover
            .into_iter()
            .filter_map(|hash| state.entry(hash).cloned()),
    );
    entries
}

fn live_snapshot(state: &LiveState) -> Live {
    let mut live = Live::default();
    for (hash, slot) in &state.slots {
        if slot.readers > 0 {
            live.readers.insert(*hash, slot.readers);
        }
        if slot.pending > 0 {
            live.pending.insert(*hash, slot.pending);
        }
        if let Some(stamp) = slot.live_access {
            live.live_access.insert(*hash, stamp);
        }
        if let Some(stamp) = slot.direct_access {
            live.direct_access.insert(*hash, stamp);
        }
        if slot.eviction.is_some() {
            live.evicting.insert(*hash);
        }
    }
    live
}

fn protect(state: &LiveState) -> Protected {
    match &state.prefetch {
        None => Protected::empty(),
        Some(prefetch) => Protected::from_cursor(prefetch.cursor(), prefetch.window()),
    }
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

fn intent_for(state: &LiveState, key: FileKey, meaningful: bool) -> Intent {
    if meaningful {
        return Intent::Playback;
    }
    state
        .entry(key.hash)
        .and_then(|entry| entry.file(key.idx))
        .map(|file| file.intent.clone())
        .unwrap_or(Intent::Playback)
}

fn put_entry(state: &mut LiveState, entry: TorrentEntry) {
    let hash = entry.hash();
    if !state.order.contains(&hash) {
        state.order.push(hash);
    }
    state.slot_mut(hash).entry = Some(entry);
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

    fn entries(&self) -> Vec<TorrentEntry> {
        entries_snapshot(&self.lock())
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

    async fn send_error(&self, sender: &ChunkSender, message: impl Into<String>) -> bool {
        self.send_chunk(sender, Err(std::io::Error::other(message.into())))
            .await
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
        let mut state = LiveState::default();
        for entry in &entries {
            put_entry(&mut state, entry.clone());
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
            state.entry(key.hash).and_then(|entry| {
                entry
                    .file(key.idx)
                    .map(|file| (entry.clone(), file.clone()))
            })
        }) else {
            return;
        };
        let outcome = self.ensure_ready(&torrent_ref(&entry, &file)).await;
        if matches!(outcome, Err(ServiceError::Stopped)) {
            return;
        }
        let _mutation = self.mutation.lock().await;
        let Some(current) = ({ self.lock().entry(key.hash).cloned() }) else {
            return;
        };
        if current.run() == RunState::Paused {
            return;
        }
        match outcome {
            Ok(ready) => {
                if current.file(key.idx).is_none() {
                    return;
                }
                if let Err(error) = self.backend.select(&ready.reference, &[key.idx]).await {
                    tracing::warn!(%error, "startup select");
                    return;
                }
                self.lock().slot_mut(key.hash).live_access = Some(now());
            }
            Err(error) => {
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
            let Some(entry) = state.entry(key.hash).cloned() else {
                return Ok(());
            };
            let Some(mut file) = entry.file(key.idx).cloned() else {
                return Ok(());
            };
            update(&mut file);
            let entry = entry.upsert_file(file);
            state.slot_mut(key.hash).entry = Some(entry.clone());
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
        let entries = self.entries();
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
        let hash = torrent.hash;
        let (receiver, fresh) = {
            let mut state = self.lock();
            let slot = state.slot(hash);
            if slot.is_some_and(|slot| slot.eviction.is_some()) {
                return Err(ServiceError::EvictBusy);
            }
            if state.paused(hash) {
                return Err(ServiceError::Paused);
            }
            if let Some(layout) = slot.and_then(|slot| slot.layout.clone()) {
                return Ok(Ready {
                    reference: BackendRef::new(hash),
                    layout,
                });
            }
            match slot.and_then(|slot| slot.ensure.clone()) {
                Some(cell) => (cell.subscribe(), None),
                None => {
                    let cell = Ensure::new(self.live.clone(), hash);
                    let receiver = cell.subscribe();
                    state.slot_mut(hash).ensure = Some(cell.clone());
                    (receiver, Some(cell))
                }
            }
        };
        if let Some(cell) = fresh {
            let inner = self.clone();
            let torrent = torrent.clone();
            self.spawn(async move { inner.run_ensure(torrent, cell).await });
        }
        wait_ensure(receiver).await
    }

    async fn run_ensure(self: Arc<Self>, torrent: TorrentRef, cell: Arc<Ensure>) {
        let outcome = self.do_ensure(&torrent).await;
        cell.finish(outcome);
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
            state.slot_mut(hash).live_access = Some(now());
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
            let slot = state.slot_mut(hash);
            slot.layout = Some(layout.clone());
            slot.verifying = verifying;
        }
        Ok(Ready { reference, layout })
    }

    fn clear_ready(&self, hash: InfoHash) {
        if let Some(slot) = self.lock().slots.get_mut(&hash) {
            slot.forget_ready();
        }
    }

    async fn cleanup(&self, hash: InfoHash, removed: bool) {
        self.clear_ready(hash);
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

    async fn ranged(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
        range: Option<&str>,
        method: &Method,
        len: ByteLen,
    ) -> Result<(RangeRequest, bool), ServiceError> {
        let range = RangeRequest::parse(range, len)
            .map_err(|_| ServiceError::InvalidRange { len: len.get() })?;
        let meaningful = *method == Method::GET && prefetch::meaningful(&range, len);
        if meaningful {
            self.record_playback(descriptor).await?;
        }
        Ok((range, meaningful))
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
            if state.slot(hash).is_some_and(|slot| slot.eviction.is_some()) {
                return Err(ServiceError::EvictBusy);
            }
            if state.paused(hash) {
                return Err(ServiceError::Paused);
            }
            state.slot_mut(hash).pending += 1;
            LeaseGuard::pending_reserved(self.live.clone(), hash)
        };
        let ready = self.ensure_ready(&descriptor.torrent).await?;
        let chosen = ready
            .layout
            .choose(&descriptor.torrent.choice)
            .map_err(|_| ServiceError::MissingVideo)?;
        let (parsed, meaningful) = self.ranged(descriptor, range, method, chosen.len()).await?;
        let guard = if *method == Method::GET {
            let key = FileKey {
                hash,
                idx: chosen.idx,
            };
            let intent = intent_for(&self.lock(), key, meaningful);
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
        if meaningful {
            self.wake_prefetch();
        }
        drop(pending);
        let filename = chosen
            .path
            .as_path()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("video");
        let status = range_status(&parsed);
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
                match state.slot(hash).and_then(|slot| slot.eviction.clone()) {
                    Some(gate) => (Some(gate), None),
                    None => {
                        let matches: Vec<CachedFile> = state
                            .entry(hash)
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
                        let slot = state.slot_mut(hash);
                        slot.readers += 1;
                        slot.direct_access = Some(now());
                        (None, matches.into_iter().next())
                    }
                }
            };
            if let Some(gate) = gate {
                let notified = gate.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let current = {
                    self.lock()
                        .slot(hash)
                        .and_then(|slot| slot.eviction.clone())
                };
                if !current.is_some_and(|current| Arc::ptr_eq(&current, &gate)) {
                    continue;
                }
                notified.await;
                continue;
            }
            let file = reserved.expect("a claim without a gate reserves a file");
            let guard = LeaseGuard::direct_reserved(self.live.clone(), hash);
            match streaming::open_cached_file(self.cache_dir(), hash, &file).await {
                Some(handle) => break (file, guard, handle),
                None => {
                    drop(guard);
                    return Ok(None);
                }
            }
        };
        let key = FileKey {
            hash,
            idx: file.idx,
        };
        let (parsed, meaningful) = self.ranged(descriptor, range, method, file.len).await?;
        if *method == Method::GET {
            self.touch_file(key, !meaningful).await?;
            if meaningful {
                self.wake_prefetch();
            }
        }
        let status = range_status(&parsed);
        let headers = play_headers(&display_name(&file), file.media.as_str(), file.len, parsed);
        let body = if *method == Method::GET {
            PlayBody::Stream(self.spawn_direct_producer(handle, parsed, guard, key))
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
    ) -> Result<LeaseGuard, ServiceError> {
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
                            .entry(key.hash)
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
    ) -> Result<LeaseGuard, ServiceError> {
        let hash = descriptor.torrent.hash;
        let key = FileKey {
            hash,
            idx: chosen.idx,
        };
        {
            let state = self.lock();
            if state.slot(hash).is_some_and(|slot| slot.eviction.is_some()) {
                return Err(ServiceError::EvictBusy);
            }
            if state.paused(hash) {
                return Err(ServiceError::Paused);
            }
        }
        let backend_done = {
            let state = self.lock();
            state
                .entry(hash)
                .and_then(|entry| entry.file(key.idx))
                .is_some_and(|file| file.progress == FileProgress::Complete)
        };
        let mut usage = DiskUsage {
            free: self.free_space()?,
        };
        let mut excluded = HashSet::new();
        loop {
            let plan = {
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
            usage = DiskUsage {
                free: self.free_space()?,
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
            let mut entry = state
                .entry(hash)
                .cloned()
                .unwrap_or_else(|| TorrentEntry::new(hash, peer_hints(descriptor), file.clone()));
            entry = entry.upsert_file(file);
            put_entry(&mut state, entry.clone());
            state.slot_mut(hash).live_access = Some(now());
            entry
        };
        self.store.save_torrent(&entry).await?;
        Ok(LeaseGuard::read(self.live.clone(), key))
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
                state.order.retain(|existing| *existing != hash);
                if let Some(slot) = state.slots.get_mut(&hash) {
                    slot.entry = None;
                    slot.layout = None;
                    slot.verifying = false;
                    slot.live_access = None;
                    slot.direct_access = None;
                    slot.files.clear();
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
        let entry = self
            .lock()
            .entry(key.hash)
            .cloned()
            .ok_or(ServiceError::NotFound)?;
        entry.file(key.idx).ok_or(ServiceError::NotFound)?;
        if self
            .lock()
            .slot(key.hash)
            .is_some_and(|slot| slot.files.get(&key.idx).copied().unwrap_or(0) > 0)
        {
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
            match &kept {
                Some(entry) => {
                    if let Some(slot) = state.slots.get_mut(&key.hash) {
                        slot.files.remove(&key.idx);
                        slot.entry = Some(entry.clone());
                    }
                }
                None => {
                    state.order.retain(|hash| *hash != key.hash);
                    if let Some(slot) = state.slots.get_mut(&key.hash) {
                        slot.entry = None;
                        slot.layout = None;
                        slot.verifying = false;
                        slot.live_access = None;
                        slot.direct_access = None;
                        slot.files.remove(&key.idx);
                    }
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
        let entry = { self.lock().entry(hash).cloned() }.ok_or(ServiceError::NotFound)?;
        if self.lock().busy(hash) {
            return Err(ServiceError::Busy);
        }
        let statuses = self.backend.status().await.unwrap_or_default();
        let status_files: Vec<BackendFileStatus> = statuses
            .into_iter()
            .find(|status| status.hash == hash)
            .map(|status| status.files)
            .unwrap_or_default();
        let reference = BackendRef::new(hash);
        match self.backend.stop(&reference).await {
            Ok(()) | Err(BackendError::NotFound) => {}
            Err(error) => return Err(ServiceError::from(error)),
        }
        let mut entry = entry;
        let files: Vec<CachedFile> = entry.files().cloned().collect();
        for file in files {
            let status = status_files
                .iter()
                .find(|status| status.key.idx == file.idx);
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
        self.lock().slot_mut(hash).entry = Some(entry.clone());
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
            let entry = { self.lock().entry(hash).cloned() }.ok_or(ServiceError::NotFound)?;
            let entry = entry.resume();
            self.lock().slot_mut(hash).entry = Some(entry.clone());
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
            let entry = state.entry(hash).ok_or(ServiceError::NotFound)?;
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
            let current = { self.lock().entry(hash).cloned() }.ok_or(ServiceError::Stopped)?;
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
            self.lock().slot_mut(hash).live_access = Some(now());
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
        self.lock().entry(hash).ok_or(ServiceError::NotFound)?;
        match self.evict_locked(hash, EvictMode::Manual).await? {
            EvictionResult::Evicted => Ok(()),
            EvictionResult::Skipped => Err(ServiceError::EvictBusy),
        }
    }

    async fn downloads(&self) -> Vec<DownloadItem> {
        let entries: Vec<(TorrentEntry, DownloadStatus)> = {
            let state = self.lock();
            entries_snapshot(&state)
                .into_iter()
                .map(|entry| {
                    let slot = state.slot(entry.hash());
                    let phase = if slot.is_some_and(|slot| slot.verifying) {
                        DownloadStatus::Verifying
                    } else if slot
                        .is_some_and(|slot| slot.ensure.is_some() && slot.layout.is_none())
                    {
                        DownloadStatus::Metadata
                    } else {
                        DownloadStatus::Downloading
                    };
                    (entry, phase)
                })
                .collect()
        };
        let statuses = self.backend.status().await.unwrap_or_default();
        let mut items = Vec::new();
        for (entry, phase) in &entries {
            let hash = entry.hash();
            let backend_status = statuses.iter().find(|status| status.hash == hash);
            let is_paused = entry.run() == RunState::Paused;
            for file in entry.files() {
                let backend_file = backend_status.and_then(|status| {
                    status
                        .files
                        .iter()
                        .find(|candidate| candidate.key.idx == file.idx)
                });
                let done = backend_file.is_some_and(|candidate| candidate.done);
                let complete = file.progress == FileProgress::Complete;
                let download_status = if is_paused {
                    DownloadStatus::Paused
                } else if complete {
                    DownloadStatus::Complete
                } else if matches!(phase, DownloadStatus::Metadata | DownloadStatus::Verifying) {
                    *phase
                } else if done {
                    DownloadStatus::Complete
                } else if matches!(file.progress, FileProgress::Failed(_)) {
                    DownloadStatus::Error
                } else {
                    DownloadStatus::Downloading
                };
                let downloaded = if is_paused && !complete {
                    file.paused_downloaded.get()
                } else if done || complete {
                    file.len.get()
                } else {
                    backend_file.map_or(0, |candidate| candidate.downloaded)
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
                        backend_status.map_or(0, |status| status.peers)
                    },
                    speed: if is_paused {
                        0
                    } else {
                        backend_status.map_or(0, |status| status.speed)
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
    let outcome = receiver
        .wait_for(|outcome| outcome.is_some())
        .await
        .map_err(|_| ServiceError::Stopped)?
        .clone()
        .expect("wait_for returned a present outcome");
    outcome.map_err(ServiceError::from)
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
