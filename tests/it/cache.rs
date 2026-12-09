use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::header::RANGE;
use stremio_debrief::core::Timestamp;
use stremio_debrief::core::cache::{
    ByteSize, CachedFile, FileProgress, Intent, Origin, PeerHints, RunState, TorrentEntry,
};
use stremio_debrief::core::prefetch::PlaybackCursor;
use stremio_debrief::core::stremio::{ContentRef, PlayDescriptor, SourceId, StremioType};
use stremio_debrief::core::torrent::{
    ByteLen, FileChoice, FileIdx, InfoHash, MediaType, RelPath, TorrentRef,
};
use stremio_debrief::service::DownloadStatus;

use super::support::fake_backend::SeedTorrent;
use super::support::server::{TestConfig, TestSeed, TestServer, eventually};
use super::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};

fn hash(tag: u8) -> InfoHash {
    format!("{tag:02x}").repeat(20).parse().unwrap()
}

fn origin(kind: &str, id: &str) -> Origin {
    Origin {
        content: ContentRef {
            kind: StremioType::parse(kind).unwrap(),
            id: id.parse().unwrap(),
        },
        source: SourceId::new("test"),
    }
}

fn cached_file(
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

fn entry(hash: InfoHash, files: Vec<CachedFile>, run: RunState) -> TorrentEntry {
    let mut files = files.into_iter();
    let first = files.next().unwrap();
    let mut entry = TorrentEntry::new(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        first,
    );
    for file in files {
        entry = entry.upsert_file(file);
    }
    match run {
        RunState::Paused => entry.pause(),
        RunState::Active => entry,
    }
}

fn complete(
    hash: InfoHash,
    path: &str,
    len: u64,
    origin: Origin,
    last_access: i64,
) -> TorrentEntry {
    entry(
        hash,
        vec![cached_file(
            0,
            path,
            len,
            origin,
            Intent::Playback,
            last_access,
            FileProgress::Complete,
        )],
        RunState::Active,
    )
}

fn seed_built(server: &TestServer, built: &BuiltTorrent) -> InfoHash {
    server.fake().seed(SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    })
}

fn descriptor(hash: InfoHash, choice: FileChoice, kind: &str, id: &str) -> PlayDescriptor {
    PlayDescriptor {
        torrent: TorrentRef {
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

fn episode(id: &str) -> stremio_debrief::core::stremio::Episode {
    match id.parse().unwrap() {
        stremio_debrief::core::stremio::ContentId::Episode(episode) => episode,
        other => panic!("not an episode: {other:?}"),
    }
}

fn cursor(id: &str, hash: InfoHash) -> PlaybackCursor {
    PlaybackCursor {
        kind: StremioType::parse("series").unwrap(),
        episode: episode(id),
        hash,
        source: SourceId::new("test"),
        metadata_source: None,
    }
}

fn torrent_dir(server: &TestServer, hash: InfoHash) -> std::path::PathBuf {
    server.cache_dir().join(hash.to_string())
}

async fn assert_absent<T, F, Fut, P>(what: &str, mut probe: F, mut bad: P)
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

#[tokio::test]
async fn p17_least_recently_used_evicted() {
    let size = 20 * 1024u64;
    let (a, b, c) = (hash(0xa1), hash(0xb2), hash(0xc3));
    let data = content(1, size as usize);
    let entries = vec![
        complete(a, "a.mp4", size, origin("movie", "tt100"), 1),
        complete(b, "b.mp4", size, origin("movie", "tt101"), 2),
        complete(c, "c.mp4", size, origin("movie", "tt102"), 3),
    ];
    let files = [a, b, c]
        .into_iter()
        .map(|hash| (hash, RelPath::parse("x.mp4").unwrap(), data.clone()))
        .collect::<Vec<_>>();
    let config = TestConfig {
        max_cache_bytes: 3 * size,
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries,
            files,
            ..TestSeed::default()
        },
    )
    .await;
    server.fake().set_auto_complete(true);
    let d = TorrentBuilder::new("d")
        .single(content(2, size as usize))
        .build();
    let d_hash = seed_built(&server, &d);

    let play = descriptor(d_hash, FileChoice::Exact(FileIdx::new(0)), "movie", "tt103");
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().len(), 1);

    let items = server.downloads().await;
    let hashes: Vec<InfoHash> = items.iter().map(|item| item.info_hash).collect();
    assert!(
        !hashes.contains(&a),
        "the least recently used entry is gone"
    );
    assert!(hashes.contains(&b));
    assert!(hashes.contains(&c));
    assert!(hashes.contains(&d_hash));
    assert!(!torrent_dir(&server, a).exists());

    server.shutdown().await;
}

#[tokio::test]
async fn p17_live_grace_keeps_recent_entry() {
    let size = 20 * 1024u64;
    let (b, c) = (hash(0xb5), hash(0xc6));
    let a_torrent = TorrentBuilder::new("a")
        .file("a/a.mp4", content(3, size as usize))
        .build();
    let a = a_torrent.hash;
    let a_path = a_torrent.files[0].0.clone();
    let entries = vec![
        complete(a, &a_path, size, origin("movie", "tt110"), 1),
        complete(b, "b.mp4", size, origin("movie", "tt111"), 2),
        complete(c, "c.mp4", size, origin("movie", "tt112"), 3),
    ];
    let data = content(3, size as usize);
    let config = TestConfig {
        max_cache_bytes: 3 * size,
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries,
            files: vec![(a, RelPath::parse(&a_path).unwrap(), data)],
            ..TestSeed::default()
        },
    )
    .await;
    seed_built(&server, &a_torrent);
    server.fake().set_auto_complete(true);

    let prime = descriptor(a, FileChoice::LargestVideo, "movie", "tt110");
    let head = server
        .client()
        .head(server.play_url(&prime, None))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);

    let d = TorrentBuilder::new("d")
        .single(content(4, size as usize))
        .build();
    let d_hash = seed_built(&server, &d);
    let play = descriptor(d_hash, FileChoice::Exact(FileIdx::new(0)), "movie", "tt113");
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().len(), 1);

    let items = server.downloads().await;
    let hashes: Vec<InfoHash> = items.iter().map(|item| item.info_hash).collect();
    assert!(
        hashes.contains(&a),
        "a torrent accessed seconds ago is kept"
    );
    assert!(!hashes.contains(&b), "the next oldest is evicted");
    assert!(hashes.contains(&c));
    assert!(hashes.contains(&d_hash));

    server.shutdown().await;
}

#[tokio::test]
async fn p17_protected_episode_kept_by_maintenance() {
    let probe = Arc::new(AtomicU64::new(1_000_000));
    let (e1, e2, x) = (hash(0xe1), hash(0xe2), hash(0x77));
    let e3 = TorrentBuilder::new("e3").single(content(5, 10_000)).build();
    let config = TestConfig {
        prefetch_episodes: 2,
        min_free_bytes: 1,
        free_space: Some(probe.clone()),
        idle_release_ms: 60_000,
        sources: vec![super::support::server::SourceSpec {
            name: Some("Test".to_string()),
            manifest_url: None,
            manifest: Some(serde_json::json!({
                "id": "test.addon",
                "name": "Test",
                "resources": ["stream", "meta"],
                "types": ["series", "anime"]
            })),
        }],
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![
                complete(e1, "e1.mp4", 10_000, origin("series", "tt123:1:1"), 1),
                complete(e2, "e2.mp4", 10_000, origin("series", "tt123:1:2"), 1),
                complete(x, "x.mp4", 10_000, origin("movie", "tt999"), 2),
            ],
            cursor: Some(cursor("tt123:1:1", e1)),
            files: vec![
                (e1, RelPath::parse("e1.mp4").unwrap(), content(5, 10_000)),
                (e2, RelPath::parse("e2.mp4").unwrap(), content(6, 10_000)),
                (x, RelPath::parse("x.mp4").unwrap(), content(7, 10_000)),
            ],
        },
    )
    .await;
    seed_built(&server, &e3);
    server.fake().set_auto_complete(true);
    server.addon().meta(
        "series",
        "tt123",
        serde_json::json!({
            "id": "tt123",
            "videos": [
                { "id": "tt123:1:1", "season": 1, "episode": 1 },
                { "id": "tt123:1:2", "season": 1, "episode": 2 },
                { "id": "tt123:1:3", "season": 1, "episode": 3 },
            ]
        }),
    );
    server.addon().stream(
        "series",
        "tt123:1:3",
        serde_json::json!([{ "name": "Test", "infoHash": e3.hash.to_string(), "fileIdx": 0 }]),
    );

    let play = descriptor(
        e1,
        FileChoice::Exact(FileIdx::new(0)),
        "series",
        "tt123:1:1",
    );
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let _ = response.bytes().await.unwrap();
    eventually(
        "the prefetch window to resolve and prefetch E3",
        || server.downloads(),
        |items| {
            items
                .iter()
                .any(|item| item.info_hash == e3.hash && item.status == DownloadStatus::Complete)
        },
    )
    .await;

    probe.store(0, Ordering::SeqCst);
    eventually(
        "the unprotected entry to be evicted",
        || server.downloads(),
        |items| items.iter().all(|item| item.info_hash != x),
    )
    .await;
    let items = server.downloads().await;
    assert!(
        items.iter().any(|item| item.info_hash == e2),
        "the window episode is protected from maintenance"
    );
    assert!(torrent_dir(&server, e2).join("e2.mp4").exists());

    server.shutdown().await;
}

#[tokio::test]
async fn p17_protected_episode_evicted_by_playback() {
    let e2 = hash(0xe5);
    let d = TorrentBuilder::new("d")
        .single(content(7, 20 * 1024))
        .build();
    let d_hash = d.hash;
    let e2_len = 20 * 1024u64;
    let config = TestConfig {
        prefetch_episodes: 1,
        max_cache_bytes: e2_len + d.files[0].1.len() as u64 - 1,
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let parent = episode("tt123:1:1");
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![entry(
                e2,
                vec![cached_file(
                    0,
                    "e2.mp4",
                    e2_len,
                    origin("series", "tt123:1:2"),
                    Intent::Prefetch { parent },
                    1,
                    FileProgress::Complete,
                )],
                RunState::Active,
            )],
            cursor: Some(cursor("tt123:1:1", hash(0xe4))),
            files: vec![(
                e2,
                RelPath::parse("e2.mp4").unwrap(),
                content(8, e2_len as usize),
            )],
        },
    )
    .await;
    seed_built(&server, &d);
    server.fake().set_auto_complete(true);

    let play = descriptor(
        d_hash,
        FileChoice::Exact(FileIdx::new(0)),
        "series",
        "tt123:1:1",
    );
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        reqwest::StatusCode::PARTIAL_CONTENT,
        "playback admission ignores the prefetch protection set"
    );
    assert_eq!(response.bytes().await.unwrap().len(), 1);
    assert!(!torrent_dir(&server, e2).exists());

    server.shutdown().await;
}

#[tokio::test]
async fn p17_paused_entry_never_evicted() {
    let size = 20 * 1024u64;
    let (p, a) = (hash(0x9a), hash(0x9b));
    let config = TestConfig {
        max_cache_bytes: 2 * size,
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let paused = entry(
        p,
        vec![cached_file(
            0,
            "p.mp4",
            size,
            origin("movie", "tt120"),
            Intent::Playback,
            1,
            FileProgress::Complete,
        )],
        RunState::Paused,
    );
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![
                paused,
                complete(a, "a.mp4", size, origin("movie", "tt121"), 2),
            ],
            files: vec![
                (
                    p,
                    RelPath::parse("p.mp4").unwrap(),
                    content(9, size as usize),
                ),
                (
                    a,
                    RelPath::parse("a.mp4").unwrap(),
                    content(10, size as usize),
                ),
            ],
            ..TestSeed::default()
        },
    )
    .await;
    server.fake().set_auto_complete(true);
    let d = TorrentBuilder::new("d")
        .single(content(11, size as usize))
        .build();
    let d_hash = seed_built(&server, &d);

    let play = descriptor(d_hash, FileChoice::Exact(FileIdx::new(0)), "movie", "tt122");
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().len(), 1);

    let items = server.downloads().await;
    let hashes: Vec<InfoHash> = items.iter().map(|item| item.info_hash).collect();
    assert!(hashes.contains(&p), "a paused entry is never evicted");
    assert!(
        !hashes.contains(&a),
        "the next candidate is evicted instead"
    );
    assert!(torrent_dir(&server, p).join("p.mp4").exists());

    server.shutdown().await;
}

#[tokio::test]
async fn p18_playback_admission_drops_incomplete_prefetch() {
    let pack = TorrentBuilder::new("pack")
        .piece_len(8 * 1024)
        .file("pack/e1.mp4", content(20, 10 * 1024))
        .file("pack/e2.mp4", content(21, 10 * 1024))
        .file("pack/e3.mp4", content(22, 10 * 1024))
        .build();
    let h = pack.hash;
    let x = TorrentBuilder::new("x")
        .file("x/x.mp4", content(23, 100 * 1024))
        .build();
    let d = TorrentBuilder::new("d")
        .single(content(24, 50 * 1024))
        .build();
    let config = TestConfig {
        prefetch_episodes: 1,
        max_cache_bytes: 160 * 1024,
        idle_release_ms: 60_000,
        sources: vec![super::support::server::SourceSpec {
            name: Some("Test".to_string()),
            manifest_url: None,
            manifest: Some(serde_json::json!({
                "id": "test.addon",
                "name": "Test",
                "resources": ["stream", "meta"],
                "types": ["series", "anime"]
            })),
        }],
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![complete(
                x.hash,
                "x.mp4",
                100 * 1024,
                origin("movie", "tt900"),
                2,
            )],
            ..TestSeed::default()
        },
    )
    .await;
    seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    let x_hash = seed_built(&server, &x);
    let d_hash = seed_built(&server, &d);

    server.addon().meta(
        "series",
        "tt123",
        serde_json::json!({
            "id": "tt123",
            "videos": [
                { "id": "tt123:1:1", "season": 1, "episode": 1 },
                { "id": "tt123:1:2", "season": 1, "episode": 2 },
            ]
        }),
    );
    for (episode, idx) in [(1u32, 0u32), (2, 1)] {
        server.addon().stream(
            "series",
            &format!("tt123:1:{episode}"),
            serde_json::json!([{ "name": "Test", "infoHash": h.to_string(), "fileIdx": idx }]),
        );
    }

    let e1_url = first_stream_url(&server, "tt123:1:1").await;
    let probe = server
        .client()
        .get(e1_url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().complete_file(h, FileIdx::new(0));
    assert_eq!(probe.bytes().await.unwrap().len(), 1);
    eventually(
        "E1 to become complete",
        || server.downloads(),
        |items| {
            items
                .iter()
                .any(|item| item.filename == "e1.mp4" && item.status == DownloadStatus::Complete)
        },
    )
    .await;

    let prime = descriptor(x_hash, FileChoice::LargestVideo, "movie", "tt900");
    let head = server
        .client()
        .head(server.play_url(&prime, None))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);

    let full = server.client().get(e1_url.as_str()).send().await.unwrap();
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    let _ = full.bytes().await.unwrap();
    eventually(
        "E2 to be prefetched",
        || server.downloads(),
        |items| {
            items
                .iter()
                .any(|item| item.filename == "e2.mp4" && item.prefetch)
        },
    )
    .await;

    let play = descriptor(d_hash, FileChoice::Exact(FileIdx::new(0)), "movie", "tt901");
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().arrive_all(d_hash);
    assert_eq!(response.bytes().await.unwrap().len(), 1);

    let items = server.downloads().await;
    let names: Vec<&str> = items.iter().map(|item| item.filename.as_str()).collect();
    assert!(
        !names.contains(&"e2.mp4"),
        "the incomplete prefetch is dropped"
    );
    assert!(names.contains(&"e1.mp4"));
    assert_eq!(
        items.iter().filter(|item| item.info_hash == x_hash).count(),
        1
    );
    assert!(
        server
            .fake()
            .deselect_calls(h)
            .iter()
            .any(|files| files.contains(&FileIdx::new(1)))
    );

    server.shutdown().await;
}

async fn first_stream_url(server: &TestServer, id: &str) -> String {
    let path = format!(
        "stream/series/{}.json",
        stremio_debrief::core::stremio::encode_uri_component(id)
    );
    let response = server.get(&path).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    body["streams"][0]["url"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn p18_prefetch_admission_keeps_protected_data() {
    let pack = TorrentBuilder::new("pack")
        .piece_len(8 * 1024)
        .file("pack/e1.mp4", content(30, 10 * 1024))
        .file("pack/e2.mp4", content(31, 10 * 1024))
        .file("pack/e3.mp4", content(32, 10 * 1024))
        .build();
    let h = pack.hash;
    let x = hash(0x7a);
    let e1_len = 10 * 1024u64;
    let x_len = 100 * 1024u64;
    let config = TestConfig {
        prefetch_episodes: 1,
        max_cache_bytes: x_len + e1_len + 10 * 1024 - 1,
        idle_release_ms: 60_000,
        sources: vec![super::support::server::SourceSpec {
            name: Some("Test".to_string()),
            manifest_url: None,
            manifest: Some(serde_json::json!({
                "id": "test.addon",
                "name": "Test",
                "resources": ["stream", "meta"],
                "types": ["series", "anime"]
            })),
        }],
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![
                entry(
                    h,
                    vec![cached_file(
                        0,
                        "e1.mp4",
                        e1_len,
                        origin("series", "tt123:1:1"),
                        Intent::Playback,
                        1,
                        FileProgress::Complete,
                    )],
                    RunState::Active,
                ),
                complete(x, "x.mp4", x_len, origin("series", "tt123:1:1"), 2),
            ],
            cursor: Some(cursor("tt123:1:1", h)),
            files: vec![
                (
                    h,
                    RelPath::parse("e1.mp4").unwrap(),
                    content(30, e1_len as usize),
                ),
                (
                    x,
                    RelPath::parse("x.mp4").unwrap(),
                    content(33, x_len as usize),
                ),
            ],
        },
    )
    .await;
    seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    server.addon().meta(
        "series",
        "tt123",
        serde_json::json!({
            "id": "tt123",
            "videos": [
                { "id": "tt123:1:1", "season": 1, "episode": 1 },
                { "id": "tt123:1:2", "season": 1, "episode": 2 },
            ]
        }),
    );
    server.addon().stream(
        "series",
        "tt123:1:2",
        serde_json::json!([{ "name": "Test", "infoHash": h.to_string(), "fileIdx": 1 }]),
    );

    let play = descriptor(h, FileChoice::Exact(FileIdx::new(0)), "series", "tt123:1:1");
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let _ = response.bytes().await.unwrap();

    eventually(
        "the prefetch to ask for E2 streams",
        || async {
            server
                .addon()
                .requests()
                .iter()
                .filter(|request| request.path.contains("tt123%3A1%3A2"))
                .count()
        },
        |count| *count > 0,
    )
    .await;
    assert_absent(
        "the E2 entry",
        || server.downloads(),
        |items| items.iter().any(|item| item.filename == "e2.mp4"),
    )
    .await;
    assert!(
        server
            .fake()
            .select_calls(h)
            .iter()
            .all(|files| !files.contains(&FileIdx::new(1)))
    );
    let items = server.downloads().await;
    let hashes: Vec<InfoHash> = items.iter().map(|item| item.info_hash).collect();
    assert!(hashes.contains(&x));
    assert!(hashes.contains(&h));

    server.shutdown().await;
}

#[tokio::test]
async fn p19_low_disk_maintenance_evicts() {
    let probe = Arc::new(AtomicU64::new(1_000_000));
    let a = hash(0xaa);
    let config = TestConfig {
        min_free_bytes: 1000,
        free_space: Some(probe.clone()),
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![complete(a, "a.mp4", 10_000, origin("movie", "tt140"), 1)],
            files: vec![(a, RelPath::parse("a.mp4").unwrap(), content(40, 10_000))],
            ..TestSeed::default()
        },
    )
    .await;

    probe.store(0, Ordering::SeqCst);
    eventually(
        "the complete entry to be evicted for low disk",
        || server.downloads(),
        |items| items.iter().all(|item| item.info_hash != a),
    )
    .await;
    assert!(!torrent_dir(&server, a).exists());

    server.shutdown().await;
}

#[tokio::test]
async fn p19_low_disk_marks_nodisk_and_stops() {
    let probe = Arc::new(AtomicU64::new(1_000_000));
    let b = TorrentBuilder::new("b")
        .piece_len(8 * 1024)
        .single(content(41, 16 * 1024))
        .build();
    let config = TestConfig {
        min_free_bytes: 1000,
        free_space: Some(probe.clone()),
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;
    seed_built(&server, &b);
    server.place_torrent(&b).await;
    let play = descriptor(b.hash, FileChoice::Exact(FileIdx::new(0)), "movie", "tt141");
    let response = server
        .client()
        .get(server.play_url(&play, None))
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    drop(response);

    probe.store(0, Ordering::SeqCst);
    let items = eventually(
        "the entry to fail with noDisk",
        || server.downloads(),
        |items| {
            items.iter().any(|item| {
                item.status == DownloadStatus::Error && item.error.as_deref() == Some("noDisk")
            })
        },
    )
    .await;
    assert_eq!(items.len(), 1);
    eventually(
        "the backend to be stopped",
        || async { server.fake().stopped(b.hash) },
        |stopped| *stopped,
    )
    .await;

    server.shutdown().await;
}
