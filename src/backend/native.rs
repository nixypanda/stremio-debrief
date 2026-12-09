use std::collections::{HashMap, HashSet};
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use librqbit::api::TorrentIdOrHash;
use librqbit::dht::DhtPersistenceConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, DhtSessionConfig,
    ListenerOptions, ManagedTorrent, PeerConnectionOptions, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStats, TorrentStatsState,
};
use librqbit_core::hash_id::Id20;
use tokio::io::AsyncSeekExt;

use crate::backend::{
    BackendError, BackendFileStatus, BackendRef, BackendStream, BackendTorrentStatus, Capabilities,
    DownloadBackend, Locator, Metadata, TorrentPhase, TorrentSource, remove_cache_dir,
};
use crate::core::torrent::{
    Availability, ChosenFile, FileIdx, FileKey, InfoHash, RelPath, TorrentLayout, TorrentRef,
    parse_torrent_file,
};

#[derive(Clone, Debug)]
pub struct NativeOptions {
    pub listen: SocketAddr,
    pub dht: bool,
    pub upnp: bool,
    pub max_streams: NonZeroUsize,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
}

pub enum Resolving {
    Pending {
        generation: u64,
        handle: tokio::task::JoinHandle<()>,
    },
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewState {
    Initializing,
    Live,
    Paused,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentView {
    pub state: ViewState,
    pub file_progress: Vec<u64>,
    pub only_files: Option<Vec<usize>>,
    pub peers: u32,
    pub speed_bytes_per_sec: u64,
}

pub fn view_of(stats: &TorrentStats, only_files: Option<Vec<usize>>) -> TorrentView {
    let state = match &stats.state {
        TorrentStatsState::Initializing { .. } => ViewState::Initializing,
        TorrentStatsState::Live => ViewState::Live,
        TorrentStatsState::Paused => ViewState::Paused,
        TorrentStatsState::Error => ViewState::Error,
    };
    let peers = stats
        .live
        .as_ref()
        .map_or(0, |live| live.snapshot.peer_stats.live);
    let speed_bytes_per_sec = stats
        .live
        .as_ref()
        .map_or(0, |live| live.download_speed.as_bytes());
    TorrentView {
        state,
        file_progress: stats.file_progress.clone(),
        only_files,
        peers,
        speed_bytes_per_sec,
    }
}

pub fn folder_for(cache_dir: &Path, hash: InfoHash, layout: &TorrentLayout) -> PathBuf {
    let base = cache_dir.join(hash.to_string());
    let Some(first) = layout.file(FileIdx::new(0)) else {
        return base;
    };
    let mut components = first.path.as_path().components();
    let Some(root) = components.next() else {
        return base;
    };
    if components.next().is_none() {
        return base;
    }
    base.join(root.as_os_str())
}

pub fn status_of(
    hash: InfoHash,
    layout: &TorrentLayout,
    view: &TorrentView,
) -> BackendTorrentStatus {
    let phase = match view.state {
        ViewState::Initializing => TorrentPhase::Verifying,
        _ => TorrentPhase::Ready,
    };
    let stopped = matches!(view.state, ViewState::Paused | ViewState::Error);
    let mut files = Vec::new();
    let mut index = 0u32;
    while let Some(span) = layout.file(FileIdx::new(index)) {
        let downloaded = view
            .file_progress
            .get(span.idx.get() as usize)
            .copied()
            .unwrap_or(0);
        let selected = match &view.only_files {
            None => true,
            Some(only_files) => only_files.contains(&(span.idx.get() as usize)),
        };
        files.push(BackendFileStatus {
            key: FileKey {
                hash,
                idx: span.idx,
            },
            done: downloaded == span.len,
            selected,
            downloaded,
        });
        let Some(next) = index.checked_add(1) else {
            break;
        };
        index = next;
    }
    BackendTorrentStatus {
        hash,
        peers: view.peers,
        speed: view.speed_bytes_per_sec,
        stopped,
        phase,
        files,
    }
}

pub fn resolving_status(hash: InfoHash) -> BackendTorrentStatus {
    BackendTorrentStatus {
        hash,
        peers: 0,
        speed: 0,
        stopped: false,
        phase: TorrentPhase::Metadata,
        files: Vec::new(),
    }
}

const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct NativeBackend {
    session: Arc<Session>,
    cache_dir: PathBuf,
    resolving: Arc<Mutex<HashMap<InfoHash, Resolving>>>,
    next_generation: std::sync::atomic::AtomicU64,
}

enum ResolvingState {
    Absent,
    Pending,
    Failed(String),
}

fn id20_of(hash: InfoHash) -> Id20 {
    Id20::new(*hash.as_bytes())
}

fn hash_of(id: Id20) -> InfoHash {
    InfoHash::from_str(&id.as_string()).expect("an Id20 hex string parses as an info hash")
}

fn id_or_hash(hash: InfoHash) -> TorrentIdOrHash {
    TorrentIdOrHash::Hash(id20_of(hash))
}

fn unavailable(error: impl std::fmt::Display) -> BackendError {
    BackendError::Unavailable(format!("{error:#}"))
}

fn lock_resolving(
    resolving: &Mutex<HashMap<InfoHash, Resolving>>,
) -> std::sync::MutexGuard<'_, HashMap<InfoHash, Resolving>> {
    match resolving.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn parse_layout(hash: InfoHash, bytes: &[u8]) -> Result<TorrentLayout, BackendError> {
    let info = parse_torrent_file(bytes).map_err(|_| BackendError::UnsafePath)?;
    if info.hash != hash {
        return Err(BackendError::Unavailable("torrent hash mismatch".into()));
    }
    Ok(info.layout)
}

fn validate_name(name: &str) -> Result<(), BackendError> {
    let path = RelPath::parse(name).map_err(|_| BackendError::UnsafePath)?;
    if path.as_path().components().count() != 1 {
        return Err(BackendError::UnsafePath);
    }
    Ok(())
}

fn file_count(layout: &TorrentLayout) -> usize {
    let mut count = 0usize;
    let mut index = 0u32;
    while layout.file(FileIdx::new(index)).is_some() {
        count += 1;
        let Some(next) = index.checked_add(1) else {
            break;
        };
        index = next;
    }
    count
}

fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn magnet_uri(t: &TorrentRef) -> String {
    let mut uri = format!("magnet:?xt=urn:btih:{}", t.hash);
    for tracker in &t.trackers {
        uri.push_str("&tr=");
        uri.push_str(&encode_component(tracker.url().as_str()));
    }
    for seed in &t.web_seeds {
        uri.push_str("&ws=");
        uri.push_str(&encode_component(seed.url().as_str()));
    }
    if let Some(name) = &t.filename_hint {
        uri.push_str("&dn=");
        uri.push_str(&encode_component(name));
    }
    uri
}

async fn add_torrent_bytes(
    session: &Arc<Session>,
    cache_dir: &Path,
    t: &TorrentRef,
    bytes: Vec<u8>,
    initial_peers: Option<Vec<SocketAddr>>,
) -> Result<(), BackendError> {
    let info =
        parse_torrent_file(&bytes).map_err(|error| BackendError::Unavailable(error.to_string()))?;
    if info.hash != t.hash {
        return Err(BackendError::Unavailable("torrent hash mismatch".into()));
    }
    validate_name(&info.name)?;
    if !t.web_seeds.is_empty() || !info.web_seeds.is_empty() {
        tracing::debug!(hash = %t.hash, "ignoring web seeds");
    }
    let folder = folder_for(cache_dir, t.hash, &info.layout);
    let folder = folder
        .to_str()
        .ok_or_else(|| BackendError::Unavailable("cache path is not utf-8".into()))?
        .to_string();
    let trackers = t
        .trackers
        .iter()
        .map(|tracker| tracker.url().to_string())
        .collect::<Vec<_>>();
    let response = session
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions {
                paused: true,
                only_files: Some(vec![]),
                overwrite: true,
                output_folder: Some(folder),
                trackers: Some(trackers),
                initial_peers,
                ..Default::default()
            }),
        )
        .await;
    match response {
        Ok(AddTorrentResponse::Added(..)) | Ok(AddTorrentResponse::AlreadyManaged(..)) => Ok(()),
        Ok(AddTorrentResponse::ListOnly(_)) => Err(BackendError::Unavailable(
            "unexpected list-only response".into(),
        )),
        Err(error) => {
            let message = format!("{error:#}");
            let lower = message.to_ascii_lowercase();
            if lower.contains("already managed") || lower.contains("already exists") {
                Ok(())
            } else {
                Err(BackendError::Unavailable(message))
            }
        }
    }
}

async fn resolve_and_add(
    session: &Arc<Session>,
    cache_dir: &Path,
    t: &TorrentRef,
) -> Result<(), BackendError> {
    let response = session
        .add_torrent(
            AddTorrent::from_url(magnet_uri(t)),
            Some(AddTorrentOptions {
                list_only: true,
                trackers: Some(
                    t.trackers
                        .iter()
                        .map(|tracker| tracker.url().to_string())
                        .collect(),
                ),
                ..Default::default()
            }),
        )
        .await
        .map_err(unavailable)?;
    let (bytes, seen_peers) = match response {
        AddTorrentResponse::ListOnly(list) => (list.torrent_bytes.to_vec(), list.seen_peers),
        AddTorrentResponse::Added(..) | AddTorrentResponse::AlreadyManaged(..) => return Ok(()),
    };
    add_torrent_bytes(session, cache_dir, t, bytes, Some(seen_peers)).await
}

async fn run_resolution(
    session: Arc<Session>,
    cache_dir: PathBuf,
    resolving: Arc<Mutex<HashMap<InfoHash, Resolving>>>,
    t: TorrentRef,
    generation: u64,
) {
    let outcome = resolve_and_add(&session, &cache_dir, &t).await;
    let mut map = lock_resolving(&resolving);
    let current = matches!(
        map.get(&t.hash),
        Some(Resolving::Pending {
            generation: current,
            ..
        }) if *current == generation
    );
    if current {
        match outcome {
            Ok(()) => {
                map.remove(&t.hash);
            }
            Err(error) => {
                map.insert(t.hash, Resolving::Failed(error.to_string()));
            }
        }
    }
}

async fn wait_initialized(handle: &Arc<ManagedTorrent>) -> Result<(), BackendError> {
    match tokio::time::timeout(WAIT_TIMEOUT, handle.wait_until_initialized()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(unavailable(error)),
        Err(_) => Err(BackendError::Unavailable(
            "torrent initialization timed out".into(),
        )),
    }
}

impl NativeBackend {
    pub async fn start(opts: NativeOptions) -> Result<Self, BackendError> {
        let rqbit_dir = opts.state_dir.join("rqbit");
        tokio::fs::create_dir_all(&rqbit_dir)
            .await
            .map_err(unavailable)?;
        let cache_dir_text = opts.cache_dir.display().to_string();
        let marker = rqbit_dir.join("cache_dir");
        match tokio::fs::read_to_string(&marker).await {
            Ok(existing) => {
                let existing = existing.trim();
                if existing != cache_dir_text {
                    return Err(BackendError::Unavailable(format!(
                        "cacheDir changed from {existing} to {cache_dir_text}; move {} away (torrents will be re-added) or restore the old cacheDir",
                        rqbit_dir.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(unavailable(error)),
        }
        tokio::fs::write(&marker, &cache_dir_text)
            .await
            .map_err(unavailable)?;
        tokio::fs::create_dir_all(&opts.cache_dir)
            .await
            .map_err(unavailable)?;
        let dht = if opts.dht {
            Some(DhtSessionConfig {
                bootstrap_addrs: None,
                port: Some(opts.listen.port()),
                persistence: Some(DhtPersistenceConfig {
                    config_filename: Some(rqbit_dir.join("dht.json")),
                    ..Default::default()
                }),
            })
        } else {
            None
        };
        let announce_port = (opts.listen.port() != 0).then_some(opts.listen.port());
        let session = Session::new_with_opts(
            opts.cache_dir.clone(),
            SessionOptions {
                dht,
                disable_trackers: false,
                fastresume: true,
                persistence: Some(SessionPersistenceConfig::Json {
                    folder: Some(rqbit_dir),
                }),
                listen: Some(ListenerOptions {
                    listen_addr: opts.listen,
                    enable_upnp_port_forwarding: opts.upnp,
                    announce_port,
                    ipv4_only: opts.listen.is_ipv4(),
                    ..Default::default()
                }),
                disable_local_service_discovery: true,
                ipv4_only: opts.listen.is_ipv4(),
                runtime_worker_threads: Some(opts.max_streams.get().saturating_add(8)),
                connect: Some(ConnectionOptions {
                    peer_opts: Some(PeerConnectionOptions {
                        max_request_window: Some(32),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                client_name_and_version: Some(format!(
                    "stremio-debrief {}",
                    env!("CARGO_PKG_VERSION")
                )),
                ..Default::default()
            },
        )
        .await
        .map_err(unavailable)?;
        Ok(Self {
            session,
            cache_dir: opts.cache_dir,
            resolving: Arc::new(Mutex::new(HashMap::new())),
            next_generation: std::sync::atomic::AtomicU64::new(1),
        })
    }

    pub async fn shutdown(&self) {
        {
            let mut map = lock_resolving(&self.resolving);
            for (_, entry) in map.drain() {
                if let Resolving::Pending { handle, .. } = entry {
                    handle.abort();
                }
            }
        }
        self.session.stop().await;
    }

    fn managed(&self, hash: InfoHash) -> Option<Arc<ManagedTorrent>> {
        self.session.get(id_or_hash(hash))
    }

    fn resolving_state(&self, hash: InfoHash) -> ResolvingState {
        let map = lock_resolving(&self.resolving);
        match map.get(&hash) {
            Some(Resolving::Pending { handle, .. }) if handle.is_finished() => {
                ResolvingState::Failed("metadata resolution failed".into())
            }
            Some(Resolving::Pending { .. }) => ResolvingState::Pending,
            Some(Resolving::Failed(message)) => ResolvingState::Failed(message.clone()),
            None => ResolvingState::Absent,
        }
    }

    fn ensure_magnet(&self, t: &TorrentRef) {
        let mut map = lock_resolving(&self.resolving);
        match map.get(&t.hash) {
            Some(Resolving::Pending { handle, .. }) if !handle.is_finished() => return,
            Some(Resolving::Pending { .. }) | Some(Resolving::Failed(_)) => {
                map.remove(&t.hash);
            }
            None => {}
        }
        let generation = self
            .next_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let session = self.session.clone();
        let cache_dir = self.cache_dir.clone();
        let resolving = self.resolving.clone();
        let torrent = t.clone();
        let handle = tokio::spawn(run_resolution(
            session, cache_dir, resolving, torrent, generation,
        ));
        map.insert(t.hash, Resolving::Pending { generation, handle });
    }

    async fn update_selection(
        &self,
        hash: InfoHash,
        handle: &Arc<ManagedTorrent>,
        files: &[FileIdx],
        widen: bool,
    ) -> Result<(), BackendError> {
        let requested: HashSet<usize> = files.iter().map(|file| file.get() as usize).collect();
        let next: HashSet<usize> = match handle.only_files() {
            Some(current) if widen => current
                .into_iter()
                .chain(requested.iter().copied())
                .collect(),
            Some(current) => current
                .into_iter()
                .filter(|idx| !requested.contains(idx))
                .collect(),
            None if widen => return Ok(()),
            None => {
                let bytes = handle
                    .with_metadata(|metadata| metadata.torrent_bytes.clone())
                    .map_err(unavailable)?;
                let layout = parse_layout(hash, &bytes)?;
                (0..file_count(&layout))
                    .filter(|idx| !requested.contains(idx))
                    .collect()
            }
        };
        self.session
            .update_only_files(handle, &next)
            .await
            .map_err(unavailable)
    }
}

impl DownloadBackend for NativeBackend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            piece_map: false,
            local_files: true,
            sequential: true,
        }
    }

    async fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> Result<BackendRef, BackendError> {
        let hash = t.hash;
        if self.managed(hash).is_some() {
            return Ok(BackendRef::new(hash));
        }
        match src {
            TorrentSource::File(bytes) => {
                add_torrent_bytes(&self.session, &self.cache_dir, t, bytes, None).await?;
            }
            TorrentSource::Magnet => {
                self.ensure_magnet(t);
            }
        }
        Ok(BackendRef::new(hash))
    }

    async fn metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        let hash = r.hash();
        if let Some(handle) = self.managed(hash) {
            let bytes = handle
                .with_metadata(|metadata| metadata.torrent_bytes.clone())
                .map_err(unavailable)?;
            return parse_layout(hash, &bytes).map(Metadata::Ready);
        }
        match self.resolving_state(hash) {
            ResolvingState::Pending => Ok(Metadata::Pending),
            ResolvingState::Failed(message) => Err(BackendError::Unavailable(message)),
            ResolvingState::Absent => Err(BackendError::NotFound),
        }
    }

    async fn export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        let hash = r.hash();
        if let Some(handle) = self.managed(hash) {
            let bytes = handle
                .with_metadata(|metadata| metadata.torrent_bytes.clone())
                .map_err(unavailable)?;
            return Ok(bytes.to_vec());
        }
        match self.resolving_state(hash) {
            ResolvingState::Pending => Err(BackendError::Unavailable("metadata pending".into())),
            ResolvingState::Failed(message) => Err(BackendError::Unavailable(message)),
            ResolvingState::Absent => Err(BackendError::NotFound),
        }
    }

    async fn select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        let hash = r.hash();
        let Some(handle) = self.managed(hash) else {
            return Err(BackendError::NotFound);
        };
        wait_initialized(&handle).await?;
        self.update_selection(hash, &handle, files, true).await?;
        if handle.is_paused() {
            match self.session.unpause(&handle).await {
                Ok(()) => {}
                Err(error) => {
                    if handle.is_paused() {
                        return Err(unavailable(error));
                    }
                }
            }
        }
        Ok(())
    }

    async fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        let hash = r.hash();
        let Some(handle) = self.managed(hash) else {
            return Err(BackendError::NotFound);
        };
        wait_initialized(&handle).await?;
        self.update_selection(hash, &handle, files, false).await
    }

    async fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        let hash = r.hash();
        let Some(handle) = self.managed(hash) else {
            return Err(BackendError::NotFound);
        };
        let progress = handle
            .stats()
            .file_progress
            .get(f.idx.get() as usize)
            .copied()
            .unwrap_or(0);
        if progress == f.len().get() {
            Ok(Availability::Complete)
        } else {
            Ok(Availability::Opaque { done: false })
        }
    }

    async fn locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        Ok(Locator::LocalPath(
            self.cache_dir
                .join(r.hash().to_string())
                .join(f.path.as_path()),
        ))
    }

    async fn open_stream(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
        start: u64,
    ) -> Result<Option<BackendStream>, BackendError> {
        let hash = r.hash();
        let Some(handle) = self.managed(hash) else {
            return match self.resolving_state(hash) {
                ResolvingState::Pending => {
                    Err(BackendError::Unavailable("metadata pending".into()))
                }
                ResolvingState::Failed(message) => Err(BackendError::Unavailable(message)),
                ResolvingState::Absent => Err(BackendError::NotFound),
            };
        };
        let mut stream =
            match tokio::time::timeout(WAIT_TIMEOUT, handle.clone().stream(f.idx.get() as usize))
                .await
            {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => return Err(unavailable(error)),
                Err(_) => {
                    return Err(BackendError::Unavailable("stream timed out".into()));
                }
            };
        stream
            .seek(SeekFrom::Start(start))
            .await
            .map_err(unavailable)?;
        Ok(Some(Box::pin(stream)))
    }

    async fn status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        let handles: Vec<Arc<ManagedTorrent>> = self.session.with_torrents(|torrents| {
            torrents
                .map(|(_, handle)| handle.clone())
                .collect::<Vec<_>>()
        });
        let mut statuses = Vec::with_capacity(handles.len());
        for handle in &handles {
            let hash = hash_of(handle.info_hash());
            let bytes = match handle.with_metadata(|metadata| metadata.torrent_bytes.clone()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::warn!(hash = %hash, error = %error, "skipping torrent without metadata");
                    continue;
                }
            };
            let layout = match parse_torrent_file(&bytes) {
                Ok(info) => info.layout,
                Err(error) => {
                    tracing::warn!(hash = %hash, error = %error, "skipping torrent with unparsable metadata");
                    continue;
                }
            };
            let view = view_of(&handle.stats(), handle.only_files());
            statuses.push(status_of(hash, &layout, &view));
        }
        let known: HashSet<InfoHash> = statuses.iter().map(|status| status.hash).collect();
        {
            let map = lock_resolving(&self.resolving);
            for (hash, entry) in map.iter() {
                if matches!(entry, Resolving::Pending { .. }) && !known.contains(hash) {
                    statuses.push(resolving_status(*hash));
                }
            }
        }
        Ok(statuses)
    }

    async fn stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let hash = r.hash();
        let Some(handle) = self.managed(hash) else {
            return Err(BackendError::NotFound);
        };
        let in_error = matches!(handle.stats().state, TorrentStatsState::Error);
        if handle.is_paused() || in_error {
            return Ok(());
        }
        match self.session.pause(&handle).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let in_error = matches!(handle.stats().state, TorrentStatsState::Error);
                if handle.is_paused() || in_error {
                    Ok(())
                } else {
                    Err(unavailable(error))
                }
            }
        }
    }

    async fn remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        let hash = r.hash();
        let pending = {
            let mut map = lock_resolving(&self.resolving);
            match map.remove(&hash) {
                Some(Resolving::Pending { handle, .. }) => Some(handle),
                _ => None,
            }
        };
        if let Some(handle) = pending {
            handle.abort();
            let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        }
        if self.managed(hash).is_some()
            && let Err(error) = self.session.delete(id_or_hash(hash), delete_data).await
            && self.managed(hash).is_some()
        {
            return Err(unavailable(error));
        }
        if delete_data && let Err(error) = remove_cache_dir(&self.cache_dir, hash).await {
            tracing::warn!(%error, "cache cleanup after torrent removal failed");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::torrent::RelPath;

    fn hash() -> InfoHash {
        "0123456789abcdef0123456789abcdef01234567".parse().unwrap()
    }

    fn layout(files: &[(&str, u64)]) -> TorrentLayout {
        TorrentLayout::new(
            16384,
            files
                .iter()
                .map(|(path, len)| (RelPath::parse(path).unwrap(), *len))
                .collect(),
        )
        .unwrap()
    }

    fn view(
        state: ViewState,
        file_progress: Vec<u64>,
        only_files: Option<Vec<usize>>,
        peers: u32,
        speed_bytes_per_sec: u64,
    ) -> TorrentView {
        TorrentView {
            state,
            file_progress,
            only_files,
            peers,
            speed_bytes_per_sec,
        }
    }

    #[test]
    fn folder_for_single_vs_multi_file() {
        let cache = Path::new("cache");
        let single = layout(&[("movie.mkv", 100)]);
        assert_eq!(
            folder_for(cache, hash(), &single),
            Path::new("cache").join(hash().to_string())
        );
        let multi = layout(&[
            ("Show/a.mkv", 100),
            ("Show/b.mkv", 200),
            ("Show/sub/c.mkv", 50),
        ]);
        assert_eq!(
            folder_for(cache, hash(), &multi),
            Path::new("cache").join(hash().to_string()).join("Show")
        );
        let multi_single = layout(&[("Show/only.mkv", 100)]);
        assert_eq!(
            folder_for(cache, hash(), &multi_single),
            Path::new("cache").join(hash().to_string()).join("Show")
        );
    }

    #[test]
    fn torrent_name_must_be_single_component() {
        assert!(validate_name("movie.mkv").is_ok());
        assert!(validate_name("Show").is_ok());
        assert!(matches!(
            validate_name("a/b"),
            Err(BackendError::UnsafePath)
        ));
        assert!(matches!(
            validate_name("a/b/c"),
            Err(BackendError::UnsafePath)
        ));
        assert!(matches!(validate_name(""), Err(BackendError::UnsafePath)));
        assert!(matches!(validate_name("."), Err(BackendError::UnsafePath)));
    }

    #[test]
    fn status_of_maps_states_and_file_progress() {
        let tor = layout(&[("a.mkv", 100), ("b.mkv", 200), ("c.mkv", 50)]);
        struct Row {
            view: TorrentView,
            phase: TorrentPhase,
            stopped: bool,
            selected: Vec<bool>,
            done: Vec<bool>,
        }
        let rows = vec![
            Row {
                view: view(ViewState::Initializing, vec![100, 100, 0], None, 7, 12345),
                phase: TorrentPhase::Verifying,
                stopped: false,
                selected: vec![true, true, true],
                done: vec![true, false, false],
            },
            Row {
                view: view(
                    ViewState::Paused,
                    vec![100, 200, 50],
                    Some(vec![0, 2]),
                    3,
                    999,
                ),
                phase: TorrentPhase::Ready,
                stopped: true,
                selected: vec![true, false, true],
                done: vec![true, true, true],
            },
            Row {
                view: view(ViewState::Error, vec![101, 0, 0], Some(vec![1]), 5, 42),
                phase: TorrentPhase::Ready,
                stopped: true,
                selected: vec![false, true, false],
                done: vec![false, false, false],
            },
            Row {
                view: view(ViewState::Live, vec![0, 0, 0], Some(vec![]), 0, 0),
                phase: TorrentPhase::Ready,
                stopped: false,
                selected: vec![false, false, false],
                done: vec![false, false, false],
            },
        ];
        for Row {
            view,
            phase,
            stopped,
            selected,
            done,
        } in rows
        {
            let status = status_of(hash(), &tor, &view);
            assert_eq!(status.hash, hash());
            assert_eq!(status.phase, phase);
            assert_eq!(status.stopped, stopped);
            assert_eq!(status.peers, view.peers);
            assert_eq!(status.speed, view.speed_bytes_per_sec);
            assert_eq!(
                status
                    .files
                    .iter()
                    .map(|file| file.downloaded)
                    .collect::<Vec<_>>(),
                view.file_progress
            );
            assert_eq!(
                status
                    .files
                    .iter()
                    .map(|file| file.selected)
                    .collect::<Vec<_>>(),
                selected
            );
            assert_eq!(
                status
                    .files
                    .iter()
                    .map(|file| file.done)
                    .collect::<Vec<_>>(),
                done
            );
            assert_eq!(
                status
                    .files
                    .iter()
                    .map(|file| file.key.idx.get())
                    .collect::<Vec<_>>(),
                vec![0, 1, 2]
            );
        }
        let resolving = resolving_status(hash());
        assert_eq!(resolving.hash, hash());
        assert_eq!(resolving.phase, TorrentPhase::Metadata);
        assert!(resolving.files.is_empty());
    }
}
