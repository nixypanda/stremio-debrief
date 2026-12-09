use std::path::Path;

use serde_json::{Value, json};
use stremio_debrief::core::Timestamp;
use stremio_debrief::core::cache::{
    ByteSize, CachedFile, FileFailure, FileProgress, Intent, Origin, PeerHints, RunState,
    TorrentEntry,
};
use stremio_debrief::core::stremio::{ContentId, ContentRef, SourceId, StremioType};
use stremio_debrief::core::torrent::{ByteLen, FileChoice, FileIdx, InfoHash, MediaType, RelPath};
use stremio_debrief::service::DownloadStatus;
use stremio_debrief::store::Store;

use super::support::fake_backend::SeedTorrent;
use super::support::mock_addon::MockAddon;
use super::support::server::{SourceSpec, TestConfig, TestSeed, TestServer, eventually};
use super::support::torrent_builder::{TorrentBuilder, content};

fn descriptor(
    hash: InfoHash,
    idx: u32,
    filename: &str,
) -> stremio_debrief::core::stremio::PlayDescriptor {
    stremio_debrief::core::stremio::PlayDescriptor {
        torrent: stremio_debrief::core::torrent::TorrentRef {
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

fn seed_of(built: &super::support::torrent_builder::BuiltTorrent) -> SeedTorrent {
    SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    }
}

fn file(path: &str, len: u64, progress: FileProgress, paused_downloaded: u64) -> CachedFile {
    CachedFile {
        idx: FileIdx::new(0),
        path: RelPath::parse(path).unwrap(),
        len: ByteLen::new(len).unwrap(),
        media: MediaType::from_path(Path::new(path)),
        origin: Origin {
            content: ContentRef {
                kind: StremioType::parse("movie").unwrap(),
                id: "tt5000".parse::<ContentId>().unwrap(),
            },
            source: SourceId::new("mock"),
        },
        intent: Intent::Playback,
        last_access: Timestamp::from_millis(1),
        added_at: Timestamp::from_millis(1),
        progress,
        paused_downloaded: ByteSize::new(paused_downloaded),
    }
}

fn entry(hash: InfoHash, files: Vec<CachedFile>, paused: bool) -> TorrentEntry {
    let entry = TorrentEntry::restore(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        RunState::Active,
        files,
    )
    .unwrap();
    if paused { entry.pause() } else { entry }
}

#[tokio::test]
async fn p02_post_origin_and_hash_case() {
    let server = TestServer::start(TestConfig::default()).await;
    let hash = "a".repeat(40);

    let foreign = server
        .post_origin(&format!("torrents/{hash}/pause"), "https://evil.example")
        .await;
    assert_eq!(foreign.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        foreign.json::<Value>().await.unwrap(),
        json!({ "error": "Invalid source." })
    );

    let uppercase = server
        .post(&format!("torrents/{}/pause", hash.to_uppercase()))
        .await;
    assert_eq!(uppercase.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        uppercase.json::<Value>().await.unwrap(),
        json!({ "error": "Invalid torrent." })
    );

    let wrong_token = server
        .client()
        .post(format!(
            "{}/wrong-token-0123456789abcdef/torrents/{hash}/pause",
            server.base_url()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_token.status(), reqwest::StatusCode::NOT_FOUND);

    let get_control = server.get(&format!("torrents/{hash}/pause")).await;
    assert_eq!(
        get_control.status(),
        reqwest::StatusCode::METHOD_NOT_ALLOWED
    );
    server.shutdown().await;
}

#[tokio::test]
async fn p13_pause_resume() {
    let video = content(13, 96 * 1024);
    let extra = content(14, 32 * 1024);
    let built = TorrentBuilder::new("pause")
        .piece_len(16 * 1024)
        .file("pause/video.mp4", video.clone())
        .file("pause/extra.mp4", extra.clone())
        .build();
    let config = TestConfig::default();
    let server = TestServer::start(config.clone()).await;
    let hash = server.fake().seed(seed_of(&built));
    server.place_torrent(&built).await;
    let first = descriptor(hash, 0, "video.mp4");
    let second = descriptor(hash, 1, "extra.mp4");

    server.fake().complete_file(hash, FileIdx::new(0));
    let playing = server
        .client()
        .get(server.play_url(&first, None))
        .send()
        .await
        .unwrap();
    assert_eq!(playing.status(), reqwest::StatusCode::OK);
    assert_eq!(playing.bytes().await.unwrap().as_ref(), video.as_slice());

    server.fake().hold_pieces(hash);
    let probing = server
        .client()
        .get(server.play_url(&second, None))
        .header(axum::http::header::RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probing.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let busy = server.post(&format!("torrents/{hash}/pause")).await;
    assert_eq!(busy.status(), reqwest::StatusCode::CONFLICT);
    assert!(
        busy.text()
            .await
            .unwrap()
            .contains("This torrent is actively streaming. Stop playback before pausing it.")
    );

    drop(probing);
    let paused = eventually(
        "the idle torrent pauses",
        || async { server.post(&format!("torrents/{hash}/pause")).await },
        |response| response.status() == reqwest::StatusCode::SEE_OTHER,
    )
    .await;
    assert_eq!(paused.status(), reqwest::StatusCode::SEE_OTHER);
    assert!(server.fake().stop_calls(hash) >= 1);
    let downloads = server.downloads().await;
    assert_eq!(downloads.len(), 2);
    assert!(downloads.iter().all(|item| item.paused));
    assert!(
        server
            .cache_dir()
            .join(hash.to_string())
            .join("pause/video.mp4")
            .exists()
    );

    let cached = server
        .client()
        .get(server.play_url(&first, None))
        .send()
        .await
        .unwrap();
    assert_eq!(cached.status(), reqwest::StatusCode::OK);
    assert_eq!(cached.bytes().await.unwrap().as_ref(), video.as_slice());

    let refused = server
        .client()
        .get(server.play_url(&second, None))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"],
        "This torrent is paused. Resume it from the dashboard before playing an incomplete file."
    );

    let ensures = server.fake().ensure_calls(hash);
    let server = server.restart(config).await;
    let downloads = server.downloads().await;
    assert!(downloads.iter().all(|item| item.paused));
    assert_eq!(server.fake().ensure_calls(hash), ensures);

    let refused = server
        .client()
        .get(server.play_url(&second, None))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);

    let resumed = server.post(&format!("torrents/{hash}/resume")).await;
    assert_eq!(resumed.status(), reqwest::StatusCode::SEE_OTHER);
    assert!(
        server
            .fake()
            .select_calls(hash)
            .iter()
            .any(|files| files.contains(&FileIdx::new(1)))
    );
    server.fake().release_pieces(hash);
    server.fake().arrive_all(hash);
    eventually(
        "the resumed download completes",
        || async { server.downloads().await },
        |items| {
            items
                .iter()
                .all(|item| item.status == DownloadStatus::Complete)
        },
    )
    .await;
    let extra_bytes = tokio::fs::read(
        server
            .cache_dir()
            .join(hash.to_string())
            .join("pause/extra.mp4"),
    )
    .await
    .unwrap();
    assert_eq!(extra_bytes, extra);
    server.shutdown().await;
}

#[tokio::test]
async fn p14_evict() {
    let addon = MockAddon::start().await;
    let config = TestConfig {
        sources: vec![SourceSpec {
            name: Some("Mock".to_string()),
            manifest_url: Some(addon.manifest_url()),
            manifest: None,
        }],
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;

    let source = content(15, 64 * 1024);
    let built = TorrentBuilder::new("evict")
        .piece_len(16 * 1024)
        .file("evict/video.mp4", source.clone())
        .build();
    let hash = server.fake().seed(seed_of(&built));
    server.place_torrent(&built).await;
    server.fake().hold_pieces(hash);
    let playing = server
        .client()
        .get(server.play_url(&descriptor(hash, 0, "video.mp4"), None))
        .send()
        .await
        .unwrap();
    assert_eq!(playing.status(), reqwest::StatusCode::OK);

    let busy = server.post(&format!("torrents/{hash}/evict")).await;
    assert_eq!(busy.status(), reqwest::StatusCode::CONFLICT);

    server.fake().release_pieces(hash);
    server.fake().arrive_pieces(hash, 1);
    let partial = server
        .cache_dir()
        .join(hash.to_string())
        .join("evict/video.mp4");
    assert!(partial.exists());
    drop(playing);

    eventually(
        "the eviction runs",
        || async { server.post(&format!("torrents/{hash}/evict")).await },
        |response| response.status() == reqwest::StatusCode::SEE_OTHER,
    )
    .await;
    assert!(!server.cache_dir().join(hash.to_string()).exists());
    assert!(!server.torrent_path(hash).exists());
    assert!(server.downloads().await.is_empty());
    let store = Store::open(&server.db_path()).await.unwrap();
    assert!(store.load_torrents().await.unwrap().is_empty());

    addon.stream(
        "movie",
        "tt4000",
        json!([{ "name": "After evict", "infoHash": hash, "fileIdx": 0 }]),
    );
    let body: Value = server
        .get("stream/movie/tt4000.json")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["streams"][0]["name"],
        format!(
            "{} {}\nAfter evict",
            stremio_debrief::core::stremio::CACHE_NAME,
            stremio_debrief::core::stremio::DOWNLOAD_MARK
        )
    );

    let paused_source = content(16, 8192);
    let paused_built = TorrentBuilder::new("paused.mp4")
        .single(paused_source.clone())
        .build();
    let paused_hash = server.fake().seed(seed_of(&paused_built));
    server.fake().set_auto_complete(true);
    let probe = server
        .client()
        .get(server.play_url(&descriptor(paused_hash, 0, "paused.mp4"), None))
        .header(axum::http::header::RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(probe.bytes().await.unwrap().as_ref(), &paused_source[..1]);
    eventually(
        "the complete torrent pauses",
        || async { server.post(&format!("torrents/{paused_hash}/pause")).await },
        |response| response.status() == reqwest::StatusCode::SEE_OTHER,
    )
    .await;
    let evicted = server.post(&format!("torrents/{paused_hash}/evict")).await;
    assert_eq!(evicted.status(), reqwest::StatusCode::SEE_OTHER);
    assert!(!server.cache_dir().join(paused_hash.to_string()).exists());
    server.shutdown().await;
}

#[tokio::test]
async fn p26_downloads_json_shape() {
    let meta = TorrentBuilder::new("meta.mp4")
        .single(content(20, 5000))
        .build();
    let down = TorrentBuilder::new("down.mp4")
        .single(content(21, 9999))
        .build();
    let done = TorrentBuilder::new("done.mp4")
        .single(content(22, 3000))
        .build();
    let paused = TorrentBuilder::new("paused.mp4")
        .single(content(23, 2000))
        .build();
    let error = TorrentBuilder::new("error.mp4")
        .single(content(24, 1000))
        .build();

    let config = TestConfig {
        max_cache_bytes: 8 * 1024 * 1024,
        metadata_timeout_ms: 60_000,
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };

    let seed = TestSeed {
        entries: vec![
            entry(
                meta.hash,
                vec![file("meta.mp4", 5000, FileProgress::Downloading, 0)],
                false,
            ),
            entry(
                down.hash,
                vec![file("down.mp4", 9999, FileProgress::Downloading, 0)],
                false,
            ),
            entry(
                done.hash,
                vec![file("done.mp4", 3000, FileProgress::Complete, 0)],
                false,
            ),
            entry(
                paused.hash,
                vec![file("paused.mp4", 2000, FileProgress::Complete, 500)],
                true,
            ),
            entry(
                error.hash,
                vec![file(
                    "error.mp4",
                    1000,
                    FileProgress::Failed(FileFailure::Backend("boom".to_string())),
                    0,
                )],
                false,
            ),
        ],
        ..TestSeed::default()
    };
    let server = TestServer::start_seeded(config, seed).await;

    server.fake().seed(seed_of(&done));
    server.fake().complete_file(done.hash, FileIdx::new(0));
    server.fake().seed(seed_of(&down));
    server
        .fake()
        .set_file_progress(down.hash, FileIdx::new(0), 1234, false);
    server.fake().set_peers(down.hash, 3, 512);

    let body = eventually(
        "the download row appears",
        || async {
            server
                .get("downloads.json")
                .await
                .json::<Value>()
                .await
                .unwrap()
        },
        |body| {
            let items = body["downloads"].as_array().unwrap();
            items.iter().any(|item| {
                item["infoHash"] == down.hash.to_string() && item["status"] == "downloading"
            }) && items.iter().any(|item| {
                item["infoHash"] == meta.hash.to_string() && item["status"] == "metadata"
            })
        },
    )
    .await;

    let downloads = body["downloads"].as_array().unwrap();
    assert_eq!(downloads.len(), 5, "{body}");
    assert_eq!(body["cacheBytes"], 20999);
    assert_eq!(body["cacheLimitBytes"], 8 * 1024 * 1024);

    let expected_keys = [
        "bytes",
        "downloaded",
        "filename",
        "infoHash",
        "path",
        "paused",
        "peers",
        "prefetch",
        "progress",
        "speed",
        "status",
    ];
    for item in downloads {
        let keys: Vec<&str> = item
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .filter(|key| *key != "error")
            .collect();
        assert_eq!(keys, expected_keys, "{item}");
    }

    let find = |hash: InfoHash| {
        downloads
            .iter()
            .find(|item| item["infoHash"] == hash.to_string())
            .unwrap()
    };

    let item = find(meta.hash);
    assert_eq!(item["status"], "metadata");
    assert!(item.get("error").is_none());
    assert_eq!(item["downloaded"], 0);
    assert_eq!(item["paused"], false);
    assert_eq!(item["prefetch"], false);

    let item = find(down.hash);
    assert_eq!(item["status"], "downloading");
    assert_eq!(item["downloaded"], 1234);
    assert!((item["progress"].as_f64().unwrap() - 1234.0 / 9999.0).abs() < 1e-9);
    assert_eq!(item["peers"], 3);
    assert_eq!(item["speed"], 512);
    assert_eq!(
        item["path"],
        server
            .cache_dir()
            .join(down.hash.to_string())
            .join("down.mp4")
            .to_str()
            .unwrap()
    );

    let item = find(done.hash);
    assert_eq!(item["status"], "complete");
    assert_eq!(item["downloaded"], 3000);
    assert_eq!(item["progress"], 1.0);

    let item = find(paused.hash);
    assert_eq!(item["status"], "paused");
    assert_eq!(item["paused"], true);
    assert_eq!(item["downloaded"], 2000);
    assert_eq!(item["progress"], 1.0);

    let item = find(error.hash);
    assert_eq!(item["status"], "error");
    assert_eq!(item["error"], "boom");

    let paused_response = server.post(&format!("torrents/{}/pause", down.hash)).await;
    assert_eq!(paused_response.status(), reqwest::StatusCode::SEE_OTHER);
    let body: Value = server.get("downloads.json").await.json().await.unwrap();
    let item = body["downloads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["infoHash"] == down.hash.to_string())
        .unwrap();
    assert_eq!(item["status"], "paused");
    assert_eq!(item["paused"], true);
    assert_eq!(item["downloaded"], 1234);
    server.shutdown().await;
}
