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
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;

use crate::config::Config;
use crate::domain::cache::{
    self, Action, AdmissionStep, CachedFile, DiskUsage, FileFailure, FileProgress, Intent, Live,
    PeerHints, Protected, RunState, TorrentEntry,
};
use crate::domain::prefetch::{self, CursorChange, PlaybackCursor, Prefetch, PrefetchStep};
use crate::domain::stremio::{
    self, CachedFileView, ContentRef, Episode, Offer, PlayDescriptor, PlayKey, SourceId,
    StremioType,
};
use crate::domain::torrent::{
    Availability, ChosenFile, FileChoice, FileIdx, FileKey, InfoHash, PieceMap, TorrentLayout,
    TorrentRef,
};
use crate::domain::{FileSnapshot, TorrentPhase, TorrentSnapshot};
use crate::infra::addons::Addons;
use crate::infra::backends::{
    BackendError, BackendRef, DownloadBackend, Locator, Metadata, TorrentSource,
};
use crate::infra::persistence::sqlite::{Store, StoreError};
use crate::infra::persistence::torrent_files::{CacheDirError, torrent_path, write_torrent_file};
use crate::stdx::encoding::encode_uri_component;
use crate::stdx::measure::{ByteLen, ByteSize, RangeRequest};
use crate::stdx::time::{OrphanDecision, Timestamp, orphan_decision};

mod maintenance;
mod state;
mod streaming;

use state::*;

pub use streaming::{PlayBody, PlayStream};

const CHUNK: usize = 256 * 1024;
const CHANNEL_CAPACITY: usize = 4;
const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(1);
const STOPPED_GRACE: Duration = Duration::from_secs(3);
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
    maintenance_running: AtomicBool,
    backend_down: AtomicBool,
    tasks: Mutex<JoinSet<()>>,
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
            encode_uri_component(filename)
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
    let current = state
        .entry(key.hash)
        .and_then(|entry| entry.file(key.idx))
        .map(|file| &file.intent);
    cache::promoted_intent(current, meaningful)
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

    pub fn backend(&self) -> &B {
        &self.inner.backend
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
            maintenance_running: AtomicBool::new(false),
            backend_down: AtomicBool::new(false),
            tasks: Mutex::new(JoinSet::new()),
        });
        for action in cache::on_startup(
            &entries,
            active_cursor.as_ref().map(|cursor| &cursor.episode),
        ) {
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
            if let Some(layout) = slot.and_then(|slot| slot.phase.layout().cloned()) {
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
        let stored = tokio::fs::read(torrent_path(self.config.state_dir(), hash))
            .await
            .ok();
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
            MIN_BACKOFF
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
            let wait = if from_magnet {
                let remaining = self
                    .config
                    .metadata_timeout()
                    .saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    delay
                } else {
                    delay.min(remaining)
                }
            } else {
                delay
            };
            tokio::time::sleep(wait).await;
            delay = (delay * 2).min(MAX_BACKOFF);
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
        if let Err(error) = write_torrent_file(self.config.state_dir(), hash, &bytes).await {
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
            slot.phase = if verifying {
                SlotPhase::Verifying(layout.clone())
            } else {
                SlotPhase::Ready(layout.clone())
            };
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
            file.intent = cache::promoted_intent(Some(&file.intent), !preserve_intent);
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
            let directory =
                crate::infra::persistence::torrent_files::remove_cache_dir(self.cache_dir(), hash)
                    .await
                    .map_err(|error| match error {
                        CacheDirError::UnsafePath => ServiceError::UnsafePath,
                        CacheDirError::Io(error) => ServiceError::Io(error),
                    });
            if mode == EvictMode::Manual {
                let _ = tokio::fs::remove_file(torrent_path(self.config.state_dir(), hash)).await;
            }
            {
                let mut state = self.lock();
                state.order.retain(|existing| *existing != hash);
                if let Some(slot) = state.slots.get_mut(&hash) {
                    slot.entry = None;
                    slot.phase = SlotPhase::Unknown;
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
                        slot.phase = SlotPhase::Unknown;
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
        let status_files: Vec<FileSnapshot> = statuses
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
        {
            let state = self.lock();
            if state.entry(hash).is_none() {
                return Err(ServiceError::NotFound);
            }
            if self.maintenance_running.load(Ordering::SeqCst)
                || state
                    .slot(hash)
                    .is_some_and(|slot| slot.eviction.is_some() || slot.ensure.is_some())
                || state.busy(hash)
            {
                return Err(ServiceError::EvictBusy);
            }
        }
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
        let entries: Vec<(TorrentEntry, TorrentPhase)> = {
            let state = self.lock();
            entries_snapshot(&state)
                .into_iter()
                .map(|entry| {
                    let phase = state
                        .slot(entry.hash())
                        .and_then(|slot| {
                            slot.phase
                                .phase()
                                .or_else(|| slot.ensure.is_some().then_some(TorrentPhase::Metadata))
                        })
                        .unwrap_or(TorrentPhase::Ready);
                    (entry, phase)
                })
                .collect()
        };
        let statuses = self.backend.status().await.unwrap_or_default();
        let mut items = Vec::new();
        for (entry, phase) in &entries {
            let hash = entry.hash();
            let backend_status = statuses.iter().find(|status| status.hash == hash);
            for file in entry.files() {
                let backend_file = backend_status.and_then(|status| {
                    status
                        .files
                        .iter()
                        .find(|candidate| candidate.key.idx == file.idx)
                });
                let view = cache::download_view(cache::DownloadInputs {
                    run: entry.run(),
                    progress: &file.progress,
                    len: file.len,
                    paused_downloaded: file.paused_downloaded,
                    phase: *phase,
                    backend: backend_status,
                    file: backend_file,
                });
                items.push(DownloadItem {
                    info_hash: hash,
                    paused: entry.run() == RunState::Paused,
                    filename: display_name(file),
                    status: view.status,
                    prefetch: matches!(file.intent, Intent::Prefetch { .. }),
                    bytes: file.len.get(),
                    downloaded: view.downloaded,
                    progress: view.progress,
                    peers: view.peers,
                    speed: view.speed,
                    path: self
                        .cache_dir()
                        .join(hash.to_string())
                        .join(file.path.as_path()),
                    error: view.error,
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

pub use crate::domain::cache::DownloadStatus;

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
