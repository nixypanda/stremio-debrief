use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::http::header::RANGE;
use serde_json::Value;
use stremio_debrief::app::{Debrief, DownloadItem, FreeSpace, Statvfs};
use stremio_debrief::config::Config;
use stremio_debrief::domain::cache::TorrentEntry;
use stremio_debrief::domain::prefetch::PlaybackCursor;
use stremio_debrief::domain::stremio::{
    ContentId, ContentRef, Origin, PlayDescriptor, PlayKey, SourceId, StremioType,
};
use stremio_debrief::domain::torrent::{FileChoice, FileIdx, InfoHash, TorrentRef};
use stremio_debrief::infra::addons::Addons;
use stremio_debrief::infra::persistence::sqlite::Store;
use stremio_debrief::stdx::encoding::encode_uri_component;
use stremio_debrief::stdx::path::RelPath;
use stremio_debrief::web::router;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::fake_backend::{FakeBackend, FakeHandle, SeedTorrent};
use super::mock_addon::MockAddon;
use super::torrent_builder::BuiltTorrent;

pub const DEFAULT_TOKEN: &str = "test-token-0123456789abcdef";

#[derive(Clone, Debug)]
pub struct SourceSpec {
    pub name: Option<String>,
    pub manifest_url: Option<String>,
    pub manifest: Option<Value>,
}

impl SourceSpec {
    pub fn stream_meta(name: &str, id: &str) -> Self {
        Self {
            name: Some(name.to_string()),
            manifest_url: None,
            manifest: Some(serde_json::json!({
                "id": id,
                "name": name,
                "resources": ["stream", "meta"],
                "types": ["series", "anime"]
            })),
        }
    }

    pub fn on_addon(name: &str, manifest_url: String) -> Self {
        Self {
            name: Some(name.to_string()),
            manifest_url: Some(manifest_url),
            manifest: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TestConfig {
    pub token: String,
    pub prefetch_episodes: u8,
    pub max_cache_bytes: u64,
    pub min_free_bytes: u64,
    pub metadata_timeout_ms: u64,
    pub idle_release_ms: u64,
    pub maintenance_interval_ms: u64,
    pub free_space: Option<Arc<AtomicU64>>,
    pub sources: Vec<SourceSpec>,
    pub metadata_source: Option<String>,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            token: DEFAULT_TOKEN.to_string(),
            prefetch_episodes: 0,
            max_cache_bytes: 64 * 1024 * 1024,
            min_free_bytes: 0,
            metadata_timeout_ms: 500,
            idle_release_ms: 50,
            maintenance_interval_ms: 20,
            free_space: None,
            sources: Vec::new(),
            metadata_source: None,
        }
    }
}

#[derive(Default)]
pub struct TestSeed {
    pub entries: Vec<TorrentEntry>,
    pub cursor: Option<PlaybackCursor>,
    pub files: Vec<(InfoHash, RelPath, Vec<u8>)>,
}

struct TestDisk(Arc<AtomicU64>);

impl FreeSpace for TestDisk {
    fn free(&self, _path: &Path) -> io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

pub struct TestServer {
    base_url: String,
    debrief: Arc<Debrief<FakeBackend>>,
    fake: FakeBackend,
    handle: FakeHandle,
    addon: MockAddon,
    cache: TempDir,
    state: TempDir,
    client: reqwest::Client,
    stop: Option<oneshot::Sender<()>>,
    serve: JoinHandle<()>,
    config: TestConfig,
}

impl TestServer {
    pub async fn start(config: TestConfig) -> Self {
        Self::start_seeded(config, TestSeed::default()).await
    }

    pub async fn start_seeded(config: TestConfig, seed: TestSeed) -> Self {
        let cache = tempfile::tempdir().expect("a temp cache dir");
        let state = tempfile::tempdir().expect("a temp state dir");
        let addon = MockAddon::start().await;
        let fake = FakeBackend::new(cache.path());
        Self::launch(config, cache, state, addon, fake, Some(seed)).await
    }

    async fn launch(
        config: TestConfig,
        cache: TempDir,
        state: TempDir,
        addon: MockAddon,
        fake: FakeBackend,
        seed: Option<TestSeed>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a free loopback port");
        let port = listener.local_addr().expect("a bound address").port();
        let base_url = format!("http://127.0.0.1:{port}");
        let raw = raw_config(&config, cache.path(), state.path(), port, &addon);
        let parsed = Config::from_json(&raw.to_string()).expect("the test config is valid");
        let store = Store::open(&state.path().join("state.db"))
            .await
            .expect("a temp store");
        if let Some(seed) = &seed {
            for entry in &seed.entries {
                store.save_torrent(entry).await.expect("seeding entries");
            }
            if let Some(cursor) = &seed.cursor {
                store
                    .save_cursor(Some(cursor))
                    .await
                    .expect("seeding the cursor");
            }
            for (hash, path, bytes) in &seed.files {
                let target = cache.path().join(hash.to_string()).join(path.as_path());
                if let Some(parent) = target.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .expect("a writable cache dir");
                }
                tokio::fs::write(&target, bytes)
                    .await
                    .expect("a writable cache file");
            }
        }
        let addons = Addons::new(
            state.path().to_path_buf(),
            parsed.sources().to_vec(),
            parsed.metadata_source().cloned(),
        );
        let disk: Arc<dyn FreeSpace> = match &config.free_space {
            Some(free) => Arc::new(TestDisk(free.clone())),
            None => Arc::new(Statvfs),
        };
        let debrief = Arc::new(
            Debrief::start_with_disk(parsed, store, addons, fake.clone(), disk)
                .await
                .expect("the service starts"),
        );
        let app: Router = router(debrief.clone());
        let (stop, stopped) = oneshot::channel();
        let serve = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("a test HTTP client");
        let handle = fake.handle();
        Self {
            base_url,
            debrief,
            fake,
            handle,
            addon,
            cache,
            state,
            client,
            stop: Some(stop),
            serve,
            config,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn url(&self, path: &str) -> String {
        format!(
            "{}/{}/{}",
            self.base_url,
            self.config.token,
            path.trim_start_matches('/')
        )
    }

    pub fn play_url(&self, descriptor: &PlayDescriptor, filename: Option<&str>) -> String {
        let name = filename
            .or(descriptor.torrent.filename_hint.as_deref())
            .filter(|name| !name.is_empty())
            .unwrap_or("video");
        format!(
            "{}/play/{}/{}",
            self.url(""),
            descriptor.encode(&self.key()),
            encode_uri_component(name)
        )
    }

    pub fn key(&self) -> PlayKey {
        PlayKey::new(self.config.token.as_bytes().to_vec())
    }

    pub fn fake(&self) -> &FakeHandle {
        &self.handle
    }

    pub fn debrief(&self) -> Arc<Debrief<FakeBackend>> {
        self.debrief.clone()
    }

    pub fn addon(&self) -> &MockAddon {
        &self.addon
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn cache_dir(&self) -> &Path {
        self.cache.path()
    }

    pub fn state_dir(&self) -> &Path {
        self.state.path()
    }

    pub fn db_path(&self) -> PathBuf {
        self.state.path().join("state.db")
    }

    pub fn torrent_path(&self, hash: InfoHash) -> PathBuf {
        self.state
            .path()
            .join("torrents")
            .join(format!("{hash}.torrent"))
    }

    pub async fn place_torrent(&self, built: &BuiltTorrent) {
        let path = self.torrent_path(built.hash);
        tokio::fs::create_dir_all(path.parent().expect("a torrent parent"))
            .await
            .expect("a writable torrent dir");
        tokio::fs::write(path, &built.bytes)
            .await
            .expect("a writable torrent file");
    }

    pub async fn seed_and_place(&self, built: &BuiltTorrent) -> InfoHash {
        let hash = self.fake().seed(seed_of(built));
        self.place_torrent(built).await;
        hash
    }

    pub async fn play_range(
        &self,
        descriptor: &PlayDescriptor,
        range: Option<&str>,
    ) -> reqwest::Response {
        let mut request = self.client().get(self.play_url(descriptor, None));
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }
        request.send().await.expect("the server answers")
    }

    pub async fn play_head(&self, descriptor: &PlayDescriptor) -> reqwest::Response {
        self.client()
            .head(self.play_url(descriptor, None))
            .send()
            .await
            .expect("the server answers")
    }

    pub async fn get(&self, path: &str) -> reqwest::Response {
        self.client
            .get(self.url(path))
            .send()
            .await
            .expect("the server answers")
    }

    pub async fn post(&self, path: &str) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .send()
            .await
            .expect("the server answers")
    }

    pub async fn post_origin(&self, path: &str, origin: &str) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .header(axum::http::header::ORIGIN, origin)
            .send()
            .await
            .expect("the server answers")
    }

    pub async fn downloads(&self) -> Vec<DownloadItem> {
        self.debrief.downloads().await
    }

    pub async fn restart(mut self, config: TestConfig) -> Self {
        self.debrief.shutdown().await;
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if tokio::time::timeout(Duration::from_secs(10), &mut self.serve)
            .await
            .is_err()
        {
            self.serve.abort();
        }
        let TestServer {
            fake,
            addon,
            cache,
            state,
            ..
        } = self;
        Self::launch(config, cache, state, addon, fake, None).await
    }

    pub async fn shutdown(mut self) {
        self.debrief.shutdown().await;
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if tokio::time::timeout(Duration::from_secs(10), &mut self.serve)
            .await
            .is_err()
        {
            self.serve.abort();
        }
    }
}

fn raw_config(
    config: &TestConfig,
    cache: &Path,
    state: &Path,
    port: u16,
    addon: &MockAddon,
) -> Value {
    let sources: Vec<Value> = config
        .sources
        .iter()
        .map(|source| {
            let mut entry = serde_json::Map::new();
            if let Some(name) = &source.name {
                entry.insert("name".into(), Value::String(name.clone()));
            }
            entry.insert(
                "manifestUrl".into(),
                Value::String(
                    source
                        .manifest_url
                        .clone()
                        .unwrap_or_else(|| addon.manifest_url()),
                ),
            );
            if let Some(manifest) = &source.manifest {
                entry.insert("manifest".into(), manifest.clone());
            }
            Value::Object(entry)
        })
        .collect();
    serde_json::json!({
        "host": "127.0.0.1",
        "port": port,
        "baseUrl": format!("http://127.0.0.1:{port}"),
        "token": config.token,
        "cacheDir": cache,
        "stateDir": state,
        "maxCacheBytes": config.max_cache_bytes,
        "minFreeBytes": config.min_free_bytes,
        "prefetchEpisodes": config.prefetch_episodes,
        "metadataSource": config.metadata_source,
        "sources": sources,
        "metadataTimeoutMs": config.metadata_timeout_ms,
        "idleReleaseMs": config.idle_release_ms,
        "maintenanceIntervalMs": config.maintenance_interval_ms,
        "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:1" }
    })
}

pub fn hash(tag: u8) -> InfoHash {
    format!("{tag:02x}").repeat(20).parse().unwrap()
}

pub fn descriptor_for_file(hash: InfoHash, idx: u32, filename: &str) -> PlayDescriptor {
    PlayDescriptor {
        torrent: TorrentRef {
            hash,
            choice: FileChoice::Exact(FileIdx::new(idx)),
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
            filename_hint: Some(filename.to_string()),
        },
        origin: Origin {
            content: ContentRef {
                kind: StremioType::parse("movie").unwrap(),
                id: "tt1234567".parse::<ContentId>().unwrap(),
            },
            source: SourceId::new("mock"),
        },
    }
}

pub fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free loopback port");
    listener.local_addr().expect("a bound address").port()
}

pub fn origin(kind: &str, id: &str) -> Origin {
    Origin {
        content: ContentRef {
            kind: StremioType::parse(kind).unwrap(),
            id: id.parse().unwrap(),
        },
        source: SourceId::new("test"),
    }
}

pub fn descriptor(hash: InfoHash, choice: FileChoice, kind: &str, id: &str) -> PlayDescriptor {
    PlayDescriptor {
        torrent: stremio_debrief::domain::torrent::TorrentRef {
            hash,
            choice,
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
            filename_hint: None,
        },
        origin: origin(kind, id),
    }
}

pub fn seed_of(built: &BuiltTorrent) -> SeedTorrent {
    SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
    }
}

pub fn seed_built(server: &TestServer, built: &BuiltTorrent) -> InfoHash {
    server.fake().seed(seed_of(built))
}

pub async fn first_stream_url(server: &TestServer, id: &str) -> String {
    let path = format!("stream/series/{}.json", encode_uri_component(id));
    let response = server.get(&path).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    body["streams"][0]["url"].as_str().unwrap().to_string()
}

pub async fn assert_absent<T, F, Fut, P>(what: &str, mut probe: F, mut bad: P)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = T>,
    P: FnMut(&T) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    while tokio::time::Instant::now() < deadline {
        let value = probe().await;
        assert!(!bad(&value), "{what} appeared too early");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub async fn eventually<T, F, Fut, P>(what: &str, mut probe: F, mut ok: P) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = T>,
    P: FnMut(&T) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let value = probe().await;
        if ok(&value) {
            return value;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
