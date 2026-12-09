#![allow(dead_code)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;

use stremio_debrief::core::cache::Origin;
use stremio_debrief::core::stremio::{
    ContentId, ContentRef, PlayDescriptor, PlayKey, SourceId, StremioType, encode_uri_component,
};
use stremio_debrief::core::torrent::{
    FileChoice, FileIdx, InfoHash, TorrentRef, Tracker, WebSeed as CoreWebSeed,
};

use crate::support::qbit::QbitProcess;
use crate::support::torrent_builder::BuiltTorrent;

pub const TOKEN: &str = "parity-token-0123456789abcdef";

#[derive(Clone, Debug)]
pub struct SourceSpec {
    pub name: Option<String>,
    pub manifest_url: String,
    pub manifest: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct TargetSpec {
    pub token: String,
    pub sources: Vec<SourceSpec>,
    pub metadata_source: Option<String>,
    pub default_trackers: Vec<String>,
    pub prefetch_episodes: u8,
    pub max_cache_bytes: u64,
    pub min_free_bytes: u64,
    pub metadata_timeout_ms: u64,
    pub idle_release_ms: u64,
    pub maintenance_interval_ms: u64,
}

impl Default for TargetSpec {
    fn default() -> Self {
        Self {
            token: TOKEN.to_string(),
            sources: Vec::new(),
            metadata_source: None,
            default_trackers: Vec::new(),
            prefetch_episodes: 0,
            max_cache_bytes: 64 * 1024 * 1024,
            min_free_bytes: 0,
            metadata_timeout_ms: 5000,
            idle_release_ms: 60_000,
            maintenance_interval_ms: 500,
        }
    }
}

impl TargetSpec {
    pub fn key(&self) -> PlayKey {
        PlayKey::new(self.token.as_bytes().to_vec())
    }
}

pub trait Target {
    fn base_url(&self) -> &str;
    fn token(&self) -> &str;
    fn cache_dir(&self) -> &Path;
    fn state_dir(&self) -> &Path;
    fn client(&self) -> &reqwest::Client;
    fn process_id(&self) -> u32;

    async fn restart(&self);
    async fn restart_with(&self, spec: &TargetSpec);
    async fn downloads_json(&self) -> Value;
    async fn stop(&self);
    async fn detach_backend(&self);

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}/{}",
            self.base_url(),
            self.token(),
            path.trim_start_matches('/')
        )
    }

    fn play_url(&self, descriptor: &PlayDescriptor) -> String {
        let filename = descriptor
            .torrent
            .filename_hint
            .as_deref()
            .filter(|filename| !filename.is_empty())
            .unwrap_or("video");
        format!(
            "{}/play/{}/{}",
            self.url(""),
            descriptor.encode(&PlayKey::new(self.token().as_bytes().to_vec())),
            encode_uri_component(filename)
        )
    }

    async fn place_torrent(&self, built: &BuiltTorrent) {
        let dir = self.state_dir().join("torrents");
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("a writable torrent directory");
        tokio::fs::write(dir.join(format!("{}.torrent", built.hash)), &built.bytes)
            .await
            .expect("a writable torrent file");
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.client()
            .get(self.url(path))
            .send()
            .await
            .expect("the target answers")
    }

    async fn head(&self, path: &str) -> reqwest::Response {
        self.client()
            .head(self.url(path))
            .send()
            .await
            .expect("the target answers")
    }

    async fn get_range(&self, path: &str, range: &str) -> reqwest::Response {
        self.client()
            .get(self.url(path))
            .header(reqwest::header::RANGE, range)
            .send()
            .await
            .expect("the target answers")
    }

    async fn head_range(&self, path: &str, range: &str) -> reqwest::Response {
        self.client()
            .head(self.url(path))
            .header(reqwest::header::RANGE, range)
            .send()
            .await
            .expect("the target answers")
    }

    async fn post(&self, path: &str) -> reqwest::Response {
        self.client()
            .post(self.url(path))
            .send()
            .await
            .expect("the target answers")
    }

    async fn post_origin(&self, path: &str, origin: &str) -> reqwest::Response {
        self.client()
            .post(self.url(path))
            .header(reqwest::header::ORIGIN, origin)
            .send()
            .await
            .expect("the target answers")
    }

    async fn options(&self, path: &str) -> reqwest::Response {
        self.client()
            .request(reqwest::Method::OPTIONS, self.url(path))
            .send()
            .await
            .expect("the target answers")
    }

    async fn get_url(&self, url: &str) -> reqwest::Response {
        self.client()
            .get(url)
            .send()
            .await
            .expect("the target answers")
    }

    async fn play(&self, descriptor: &PlayDescriptor) -> reqwest::Response {
        self.get_url(&self.play_url(descriptor)).await
    }

    async fn play_range(&self, descriptor: &PlayDescriptor, range: &str) -> reqwest::Response {
        self.client()
            .get(self.play_url(descriptor))
            .header(reqwest::header::RANGE, range)
            .send()
            .await
            .expect("the target answers")
    }

    async fn play_head(&self, descriptor: &PlayDescriptor) -> reqwest::Response {
        self.client()
            .head(self.play_url(descriptor))
            .send()
            .await
            .expect("the target answers")
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free loopback port");
    listener.local_addr().expect("a bound address").port()
}

fn config_json(
    spec: &TargetSpec,
    port: u16,
    cache: &Path,
    state: &Path,
    backend: Option<&str>,
) -> Value {
    let sources: Vec<Value> = spec
        .sources
        .iter()
        .map(|source| {
            let mut entry = serde_json::Map::new();
            if let Some(name) = &source.name {
                entry.insert("name".into(), json!(name));
            }
            entry.insert("manifestUrl".into(), json!(source.manifest_url));
            if let Some(manifest) = &source.manifest {
                entry.insert("manifest".into(), manifest.clone());
            }
            Value::Object(entry)
        })
        .collect();
    let mut config = json!({
        "host": "127.0.0.1",
        "port": port,
        "baseUrl": format!("http://127.0.0.1:{port}"),
        "token": spec.token,
        "cacheDir": cache,
        "stateDir": state,
        "maxCacheBytes": spec.max_cache_bytes,
        "minFreeBytes": spec.min_free_bytes,
        "prefetchEpisodes": spec.prefetch_episodes,
        "sources": sources,
        "defaultTrackers": spec.default_trackers,
        "metadataTimeoutMs": spec.metadata_timeout_ms,
        "idleReleaseMs": spec.idle_release_ms,
        "maintenanceIntervalMs": spec.maintenance_interval_ms,
    });
    if let Some(metadata_source) = &spec.metadata_source {
        config["metadataSource"] = json!(metadata_source);
    }
    if let Some(url) = backend {
        config["backend"] = json!({
            "kind": "qbittorrent",
            "url": url,
            "username": "admin",
            "category": "stremio-debrief",
        });
    }
    config
}

fn node_source_root() -> PathBuf {
    PathBuf::from(
        std::env::var("STREMIO_LOCAL_DEBRID_SRC")
            .expect("STREMIO_LOCAL_DEBRID_SRC (the read-only Node reference repo)"),
    )
}

fn node_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/fixtures/node-target.mjs")
}

fn send_term(child: &Child) {
    let _ = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status();
}

fn wait_child(child: &mut Child, limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

fn terminate(child: &mut Child) {
    send_term(child);
    wait_child(child, Duration::from_secs(15));
}

async fn wait_http(base_url: &str, token: &str, child: &Mutex<Option<Child>>) {
    let client = reqwest::Client::new();
    let url = format!("{base_url}/{token}/manifest.json");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        {
            let mut slot = child.lock().expect("the child process");
            if let Some(child) = slot.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                panic!("the target exited during startup: {status}");
            }
        }
        if let Ok(response) = client
            .get(&url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
            && response.status().is_success()
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the target did not start listening on {base_url}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn spawn_node(config_path: &Path) -> Child {
    Command::new("node")
        .arg(node_fixture())
        .env("STREMIO_LOCAL_DEBRID_SRC", node_source_root())
        .env("STREMIO_LOCAL_DEBRID_CONFIG", config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("node in PATH (run inside nix develop)")
}

fn spawn_debrief(config_path: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_stremio-debrief"))
        .arg("--config")
        .arg(config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the stremio-debrief binary")
}

fn write_config(path: &Path, config: &Value) {
    std::fs::write(
        path,
        serde_json::to_vec_pretty(config).expect("serializable config"),
    )
    .expect("a writable config");
}

pub struct NodeTarget {
    dir: TempDir,
    base_url: String,
    token: String,
    cache: PathBuf,
    state: PathBuf,
    child: Mutex<Option<Child>>,
    client: reqwest::Client,
    spec: Mutex<TargetSpec>,
}

impl NodeTarget {
    pub async fn start(spec: &TargetSpec) -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        let cache = dir.path().join("cache");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&cache).expect("a writable cache dir");
        std::fs::create_dir_all(&state).expect("a writable state dir");
        let port = free_port();
        let base_url = format!("http://127.0.0.1:{port}");
        let config = config_json(spec, port, &cache, &state, None);
        let config_path = dir.path().join("config.json");
        write_config(&config_path, &config);
        let child = spawn_node(&config_path);
        let target = Self {
            dir,
            base_url,
            token: spec.token.clone(),
            cache,
            state,
            child: Mutex::new(Some(child)),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("a test HTTP client"),
            spec: Mutex::new(spec.clone()),
        };
        wait_http(target.base_url(), target.token(), &target.child).await;
        target
    }

    fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.json")
    }
}

impl Target for NodeTarget {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn token(&self) -> &str {
        &self.token
    }

    fn cache_dir(&self) -> &Path {
        &self.cache
    }

    fn state_dir(&self) -> &Path {
        &self.state
    }

    fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn process_id(&self) -> u32 {
        self.child
            .lock()
            .expect("the child process")
            .as_ref()
            .map(Child::id)
            .unwrap_or_default()
    }

    async fn restart(&self) {
        let spec = self.spec.lock().expect("the target spec").clone();
        self.restart_with(&spec).await;
    }

    async fn restart_with(&self, spec: &TargetSpec) {
        *self.spec.lock().expect("the target spec") = spec.clone();
        let port = self
            .base_url
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .expect("the target port");
        let config = config_json(spec, port, &self.cache, &self.state, None);
        write_config(&self.config_path(), &config);
        {
            let mut slot = self.child.lock().expect("the child process");
            if let Some(mut child) = slot.take() {
                terminate(&mut child);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        {
            let mut slot = self.child.lock().expect("the child process");
            *slot = Some(spawn_node(&self.config_path()));
        }
        wait_http(self.base_url(), self.token(), &self.child).await;
    }

    async fn downloads_json(&self) -> Value {
        self.get("downloads.json")
            .await
            .json()
            .await
            .expect("downloads.json")
    }

    async fn stop(&self) {
        let mut slot = self.child.lock().expect("the child process");
        if let Some(mut child) = slot.take() {
            terminate(&mut child);
        }
    }

    async fn detach_backend(&self) {}
}

impl Drop for NodeTarget {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().expect("the child process").take() {
            terminate(&mut child);
        }
    }
}

pub struct DebriefTarget {
    dir: TempDir,
    base_url: String,
    token: String,
    cache: PathBuf,
    state: PathBuf,
    child: Mutex<Option<Child>>,
    qbit: tokio::sync::Mutex<Option<QbitProcess>>,
    client: reqwest::Client,
    spec: Mutex<TargetSpec>,
}

impl DebriefTarget {
    pub async fn start(spec: &TargetSpec) -> Self {
        let qbit = QbitProcess::start().await;
        let dir = tempfile::tempdir().expect("a temp dir");
        let cache = dir.path().join("cache");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&cache).expect("a writable cache dir");
        std::fs::create_dir_all(&state).expect("a writable state dir");
        let port = free_port();
        let base_url = format!("http://127.0.0.1:{port}");
        let config = config_json(spec, port, &cache, &state, Some(qbit.url().as_str()));
        let config_path = dir.path().join("config.json");
        write_config(&config_path, &config);
        let child = spawn_debrief(&config_path);
        let target = Self {
            dir,
            base_url,
            token: spec.token.clone(),
            cache,
            state,
            child: Mutex::new(Some(child)),
            qbit: tokio::sync::Mutex::new(Some(qbit)),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("a test HTTP client"),
            spec: Mutex::new(spec.clone()),
        };
        wait_http(target.base_url(), target.token(), &target.child).await;
        target.assert_qbit_isolated().await;
        target
    }

    fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.json")
    }

    pub async fn assert_qbit_isolated(&self) {
        let guard = self.qbit.lock().await;
        let qbit = guard.as_ref().expect("a running qBittorrent");
        let preferences = qbit.preferences().await;
        for key in ["dht", "pex", "lsd", "upnp"] {
            assert_eq!(preferences[key], json!(false), "{key}");
        }
        assert_eq!(
            preferences["current_network_interface"],
            json!(if cfg!(target_os = "macos") {
                "lo0"
            } else {
                "lo"
            })
        );
        assert_eq!(preferences["current_interface_address"], json!("127.0.0.1"));
        assert_eq!(preferences["listen_port"], json!(qbit.torrent_port()));
        let port = qbit.torrent_port();
        for (flag, protocol) in [("-iTCP", "TCP"), ("-iUDP", "UDP")] {
            let output = Command::new("lsof")
                .args(["-nP", flag, &format!(":{port}")])
                .output()
                .expect("lsof");
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines().skip(1) {
                assert!(
                    line.contains("127.0.0.1"),
                    "{protocol} on the torrent port is not loopback: {line}"
                );
            }
        }
    }
}

impl Target for DebriefTarget {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn token(&self) -> &str {
        &self.token
    }

    fn cache_dir(&self) -> &Path {
        &self.cache
    }

    fn state_dir(&self) -> &Path {
        &self.state
    }

    fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn process_id(&self) -> u32 {
        self.child
            .lock()
            .expect("the child process")
            .as_ref()
            .map(Child::id)
            .unwrap_or_default()
    }

    async fn restart(&self) {
        let spec = self.spec.lock().expect("the target spec").clone();
        self.restart_with(&spec).await;
    }

    async fn restart_with(&self, spec: &TargetSpec) {
        *self.spec.lock().expect("the target spec") = spec.clone();
        let port = self
            .base_url
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .expect("the target port");
        let qbit_url = {
            let guard = self.qbit.lock().await;
            guard
                .as_ref()
                .map(|qbit| qbit.url().to_string())
                .unwrap_or_else(|| "http://127.0.0.1:1/".to_string())
        };
        let config = config_json(spec, port, &self.cache, &self.state, Some(&qbit_url));
        write_config(&self.config_path(), &config);
        {
            let mut slot = self.child.lock().expect("the child process");
            if let Some(mut child) = slot.take() {
                terminate(&mut child);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        {
            let mut slot = self.child.lock().expect("the child process");
            *slot = Some(spawn_debrief(&self.config_path()));
        }
        wait_http(self.base_url(), self.token(), &self.child).await;
    }

    async fn downloads_json(&self) -> Value {
        self.get("downloads.json")
            .await
            .json()
            .await
            .expect("downloads.json")
    }

    async fn stop(&self) {
        {
            let mut slot = self.child.lock().expect("the child process");
            if let Some(mut child) = slot.take() {
                terminate(&mut child);
            }
        }
        let qbit = self.qbit.lock().await.take();
        if let Some(qbit) = qbit {
            qbit.shutdown().await;
        }
    }

    async fn detach_backend(&self) {
        let qbit = self.qbit.lock().await.take();
        if let Some(qbit) = qbit {
            qbit.shutdown().await;
        }
    }
}

impl Drop for DebriefTarget {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().expect("the child process").take() {
            terminate(&mut child);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn descriptor(
    hash: InfoHash,
    file_idx: Option<u32>,
    trackers: &[&str],
    web_seeds: &[&str],
    filename: &str,
    kind: &str,
    id: &str,
    source_id: &str,
) -> PlayDescriptor {
    PlayDescriptor {
        torrent: TorrentRef {
            hash,
            choice: match file_idx {
                Some(idx) => FileChoice::Exact(FileIdx::new(idx)),
                None => FileChoice::LargestVideo,
            },
            trackers: trackers
                .iter()
                .map(|tracker| Tracker::parse(tracker).expect("a valid tracker"))
                .collect(),
            web_seeds: web_seeds
                .iter()
                .map(|seed| CoreWebSeed::parse(seed).expect("a valid web seed"))
                .collect(),
            private: false,
            filename_hint: Some(filename.to_string()),
        },
        origin: Origin {
            content: ContentRef {
                kind: StremioType::parse(kind).expect("a valid type"),
                id: ContentId::Other(id.to_string()),
            },
            source: SourceId::new(source_id),
        },
    }
}

pub fn assert_loopback_only(pid: u32) {
    if pid == 0 {
        return;
    }
    let output = Command::new("lsof")
        .args(["-nP", "-a", "-p", &pid.to_string(), "-i"])
        .output()
        .expect("lsof");
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines().skip(1) {
        assert!(!line.contains(" UDP "), "a UDP socket is open: {line}");
        assert!(
            line.contains("127.0.0.1") || line.contains("[::1]") || line.contains("localhost"),
            "a non-loopback socket is open: {line}"
        );
    }
}
