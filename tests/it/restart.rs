use serde_json::Value;
use stremio_debrief::core::Timestamp;
use stremio_debrief::core::cache::{
    ByteSize, CachedFile, FileProgress, Intent, Origin, PeerHints, TorrentEntry,
};
use stremio_debrief::core::prefetch::PlaybackCursor;
use stremio_debrief::core::stremio::{
    ContentId, ContentRef, Episode, ImdbId, SourceId, StremioType,
};
use stremio_debrief::core::torrent::{
    ByteLen, FileChoice, FileIdx, InfoHash, MediaType, RelPath, TorrentRef,
};
use stremio_debrief::service::DownloadStatus;
use stremio_debrief::store::Store;

use super::support::fake_backend::SeedTorrent;
use super::support::server::{TestConfig, TestSeed, TestServer, eventually};
use super::support::torrent_builder::{TorrentBuilder, content};

fn descriptor(
    hash: InfoHash,
    idx: u32,
    filename: &str,
) -> stremio_debrief::core::stremio::PlayDescriptor {
    stremio_debrief::core::stremio::PlayDescriptor {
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

fn seed_of(built: &super::support::torrent_builder::BuiltTorrent) -> SeedTorrent {
    SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    }
}

fn cached(
    idx: u32,
    path: &str,
    len: u64,
    progress: FileProgress,
    intent: Intent,
    content: ContentRef,
) -> CachedFile {
    CachedFile {
        idx: FileIdx::new(idx),
        path: RelPath::parse(path).unwrap(),
        len: ByteLen::new(len).unwrap(),
        media: MediaType::from_path(std::path::Path::new(path)),
        origin: Origin {
            content,
            source: SourceId::new("mock"),
        },
        intent,
        last_access: Timestamp::from_millis(1),
        added_at: Timestamp::from_millis(1),
        progress,
        paused_downloaded: ByteSize::new(0),
    }
}

fn entry(hash: InfoHash, files: Vec<CachedFile>) -> TorrentEntry {
    TorrentEntry::restore(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        stremio_debrief::core::cache::RunState::Active,
        files,
    )
    .unwrap()
}

#[tokio::test]
async fn p15_restart_resumes_and_paused_stays() {
    let video = content(31, 96 * 1024);
    let extra = content(32, 32 * 1024);
    let built = TorrentBuilder::new("restart")
        .piece_len(16 * 1024)
        .file("restart/video.mp4", video.clone())
        .file("restart/extra.mp4", extra.clone())
        .build();
    let config = TestConfig::default();
    let server = TestServer::start(config.clone()).await;
    let hash = server.fake().seed(seed_of(&built));
    server.place_torrent(&built).await;

    let playing = server
        .client()
        .get(server.play_url(&descriptor(hash, 0, "video.mp4"), None))
        .send()
        .await
        .unwrap();
    assert_eq!(playing.status(), reqwest::StatusCode::OK);
    server.fake().arrive_pieces(hash, 1);
    drop(playing);

    let selects = server.fake().select_calls(hash).len();
    let server = server.restart(config.clone()).await;
    eventually(
        "the startup ensure selects the file again",
        || async { server.fake().select_calls(hash).len() },
        |count| *count > selects,
    )
    .await;

    server.fake().arrive_all(hash);
    eventually(
        "the download completes after the restart",
        || async { server.downloads().await },
        |items| {
            items
                .iter()
                .any(|item| item.status == DownloadStatus::Complete)
        },
    )
    .await;
    let downloaded = tokio::fs::read(
        server
            .cache_dir()
            .join(hash.to_string())
            .join("restart/video.mp4"),
    )
    .await
    .unwrap();
    assert_eq!(downloaded, video);

    let pause = server.post(&format!("torrents/{hash}/pause")).await;
    assert_eq!(pause.status(), reqwest::StatusCode::SEE_OTHER);
    let ensures = server.fake().ensure_calls(hash);
    let selects = server.fake().select_calls(hash).len();
    let server = server.restart(config).await;
    let downloads = server.downloads().await;
    assert!(downloads.iter().all(|item| item.paused));
    assert_eq!(server.fake().ensure_calls(hash), ensures);
    assert_eq!(server.fake().select_calls(hash).len(), selects);
    let refused = server
        .client()
        .get(server.play_url(&descriptor(hash, 1, "extra.mp4"), None))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    server.shutdown().await;
}

#[tokio::test]
async fn p16_metadata_timeout_and_startup_retry() {
    let config = TestConfig {
        metadata_timeout_ms: 100,
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;
    let built = TorrentBuilder::new("never")
        .single(content(33, 10_000))
        .build();
    let layout = stremio_debrief::core::torrent::parse_torrent_file(&built.bytes)
        .unwrap()
        .layout;
    let hash = built.hash;
    server
        .fake()
        .register_without_metadata(hash, layout, content(33, 10_000));
    server.fake().never_metadata(hash);
    let partial = server
        .cache_dir()
        .join(hash.to_string())
        .join("partial.bin");
    tokio::fs::create_dir_all(partial.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&partial, b"partial").await.unwrap();

    let response = server
        .client()
        .get(server.play_url(&descriptor(hash, 0, "never.mp4"), None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "Could not obtain torrent metadata. Try another source."
    );
    assert!(
        server.fake().remove_calls().contains(&(hash, false)),
        "the timed-out torrent is removed without deleting data"
    );
    assert_eq!(tokio::fs::read(&partial).await.unwrap(), b"partial");
    assert!(server.downloads().await.is_empty());
    server.shutdown().await;

    let config = TestConfig {
        metadata_timeout_ms: 100,
        ..TestConfig::default()
    };
    let retried = TorrentBuilder::new("retry.mp4")
        .single(content(34, 4000))
        .build();
    let seed = TestSeed {
        entries: vec![entry(
            retried.hash,
            vec![cached(
                0,
                "retry.mp4",
                4000,
                FileProgress::Downloading,
                Intent::Playback,
                ContentRef {
                    kind: StremioType::parse("movie").unwrap(),
                    id: "tt6000".parse::<ContentId>().unwrap(),
                },
            )],
        )],
        cursor: None,
        files: Vec::new(),
    };
    let server = TestServer::start_seeded(config, seed).await;
    eventually(
        "the startup ensure fails with a metadata timeout",
        || async { server.downloads().await },
        |items| {
            items.iter().any(|item| {
                item.status == DownloadStatus::Error
                    && item.error.as_deref() == Some("metadataTimeout")
            })
        },
    )
    .await;
    assert_eq!(server.fake().ensure_calls(retried.hash), 1);
    assert!(server.fake().status_of(retried.hash).is_none());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(server.fake().ensure_calls(retried.hash), 1);
    assert!(server.fake().status_of(retried.hash).is_none());
    server.shutdown().await;
}

#[tokio::test]
async fn p23_obsolete_and_disabled_prefetch() {
    let cursor = PlaybackCursor {
        kind: StremioType::parse("series").unwrap(),
        episode: Episode {
            series: ImdbId::parse("tt1234567").unwrap(),
            season: 1,
            number: 1,
        },
        hash: "aa".repeat(20).parse().unwrap(),
        source: SourceId::new("mock"),
        metadata_source: None,
    };
    let content_ref = ContentRef {
        kind: StremioType::parse("series").unwrap(),
        id: "tt1234567:1:3".parse::<ContentId>().unwrap(),
    };
    let complete_hash: InfoHash = "33".repeat(20).parse().unwrap();
    let incomplete_hash: InfoHash = "44".repeat(20).parse().unwrap();
    let parent = cursor.episode.clone();

    let config = TestConfig {
        prefetch_episodes: 1,
        ..TestConfig::default()
    };
    let seed = TestSeed {
        entries: vec![
            entry(
                complete_hash,
                vec![cached(
                    0,
                    "e3/video.mp4",
                    1000,
                    FileProgress::Complete,
                    Intent::Prefetch {
                        parent: parent.clone(),
                    },
                    content_ref.clone(),
                )],
            ),
            entry(
                incomplete_hash,
                vec![cached(
                    0,
                    "e4/video.mp4",
                    1000,
                    FileProgress::Downloading,
                    Intent::Prefetch { parent },
                    content_ref,
                )],
            ),
        ],
        cursor: Some(cursor.clone()),
        files: Vec::new(),
    };
    let server = TestServer::start_seeded(config, seed).await;

    let disabled = TestConfig {
        prefetch_episodes: 0,
        ..TestConfig::default()
    };
    let server = server.restart(disabled).await;

    let downloads = server.downloads().await;
    let kept = downloads
        .iter()
        .find(|item| item.info_hash == complete_hash)
        .expect("a complete prefetch is kept");
    assert!(!kept.prefetch);
    assert_eq!(kept.status, DownloadStatus::Complete);
    assert!(
        !downloads
            .iter()
            .any(|item| item.info_hash == incomplete_hash)
    );

    let store = Store::open(&server.db_path()).await.unwrap();
    assert_eq!(store.load_cursor().await.unwrap(), Some(cursor));
    assert!(
        store
            .load_torrents()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.hash() != incomplete_hash)
    );
    drop(store);
    server.shutdown().await;
}
