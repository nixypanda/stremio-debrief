use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::Method;
use stremio_debrief::app::{Debrief, DownloadItem, FreeSpace, PlayResponse, ServiceError};
use stremio_debrief::config::Config;
use stremio_debrief::domain::cache::{
    CachedFile, FileProgress, Intent, PeerHints, RunState, TorrentEntry,
};
use stremio_debrief::domain::prefetch::PlaybackCursor;
use stremio_debrief::domain::stremio::{
    ContentId, ContentRef, Episode, ImdbId, Origin, PlayDescriptor, SourceId, StremioType,
};
use stremio_debrief::domain::torrent::{
    FileChoice, FileIdx, InfoHash, MediaType, TorrentRef, parse_torrent_file,
};
use stremio_debrief::infra::addons::Addons;
use stremio_debrief::infra::persistence::sqlite::Store;
use stremio_debrief::stdx::measure::{ByteLen, ByteSize};
use stremio_debrief::stdx::path::RelPath;
use stremio_debrief::stdx::time::Timestamp;
use tempfile::TempDir;

use super::fake_backend::{FakeBackend, FakeHandle};
use super::mock_addon::MockAddon;
use super::server::{eventually, seed_of};
use super::torrent_builder::BuiltTorrent;

const SERVICE_TOKEN: &str = "service-token-0123456789abcdef";

pub fn origin_in(content: ContentRef, source: &str) -> Origin {
    Origin {
        content,
        source: SourceId::new(source),
    }
}

pub fn content_ref(kind: &str, id: &str) -> ContentRef {
    ContentRef {
        kind: StremioType::parse(kind).unwrap(),
        id: id.parse().unwrap(),
    }
}

pub fn movie_ref(id: &str) -> ContentRef {
    content_ref("movie", id)
}

pub fn movie() -> ContentRef {
    ContentRef {
        kind: StremioType::parse("movie").unwrap(),
        id: ContentId::Movie(ImdbId::parse("tt1234567").unwrap()),
    }
}

pub fn episode(series: &str, season: u32, number: u32) -> Episode {
    Episode {
        series: ImdbId::parse(series).unwrap(),
        season,
        number,
    }
}

pub fn episode_id(id: &str) -> Episode {
    match id.parse::<ContentId>().unwrap() {
        ContentId::Episode(episode) => episode,
        other => panic!("not an episode: {other:?}"),
    }
}

pub fn episode_content(number: u32) -> ContentRef {
    ContentRef {
        kind: StremioType::parse("series").unwrap(),
        id: ContentId::Episode(episode("tt1234567", 1, number)),
    }
}

pub fn cursor(id: &str, hash: InfoHash) -> PlaybackCursor {
    PlaybackCursor {
        kind: StremioType::parse("series").unwrap(),
        episode: episode_id(id),
        hash,
        source: SourceId::new("test"),
        metadata_source: None,
    }
}

pub fn cursor_for(episode: Episode, hash: InfoHash, source: &str) -> PlaybackCursor {
    PlaybackCursor {
        kind: StremioType::parse("series").unwrap(),
        episode,
        hash,
        source: SourceId::new(source),
        metadata_source: None,
    }
}

pub fn descriptor_choice(
    hash: InfoHash,
    choice: FileChoice,
    content: ContentRef,
    source: &str,
) -> PlayDescriptor {
    PlayDescriptor {
        torrent: TorrentRef {
            hash,
            choice,
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
            filename_hint: None,
        },
        origin: origin_in(content, source),
    }
}

pub fn descriptor_exact(
    hash: InfoHash,
    idx: u32,
    content: ContentRef,
    source: &str,
) -> PlayDescriptor {
    descriptor_choice(hash, FileChoice::Exact(FileIdx::new(idx)), content, source)
}

pub fn file_len(built: &BuiltTorrent, idx: u32) -> u64 {
    let len = parse_torrent_file(&built.bytes)
        .unwrap()
        .layout
        .file(FileIdx::new(idx))
        .unwrap()
        .len;
    ByteLen::new(len).unwrap().get()
}

pub fn cached_file_at(
    idx: u32,
    path: &str,
    len: u64,
    origin: Origin,
    intent: Intent,
    last_access: i64,
    progress: FileProgress,
) -> CachedFile {
    CachedFile {
        idx: FileIdx::new(idx),
        path: RelPath::parse(path).unwrap(),
        len: ByteLen::new(len).unwrap(),
        media: MediaType::from_path(Path::new(path)),
        origin,
        intent,
        last_access: Timestamp::from_millis(last_access),
        added_at: Timestamp::from_millis(last_access),
        progress,
        paused_downloaded: ByteSize::new(0),
    }
}

pub fn cached_file(
    idx: u32,
    path: &str,
    len: u64,
    origin: Origin,
    intent: Intent,
    progress: FileProgress,
) -> CachedFile {
    cached_file_at(idx, path, len, origin, intent, 1, progress)
}

fn entry_with(hash: InfoHash, peers: PeerHints, files: Vec<CachedFile>) -> TorrentEntry {
    TorrentEntry::restore(hash, peers, RunState::Active, files).expect("non-empty unique files")
}

pub fn entry(hash: InfoHash, files: Vec<CachedFile>) -> TorrentEntry {
    entry_with(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        files,
    )
}

pub fn entry_paused(hash: InfoHash, files: Vec<CachedFile>) -> TorrentEntry {
    entry(hash, files).pause()
}

pub fn entry_with_peers(hash: InfoHash, peers: PeerHints, files: Vec<CachedFile>) -> TorrentEntry {
    entry_with(hash, peers, files)
}

pub fn complete_entry(
    hash: InfoHash,
    path: &str,
    len: u64,
    origin: Origin,
    last_access: i64,
) -> TorrentEntry {
    entry(
        hash,
        vec![cached_file_at(
            0,
            path,
            len,
            origin,
            Intent::Playback,
            last_access,
            FileProgress::Complete,
        )],
    )
}

pub async fn wait_until(mut condition: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition never became true");
}

pub async fn body_exact(response: reqwest::Response, expected: &[u8]) {
    let bytes = response.bytes().await.unwrap();
    assert_eq!(bytes.as_ref(), expected);
}

#[derive(Clone, Default)]
pub struct Capture(pub Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

impl Capture {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct FakeDisk(Arc<AtomicU64>);

impl FreeSpace for FakeDisk {
    fn free(&self, _path: &Path) -> io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

pub struct ServiceFixture {
    debrief: Option<Arc<Debrief<FakeBackend>>>,
    backend: FakeBackend,
    handle: FakeHandle,
    addon: MockAddon,
    extra: serde_json::Value,
    entries: Vec<TorrentEntry>,
    cursor: Option<PlaybackCursor>,
    cache: TempDir,
    state: TempDir,
}

impl ServiceFixture {
    pub async fn new() -> Self {
        let cache = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let addon = MockAddon::start().await;
        let backend = FakeBackend::new(cache.path());
        let handle = backend.handle();
        Self {
            debrief: None,
            backend,
            handle,
            addon,
            extra: serde_json::json!({}),
            entries: Vec::new(),
            cursor: None,
            cache,
            state,
        }
    }

    pub fn config(mut self, extra: serde_json::Value) -> Self {
        self.extra = extra;
        self
    }

    pub fn entries(mut self, entries: Vec<TorrentEntry>) -> Self {
        self.entries = entries;
        self
    }

    pub fn cursor(mut self, cursor: PlaybackCursor) -> Self {
        self.cursor = Some(cursor);
        self
    }

    pub fn fake(&self) -> &FakeHandle {
        &self.handle
    }

    pub fn addon(&self) -> &MockAddon {
        &self.addon
    }

    pub fn cache_dir(&self) -> &Path {
        self.cache.path()
    }

    pub fn state_dir(&self) -> &Path {
        self.state.path()
    }

    pub fn seed(&self, built: &BuiltTorrent) -> InfoHash {
        self.handle.seed(seed_of(built))
    }

    pub async fn build(mut self) -> Self {
        let config = Config::from_json(&self.config_json()).unwrap();
        let store = Store::open(&self.state.path().join("state.db"))
            .await
            .unwrap();
        for entry in &self.entries {
            store.save_torrent(entry).await.unwrap();
        }
        if let Some(cursor) = &self.cursor {
            store.save_cursor(Some(cursor)).await.unwrap();
        }
        let addons = Addons::new(
            self.state.path().to_path_buf(),
            config.sources().to_vec(),
            config.metadata_source().cloned(),
        );
        let disk = Arc::new(FakeDisk(Arc::new(AtomicU64::new(u64::MAX / 2)))) as Arc<dyn FreeSpace>;
        let debrief = Debrief::start_with_disk(config, store, addons, self.backend.clone(), disk)
            .await
            .unwrap();
        self.debrief = Some(Arc::new(debrief));
        self
    }

    fn config_json(&self) -> String {
        let mut value = serde_json::json!({
            "host": "127.0.0.1",
            "port": 0,
            "baseUrl": "http://127.0.0.1:0",
            "token": SERVICE_TOKEN,
            "cacheDir": self.cache.path().to_str().unwrap(),
            "stateDir": self.state.path().to_str().unwrap(),
            "maxCacheBytes": 64 * 1024 * 1024,
            "minFreeBytes": 0,
            "prefetchEpisodes": 0,
            "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:1" }
        });
        if let Some(map) = self.extra.as_object() {
            for (key, item) in map {
                value[key] = item.clone();
            }
        }
        value.to_string()
    }

    pub fn debrief(&self) -> Arc<Debrief<FakeBackend>> {
        self.debrief.clone().expect("the fixture is built")
    }

    pub async fn wait_downloads(
        &self,
        mut ok: impl FnMut(&[DownloadItem]) -> bool,
    ) -> Vec<DownloadItem> {
        eventually(
            "downloads condition",
            || self.downloads(),
            |items| ok(items.as_slice()),
        )
        .await
    }

    pub async fn open(
        &self,
        descriptor: PlayDescriptor,
        range: Option<&str>,
        method: Method,
    ) -> Result<PlayResponse, ServiceError> {
        self.debrief().open(descriptor, range, method).await
    }

    pub async fn pause(&self, hash: InfoHash) -> Result<(), ServiceError> {
        self.debrief().pause(hash).await
    }

    pub async fn resume(&self, hash: InfoHash) -> Result<(), ServiceError> {
        self.debrief().resume(hash).await
    }

    pub async fn evict(&self, hash: InfoHash) -> Result<(), ServiceError> {
        self.debrief().evict(hash).await
    }

    pub async fn downloads(&self) -> Vec<DownloadItem> {
        self.debrief().downloads().await
    }

    pub async fn shutdown(&self) {
        if let Some(debrief) = &self.debrief {
            debrief.shutdown().await;
        }
    }

    pub fn spawn_open(
        &self,
        descriptor: PlayDescriptor,
        range: Option<&'static str>,
        method: Method,
    ) -> tokio::task::JoinHandle<Result<PlayResponse, ServiceError>> {
        let debrief = self.debrief();
        tokio::spawn(async move { debrief.open(descriptor, range, method).await })
    }

    pub fn spawn_pause(&self, hash: InfoHash) -> tokio::task::JoinHandle<Result<(), ServiceError>> {
        let debrief = self.debrief();
        tokio::spawn(async move { debrief.pause(hash).await })
    }

    pub fn spawn_evict(&self, hash: InfoHash) -> tokio::task::JoinHandle<Result<(), ServiceError>> {
        let debrief = self.debrief();
        tokio::spawn(async move { debrief.evict(hash).await })
    }
}
