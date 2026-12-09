use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use stremio_debrief::addons::Addons;
use stremio_debrief::backend::BackendError;
use stremio_debrief::config::Config;
use stremio_debrief::core::Timestamp;
use stremio_debrief::core::cache::{
    ByteSize, CachedFile, FileProgress, Intent, Origin, PeerHints, RunState, TorrentEntry,
};
use stremio_debrief::core::prefetch::PlaybackCursor;
use stremio_debrief::core::stremio::{
    ContentId, ContentRef, Episode, ImdbId, PlayDescriptor, SourceId, StremioType,
};
use stremio_debrief::core::torrent::{
    ByteLen, FileChoice, FileIdx, InfoHash, MediaType, RelPath, TorrentRef,
};
use stremio_debrief::service::{
    Debrief, DownloadItem, DownloadStatus, FreeSpace, PlayBody, ServiceError,
};
use stremio_debrief::store::Store;

use super::support::fake_backend::{FakeBackend, FakeHandle, FakeMethod, SeedTorrent};
use super::support::mock_addon::MockAddon;
use super::support::server::hash;
use super::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};

const TOKEN: &str = "service-token-0123456789abcdef";

struct FakeDisk(Arc<AtomicU64>);

impl FreeSpace for FakeDisk {
    fn free(&self, _path: &Path) -> std::io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

fn disk(bytes: u64) -> Arc<FakeDisk> {
    Arc::new(FakeDisk(Arc::new(AtomicU64::new(bytes))))
}

fn config_json(cache: &Path, state: &Path, extra: serde_json::Value) -> String {
    let mut value = serde_json::json!({
        "host": "127.0.0.1",
        "port": 0,
        "baseUrl": "http://127.0.0.1:0",
        "token": TOKEN,
        "cacheDir": cache.to_str().unwrap(),
        "stateDir": state.to_str().unwrap(),
        "maxCacheBytes": 64 * 1024 * 1024,
        "minFreeBytes": 0,
        "prefetchEpisodes": 0,
        "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:1" }
    });
    if let Some(map) = extra.as_object() {
        for (key, item) in map {
            value[key] = item.clone();
        }
    }
    value.to_string()
}

async fn start(
    cache: &Path,
    state: &Path,
    backend: FakeBackend,
    disk: Arc<FakeDisk>,
    extra: serde_json::Value,
) -> Debrief<FakeBackend> {
    start_seeded(cache, state, backend, disk, extra, Vec::new(), None).await
}

async fn start_seeded(
    cache: &Path,
    state: &Path,
    backend: FakeBackend,
    disk: Arc<FakeDisk>,
    extra: serde_json::Value,
    entries: Vec<TorrentEntry>,
    cursor: Option<PlaybackCursor>,
) -> Debrief<FakeBackend> {
    let config = Config::from_json(&config_json(cache, state, extra)).unwrap();
    let store = Store::open(&state.join("state.db")).await.unwrap();
    for entry in &entries {
        store.save_torrent(entry).await.unwrap();
    }
    if let Some(cursor) = &cursor {
        store.save_cursor(Some(cursor)).await.unwrap();
    }
    let addons = Addons::new(
        state.to_path_buf(),
        config.sources().to_vec(),
        config.metadata_source().cloned(),
    );
    Debrief::start_with_disk(config, store, addons, backend, disk as Arc<dyn FreeSpace>)
        .await
        .unwrap()
}

fn episode(series: &str, season: u32, number: u32) -> Episode {
    Episode {
        series: ImdbId::parse(series).unwrap(),
        season,
        number,
    }
}

fn movie() -> ContentRef {
    ContentRef {
        kind: StremioType::parse("movie").unwrap(),
        id: ContentId::Movie(ImdbId::parse("tt1234567").unwrap()),
    }
}

fn episode_content(number: u32) -> ContentRef {
    ContentRef {
        kind: StremioType::parse("series").unwrap(),
        id: ContentId::Episode(episode("tt1234567", 1, number)),
    }
}

fn descriptor(hash: InfoHash, idx: u32, origin: ContentRef) -> PlayDescriptor {
    PlayDescriptor {
        torrent: TorrentRef {
            hash,
            choice: FileChoice::Exact(FileIdx::new(idx)),
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
            filename_hint: None,
        },
        origin: Origin {
            content: origin,
            source: SourceId::new("service"),
        },
    }
}

fn file_len(built: &BuiltTorrent, idx: u32) -> ByteLen {
    let meta = stremio_debrief::core::torrent::parse_torrent_file(&built.bytes).unwrap();
    let span = meta.layout.file(FileIdx::new(idx)).unwrap();
    ByteLen::new(span.len).unwrap()
}

fn cached(
    idx: u32,
    path: &str,
    len: ByteLen,
    origin: ContentRef,
    intent: Intent,
    progress: FileProgress,
) -> CachedFile {
    CachedFile {
        idx: FileIdx::new(idx),
        path: RelPath::parse(path).unwrap(),
        len,
        media: MediaType::from_path(Path::new(path)),
        origin: Origin {
            content: origin,
            source: SourceId::new("service"),
        },
        intent,
        last_access: Timestamp::from_millis(10),
        added_at: Timestamp::from_millis(0),
        progress,
        paused_downloaded: ByteSize::new(0),
    }
}

fn entry(hash: InfoHash, file: CachedFile) -> TorrentEntry {
    TorrentEntry::new(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        file,
    )
}

fn seed_backend(handle: &FakeHandle, built: &BuiltTorrent) -> InfoHash {
    handle.seed(SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
    })
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition never became true");
}

async fn wait_for_downloads(
    debrief: &Debrief<FakeBackend>,
    mut ok: impl FnMut(&[DownloadItem]) -> bool,
) -> Vec<DownloadItem> {
    for _ in 0..1000 {
        let items = debrief.downloads().await;
        if ok(&items) {
            return items;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("downloads condition never became true");
}

#[tokio::test]
async fn idle_backend_orphan_is_reclaimed() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("orphan")
        .piece_len(16 * 1024)
        .file("orphan/video.mp4", content(1, 40_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({ "idleReleaseMs": 1, "maintenanceIntervalMs": 20 }),
    )
    .await;

    let head = debrief
        .open(descriptor(hash, 0, movie()), None, Method::HEAD)
        .await
        .unwrap();
    assert!(matches!(head.body, PlayBody::Empty));
    assert!(handle.status_of(hash).is_some());
    wait_until(|| handle.status_of(hash).is_none()).await;
    debrief.shutdown().await;
}

#[tokio::test]
async fn aborted_open_finishes_select_and_persists() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let victim = TorrentBuilder::new("victim")
        .file("victim/a.mp4", content(2, 20_000))
        .build();
    let wanted = TorrentBuilder::new("wanted")
        .file("wanted/b.mp4", content(3, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let wanted_hash = seed_backend(&handle, &wanted);
    let gate = handle.hold_select(wanted_hash);
    let victim_entry = entry(
        victim.hash,
        cached(
            0,
            "victim/a.mp4",
            file_len(&victim, 0),
            movie(),
            Intent::Playback,
            FileProgress::Complete,
        ),
    );
    let victim_dir = cache.path().join(victim.hash.to_string());
    std::fs::create_dir_all(&victim_dir).unwrap();
    std::fs::write(victim_dir.join("a.mp4"), b"victim bytes").unwrap();
    let debrief = Arc::new(
        start_seeded(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({ "maxCacheBytes": 30_000 }),
            vec![victim_entry],
            None,
        )
        .await,
    );

    let task = tokio::spawn({
        let debrief = debrief.clone();
        async move {
            debrief
                .open(descriptor(wanted_hash, 0, movie()), None, Method::GET)
                .await
        }
    });
    wait_until(|| handle.call_count(FakeMethod::Select) >= 1).await;
    task.abort();
    let _ = task.await;
    gate.open();

    let items = wait_for_downloads(&debrief, |items| !items.is_empty()).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].info_hash, wanted_hash);
    assert!(!victim_dir.exists());
    assert_eq!(handle.selected(wanted_hash), vec![FileIdx::new(0)]);
    debrief.shutdown().await;
}

#[tokio::test]
async fn aborted_open_after_select_persists_row() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("lost")
        .file("lost/a.mp4", content(17, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let gate = handle.hold_availability(hash);
    let debrief = Arc::new(
        start(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({}),
        )
        .await,
    );

    let task = tokio::spawn({
        let debrief = debrief.clone();
        async move {
            debrief
                .open(descriptor(hash, 0, movie()), None, Method::GET)
                .await
        }
    });
    wait_until(|| !handle.selected(hash).is_empty()).await;
    task.abort();
    let _ = task.await;
    gate.open();

    let items = wait_for_downloads(&debrief, |items| !items.is_empty()).await;
    assert_eq!(items.len(), 1);
    assert!(!handle.stopped(hash));
    debrief.shutdown().await;
}

#[tokio::test]
async fn shutdown_is_bounded_with_a_stuck_mutation() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("hold")
        .file("hold/a.mp4", content(4, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let gate = handle.hold_stop(hash);
    let entry = entry(
        hash,
        cached(
            0,
            "hold/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Downloading,
        ),
    );
    let debrief = Arc::new(
        start_seeded(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({}),
            vec![entry],
            None,
        )
        .await,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;

    let pause = tokio::spawn({
        let debrief = debrief.clone();
        async move { debrief.pause(hash).await }
    });
    wait_until(|| handle.call_count(FakeMethod::Stop) >= 1).await;
    let drained = tokio::time::timeout(Duration::from_secs(12), debrief.shutdown()).await;
    assert!(
        drained.is_ok(),
        "shutdown is bounded by 5 s drain + 1 s abort drain + 5 s mutation wait"
    );
    gate.open();
    let _ = pause.await;
    debrief.shutdown().await;
}

#[tokio::test]
async fn shutdown_ends_stream_with_an_error() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = content(5, 96 * 1024);
    let built = TorrentBuilder::new("short")
        .piece_len(16 * 1024)
        .file("short/video.mp4", source.clone())
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    handle.hold_pieces(hash);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;

    let response = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await
        .unwrap();
    let PlayBody::Stream(stream) = response.body else {
        panic!("a GET streams");
    };
    let reader = tokio::spawn(async move {
        axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    debrief.shutdown().await;
    let collected = reader.await.unwrap();
    assert!(
        collected.is_err(),
        "a stream cut by shutdown must end with an error frame"
    );
}

#[tokio::test]
async fn verifying_is_observed_without_a_tick() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("check")
        .file("check/a.mp4", content(6, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    handle.set_checking(hash, true);
    let entry = entry(
        hash,
        cached(
            0,
            "check/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Downloading,
        ),
    );
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({ "maintenanceIntervalMs": 60_000 }),
        vec![entry],
        None,
    )
    .await;
    wait_until(|| !handle.selected(hash).is_empty()).await;
    let items = wait_for_downloads(&debrief, |items| {
        items
            .first()
            .is_some_and(|item| item.status == DownloadStatus::Verifying)
    })
    .await;
    assert_eq!(items.len(), 1);
    debrief.shutdown().await;
}

#[tokio::test]
async fn aborted_pause_still_applies() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("pause")
        .file("pause/a.mp4", content(13, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let gate = handle.hold_stop(hash);
    let entry = entry(
        hash,
        cached(
            0,
            "pause/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Downloading,
        ),
    );
    let debrief = Arc::new(
        start_seeded(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({}),
            vec![entry],
            None,
        )
        .await,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let pause = tokio::spawn({
        let debrief = debrief.clone();
        async move { debrief.pause(hash).await }
    });
    wait_until(|| handle.call_count(FakeMethod::Stop) >= 1).await;
    pause.abort();
    let _ = pause.await;
    gate.open();
    let items = wait_for_downloads(&debrief, |items| {
        items.first().is_some_and(|item| item.paused)
    })
    .await;
    assert_eq!(items.len(), 1);
    debrief.shutdown().await;
}

#[tokio::test]
async fn select_not_found_reensures() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("dead")
        .file("dead/a.mp4", content(14, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;

    debrief
        .open(descriptor(hash, 0, movie()), None, Method::HEAD)
        .await
        .unwrap();
    handle.drop_torrent(hash);
    let first = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await;
    assert!(matches!(first, Err(ServiceError::Stopped)));
    let second = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await
        .unwrap();
    handle.arrive_all(hash);
    let bytes = axum::body::to_bytes(second.body.into_axum(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.len(), 20_000);
    assert_eq!(handle.ensure_calls(hash), 2);
    debrief.shutdown().await;
}

#[tokio::test]
async fn prefetch_skips_a_paused_torrent() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let addon = MockAddon::start().await;
    let series = "tt1234567";
    addon.meta(
        "series",
        series,
        serde_json::json!({
            "id": series,
            "videos": [
                { "id": "tt1234567:1:1", "season": 1, "episode": 1 },
                { "id": "tt1234567:1:2", "season": 1, "episode": 2 }
            ]
        }),
    );
    let candidate = TorrentBuilder::new("paused")
        .file("paused/b.mp4", content(15, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    addon.stream(
        "series",
        "tt1234567:1:2",
        serde_json::json!([{ "name": "candidate", "url": format!("magnet:?xt=urn:btih:{}", candidate.hash) }]),
    );
    let manifest = serde_json::json!({
        "manifestUrl": addon.manifest_url(),
        "manifest": {
            "id": "mock",
            "name": "Mock",
            "types": ["series"],
            "resources": ["stream", "meta"]
        }
    });
    let current = TorrentBuilder::new("current")
        .file("current/a.mp4", content(16, 20_000))
        .build();
    let cursor = PlaybackCursor {
        kind: StremioType::parse("series").unwrap(),
        episode: episode(series, 1, 1),
        hash: current.hash,
        source: SourceId::new("service"),
        metadata_source: None,
    };
    let played = entry(
        current.hash,
        cached(
            0,
            "current/a.mp4",
            file_len(&current, 0),
            episode_content(1),
            Intent::Playback,
            FileProgress::Complete,
        ),
    );
    let paused = entry(
        candidate.hash,
        cached(
            0,
            "paused/b.mp4",
            file_len(&candidate, 0),
            episode_content(5),
            Intent::Prefetch {
                parent: episode(series, 1, 5),
            },
            FileProgress::Downloading,
        ),
    )
    .pause();
    std::fs::create_dir_all(state.path().join("torrents")).unwrap();
    std::fs::write(
        state
            .path()
            .join("torrents")
            .join(format!("{}.torrent", candidate.hash)),
        &candidate.bytes,
    )
    .unwrap();
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({ "prefetchEpisodes": 1, "sources": [manifest] }),
        vec![played, paused],
        Some(cursor),
    )
    .await;

    addon
        .wait_for_request("/stream/series/tt1234567%3A1%3A2.json")
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        handle.status_of(candidate.hash).is_none(),
        "prefetch re-added a paused torrent"
    );
    debrief.shutdown().await;
}

#[tokio::test]
async fn paused_torrents_report_no_peers() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("idle")
        .file("idle/a.mp4", content(19, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    handle.set_peers(hash, 5, 1000);
    let paused = entry(
        hash,
        cached(
            0,
            "idle/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Downloading,
        ),
    )
    .pause();
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
        vec![paused],
        None,
    )
    .await;
    let items = debrief.downloads().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].peers, 0);
    assert_eq!(items[0].speed, 0);
    debrief.shutdown().await;
}

#[tokio::test]
async fn unsafe_path_from_backend_is_reported() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("unsafe")
        .file("unsafe/a.mp4", content(20, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    handle.fail_ensure(hash, BackendError::UnsafePath);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;
    let result = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await;
    assert!(matches!(result, Err(ServiceError::UnsafePath)));
    debrief.shutdown().await;
}

#[tokio::test]
async fn resume_selects_each_file_separately() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("pack")
        .piece_len(16 * 1024)
        .file("pack/a.mp4", content(21, 20_000))
        .file("pack/b.mp4", content(22, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let entry = TorrentEntry::restore(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        RunState::Paused,
        vec![
            cached(
                0,
                "pack/a.mp4",
                file_len(&built, 0),
                movie(),
                Intent::Playback,
                FileProgress::Downloading,
            ),
            cached(
                1,
                "pack/b.mp4",
                file_len(&built, 1),
                movie(),
                Intent::Playback,
                FileProgress::Downloading,
            ),
        ],
    )
    .unwrap();
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
        vec![entry],
        None,
    )
    .await;
    debrief.resume(hash).await.unwrap();
    assert_eq!(
        handle.select_calls(hash),
        vec![vec![FileIdx::new(0)], vec![FileIdx::new(1)]]
    );
    debrief.shutdown().await;
}

#[tokio::test]
async fn shutdown_right_after_start_is_fast() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new(cache.path());
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;
    let started = tokio::time::Instant::now();
    debrief.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn evict_without_cached_ref_reaches_backend() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("linger")
        .file("linger/a.mp4", content(18, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let paused = entry(
        hash,
        cached(
            0,
            "linger/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Complete,
        ),
    )
    .pause();
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
        vec![paused],
        None,
    )
    .await;
    debrief.evict(hash).await.unwrap();
    assert!(
        handle.status_of(hash).is_none(),
        "evict must reach the backend without an in-memory ref"
    );
    debrief.shutdown().await;
}

#[tokio::test]
async fn evict_reconciles_when_the_directory_is_unsafe() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("escape")
        .file("escape/a.mp4", content(23, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let paused = entry(
        hash,
        cached(
            0,
            "escape/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Complete,
        ),
    )
    .pause();
    let unsafe_path = cache.path().join(hash.to_string());
    std::fs::write(&unsafe_path, b"not a directory").unwrap();
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
        vec![paused],
        None,
    )
    .await;
    let result = debrief.evict(hash).await;
    assert!(matches!(result, Err(ServiceError::UnsafePath)));
    assert!(debrief.downloads().await.is_empty());
    assert!(handle.status_of(hash).is_none());
    assert!(unsafe_path.exists());
    debrief.shutdown().await;
}

#[tokio::test]
async fn no_mutation_spawns_after_shutdown() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("closed")
        .file("closed/a.mp4", content(24, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let entry = entry(
        hash,
        cached(
            0,
            "closed/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Downloading,
        ),
    );
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
        vec![entry],
        None,
    )
    .await;
    debrief.shutdown().await;
    let result = debrief.pause(hash).await;
    assert!(matches!(result, Err(ServiceError::Stopped)));
    assert_eq!(handle.stop_calls(hash), 0);
}

#[tokio::test]
async fn shutdown_does_not_abort_a_blocked_store_write() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("slow")
        .file("slow/a.mp4", content(30, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let paused = entry(
        hash,
        cached(
            0,
            "slow/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Complete,
        ),
    )
    .pause();
    let debrief = Arc::new(
        start_seeded(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({}),
            vec![paused],
            None,
        )
        .await,
    );
    let db = state.path().join("state.db");
    let blocker = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&db)
                .busy_timeout(Duration::from_secs(10)),
        )
        .await
        .unwrap();
    let mut connection = blocker.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *connection)
        .await
        .unwrap();

    let evict = tokio::spawn({
        let debrief = debrief.clone();
        async move { debrief.evict(hash).await }
    });
    for _ in 0..1000 {
        if debrief.downloads().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let shutdown = tokio::spawn({
        let debrief = debrief.clone();
        async move { debrief.shutdown().await }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    sqlx::query("ROLLBACK")
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .expect("shutdown finishes once the store is free")
        .unwrap();
    let _ = evict.await;
    assert!(handle.status_of(hash).is_none());
    let store = Store::open(&db).await.unwrap();
    assert!(store.load_torrents().await.unwrap().is_empty());
    assert!(
        !state
            .path()
            .join("torrents")
            .join(format!("{hash}.torrent"))
            .exists()
    );
}

#[tokio::test]
async fn admission_survives_a_failed_eviction() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let wanted = TorrentBuilder::new("wanted")
        .file("wanted/w.mp4", content(31, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let wanted_hash = seed_backend(&handle, &wanted);
    let a = hash(0xa1);
    let b = hash(0xb2);
    let victim = |hash: InfoHash, tag: i64| {
        entry(
            hash,
            CachedFile {
                last_access: Timestamp::from_millis(tag),
                ..cached(
                    0,
                    "victim/v.mp4",
                    ByteLen::new(20_000).unwrap(),
                    movie(),
                    Intent::Playback,
                    FileProgress::Complete,
                )
            },
        )
    };
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({ "maxCacheBytes": 50_000 }),
        vec![victim(a, 1), victim(b, 2)],
        None,
    )
    .await;
    handle.fail_next(
        FakeMethod::Remove,
        BackendError::Unavailable("remove failed".into()),
    );
    let response = debrief
        .open(
            descriptor(wanted_hash, 0, movie()),
            Some("bytes=0-0"),
            Method::GET,
        )
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    drop(response.body);
    let items = debrief.downloads().await;
    assert!(items.iter().any(|item| item.info_hash == wanted_hash));
    assert!(items.iter().any(|item| item.info_hash == a));
    assert!(!items.iter().any(|item| item.info_hash == b));
    debrief.shutdown().await;
}

#[tokio::test]
async fn truncated_stream_ends_with_an_error() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = content(32, 2 * 1024 * 1024);
    let built = TorrentBuilder::new("big")
        .piece_len(16 * 1024)
        .file("big/video.mp4", source)
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;
    let response = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await
        .unwrap();
    let body = response.body;
    handle.arrive_all(hash);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = tokio::time::Instant::now();
    debrief.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the producer notices shutdown while blocked in send"
    );
    let PlayBody::Stream(stream) = body else {
        panic!("a GET streams");
    };
    let collected = axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX).await;
    assert!(
        collected.is_err(),
        "an unpolled stream cut short must not look complete"
    );
}

#[tokio::test]
async fn stream_survives_a_transient_stopped_status() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = content(43, 64 * 1024);
    let built = TorrentBuilder::new("transient")
        .piece_len(16 * 1024)
        .file("transient/video.mp4", source.clone())
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;
    let response = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await
        .unwrap();
    handle.set_stopped(hash, true);
    let before = handle.call_count(FakeMethod::Status);
    wait_until(|| handle.call_count(FakeMethod::Status) > before).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.set_stopped(hash, false);
    handle.arrive_all(hash);
    let PlayBody::Stream(stream) = response.body else {
        panic!("a GET streams");
    };
    let collected = axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX)
        .await
        .expect("a transient stopped reading must not end the stream");
    assert_eq!(collected.as_ref(), source.as_slice());
    debrief.shutdown().await;
}

#[tokio::test]
async fn stream_ends_when_the_torrent_stays_stopped() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("stopped")
        .piece_len(16 * 1024)
        .file("stopped/video.mp4", content(44, 64 * 1024))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({}),
    )
    .await;
    let response = debrief
        .open(descriptor(hash, 0, movie()), None, Method::GET)
        .await
        .unwrap();
    handle.set_stopped(hash, true);
    let PlayBody::Stream(stream) = response.body else {
        panic!("a GET streams");
    };
    let collected = tokio::time::timeout(
        Duration::from_secs(8),
        axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX),
    )
    .await
    .expect("a torrent that stays stopped must end the stream");
    let error = collected.expect_err("a torrent that stays stopped must not deliver bytes");
    assert!(error.to_string().contains("torrent stopped"), "{error}");
    debrief.shutdown().await;
}

#[tokio::test]
async fn get_during_orphan_reclaim_is_not_stopped() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("orphan")
        .file("orphan/a.mp4", content(33, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let debrief = Arc::new(
        start(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({ "idleReleaseMs": 1, "maintenanceIntervalMs": 20 }),
        )
        .await,
    );
    let gate = handle.hold_remove(hash);
    debrief
        .open(descriptor(hash, 0, movie()), None, Method::HEAD)
        .await
        .unwrap();
    wait_until(|| handle.call_count(FakeMethod::Remove) >= 1).await;
    let play = tokio::spawn({
        let debrief = debrief.clone();
        async move {
            debrief
                .open(descriptor(hash, 0, movie()), None, Method::GET)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.open();
    match play.await.unwrap() {
        Ok(_) => {}
        Err(ServiceError::EvictBusy) => {}
        Err(other) => panic!("a play during an orphan reclaim must not get {other}"),
    }
    debrief.shutdown().await;
}

#[tokio::test]
async fn meaningful_play_promotes_the_prefetch_intent() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let played = TorrentBuilder::new("played")
        .file("played/e2.mp4", content(40, 20_000))
        .build();
    let other = TorrentBuilder::new("other")
        .file("other/o.mp4", content(41, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &played);
    let other_hash = seed_backend(&handle, &other);
    let prefetched = entry(
        hash,
        cached(
            0,
            "played/e2.mp4",
            file_len(&played, 0),
            episode_content(2),
            Intent::Prefetch {
                parent: episode("tt1234567", 1, 1),
            },
            FileProgress::Downloading,
        ),
    );
    let cursor = PlaybackCursor {
        kind: StremioType::parse("series").unwrap(),
        episode: episode("tt1234567", 1, 1),
        hash,
        source: SourceId::new("service"),
        metadata_source: None,
    };
    let debrief = start_seeded(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({
            "maxCacheBytes": 20_500,
            "prefetchEpisodes": 1,
            "metadataTimeoutMs": 1000,
        }),
        vec![prefetched],
        Some(cursor),
    )
    .await;
    let response = debrief
        .open(descriptor(hash, 0, episode_content(2)), None, Method::GET)
        .await
        .unwrap();
    drop(response.body);
    let items = wait_for_downloads(&debrief, |items| {
        items
            .iter()
            .any(|item| item.info_hash == hash && !item.prefetch)
    })
    .await;
    assert!(
        items
            .iter()
            .any(|item| item.info_hash == hash && !item.prefetch)
    );
    let later = debrief
        .open(
            descriptor(other_hash, 0, movie()),
            Some("bytes=0-0"),
            Method::GET,
        )
        .await;
    assert!(matches!(later, Err(ServiceError::CacheFull)));
    assert!(
        debrief
            .downloads()
            .await
            .iter()
            .any(|item| item.info_hash == hash),
        "a promoted entry is not dropped by a playback admission"
    );
    debrief.shutdown().await;
}

#[tokio::test]
async fn second_evict_is_rejected_while_the_first_runs() {
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let built = TorrentBuilder::new("busy")
        .file("busy/a.mp4", content(42, 20_000))
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = seed_backend(&handle, &built);
    let paused = entry(
        hash,
        cached(
            0,
            "busy/a.mp4",
            file_len(&built, 0),
            movie(),
            Intent::Playback,
            FileProgress::Complete,
        ),
    )
    .pause();
    let debrief = Arc::new(
        start_seeded(
            cache.path(),
            state.path(),
            backend,
            disk(u64::MAX / 2),
            serde_json::json!({}),
            vec![paused],
            None,
        )
        .await,
    );
    let gate = handle.hold_remove(hash);
    let first = tokio::spawn({
        let debrief = debrief.clone();
        async move { debrief.evict(hash).await }
    });
    wait_until(|| handle.call_count(FakeMethod::Remove) >= 1).await;
    let second = tokio::time::timeout(Duration::from_millis(300), debrief.evict(hash)).await;
    assert!(
        matches!(second, Ok(Err(ServiceError::EvictBusy))),
        "a second evict must be refused immediately"
    );
    gate.open();
    first.await.unwrap().unwrap();
    debrief.shutdown().await;
}

#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn maintenance_warns_once_per_backend_outage() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let debrief = start(
        cache.path(),
        state.path(),
        backend,
        disk(u64::MAX / 2),
        serde_json::json!({ "maintenanceIntervalMs": 20 }),
    )
    .await;
    handle.fail_all(Some(BackendError::Unavailable("outage".into())));
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.fail_all(None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    handle.fail_all(Some(BackendError::Unavailable("outage".into())));
    tokio::time::sleep(Duration::from_millis(200)).await;
    debrief.shutdown().await;
    let log = String::from_utf8_lossy(&capture.0.lock().unwrap()).to_string();
    assert_eq!(log.matches("maintenance status").count(), 2, "{log}");
    assert_eq!(log.matches("backend reachable again").count(), 1, "{log}");
}
