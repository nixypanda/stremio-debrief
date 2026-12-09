use std::time::Duration;

use axum::http::header::RANGE;
use stremio_debrief::core::cache::Origin;
use stremio_debrief::core::stremio::{
    ContentRef, PlayDescriptor, SourceId, StremioType, encode_uri_component,
};
use stremio_debrief::core::torrent::{FileChoice, FileIdx, InfoHash, TorrentRef};
use stremio_debrief::service::{DownloadItem, DownloadStatus};

use super::support::fake_backend::SeedTorrent;
use super::support::server::{SourceSpec, TestConfig, TestServer, eventually};
use super::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};

fn origin(kind: &str, id: &str) -> Origin {
    Origin {
        content: ContentRef {
            kind: StremioType::parse(kind).unwrap(),
            id: id.parse().unwrap(),
        },
        source: SourceId::new("test.addon"),
    }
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

fn seed_built(server: &TestServer, built: &BuiltTorrent) -> InfoHash {
    server.fake().seed(SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    })
}

fn pack() -> BuiltTorrent {
    TorrentBuilder::new("pack")
        .piece_len(16 * 1024)
        .file("pack/e1.mp4", content(80, 96 * 1024))
        .file("pack/e2.mp4", content(81, 96 * 1024))
        .file("pack/e3.mp4", content(82, 96 * 1024))
        .build()
}

fn prefetch_config(ahead: u8) -> TestConfig {
    TestConfig {
        prefetch_episodes: ahead,
        idle_release_ms: 60_000,
        sources: vec![SourceSpec {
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
    }
}

fn set_meta(server: &TestServer, videos: &[(u32, u32)]) {
    let videos: Vec<serde_json::Value> = videos
        .iter()
        .map(|(season, episode)| {
            serde_json::json!({
                "id": format!("tt123:{season}:{episode}"),
                "season": season,
                "episode": episode
            })
        })
        .collect();
    server.addon().meta(
        "series",
        "tt123",
        serde_json::json!({ "id": "tt123", "videos": videos }),
    );
}

fn set_stream(server: &TestServer, episode: u32, hash: InfoHash, idx: u32) {
    server.addon().stream(
        "series",
        &format!("tt123:1:{episode}"),
        serde_json::json!([{ "name": "Test", "infoHash": hash.to_string(), "fileIdx": idx }]),
    );
}

fn set_streams(server: &TestServer, episode: u32, streams: serde_json::Value) {
    server
        .addon()
        .stream("series", &format!("tt123:1:{episode}"), streams);
}

async fn first_stream_url(server: &TestServer, id: &str) -> String {
    let path = format!("stream/series/{}.json", encode_uri_component(id));
    let response = server.get(&path).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    body["streams"][0]["url"].as_str().unwrap().to_string()
}

fn stream_requests(server: &TestServer, id: &str) -> usize {
    let encoded = encode_uri_component(id);
    server
        .addon()
        .requests()
        .iter()
        .filter(|request| request.path.starts_with("/stream/") && request.path.contains(&encoded))
        .count()
}

fn meta_requests(server: &TestServer) -> usize {
    server
        .addon()
        .requests()
        .iter()
        .filter(|request| request.path == "/meta/series/tt123.json")
        .count()
}

fn find<'a>(items: &'a [DownloadItem], filename: &str) -> Option<&'a DownloadItem> {
    items.iter().find(|item| item.filename == filename)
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

async fn play(server: &TestServer, url: &str) -> Vec<u8> {
    let response = server.client().get(url).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    response.bytes().await.unwrap().to_vec()
}

#[tokio::test]
async fn p20_prefetch_happy_path() {
    let server = TestServer::start(prefetch_config(1)).await;
    server.fake().set_auto_complete(true);
    let pack = pack();
    let hash = seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    set_meta(&server, &[(1, 3), (1, 1), (1, 2)]);
    for episode in 1..=3u32 {
        set_stream(&server, episode, hash, episode - 1);
    }

    let url = first_stream_url(&server, "tt123:1:1").await;
    let probe = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(probe.bytes().await.unwrap().len(), 1);

    let played = play(&server, &url).await;
    assert_eq!(played.len(), 96 * 1024);
    eventually(
        "E2 to be prefetched",
        || server.downloads(),
        |items| {
            find(items, "e2.mp4")
                .is_some_and(|item| item.prefetch && item.status == DownloadStatus::Complete)
        },
    )
    .await;
    assert_absent(
        "the E3 stream request",
        || async { stream_requests(&server, "tt123:1:3") },
        |count| *count > 0,
    )
    .await;

    let second = first_stream_url(&server, "tt123:1:2").await;
    let played = play(&server, &second).await;
    assert_eq!(played.len(), 96 * 1024);
    eventually(
        "E2 to clear its flag and E3 to be prefetched",
        || server.downloads(),
        |items| {
            find(items, "e2.mp4")
                .is_some_and(|item| !item.prefetch && item.status == DownloadStatus::Complete)
                && find(items, "e3.mp4")
                    .is_some_and(|item| item.prefetch && item.status == DownloadStatus::Complete)
        },
    )
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn p21_prefetch_respects_pause() {
    let server = TestServer::start(prefetch_config(1)).await;
    server.fake().set_auto_complete(true);
    let pack = pack();
    let hash = seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    set_meta(&server, &[(1, 1), (1, 2), (1, 3)]);
    for episode in 1..=3u32 {
        set_stream(&server, episode, hash, episode - 1);
    }

    let url = first_stream_url(&server, "tt123:1:1").await;
    let probe = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(probe.bytes().await.unwrap().len(), 1);
    let _ = play(&server, &url).await;
    eventually(
        "E2 to be prefetched",
        || server.downloads(),
        |items| find(items, "e2.mp4").is_some_and(|item| item.prefetch),
    )
    .await;

    let pause = server.post(&format!("torrents/{hash}/pause")).await;
    assert_eq!(pause.status(), reqwest::StatusCode::SEE_OTHER);
    let selects = server.fake().select_calls(hash).len();

    let second = first_stream_url(&server, "tt123:1:2").await;
    let _ = play(&server, &second).await;
    eventually(
        "the meta request after the cursor move",
        || async { meta_requests(&server) },
        |count| *count >= 2,
    )
    .await;
    assert_absent(
        "the E3 entry",
        || server.downloads(),
        |items| find(items, "e3.mp4").is_some(),
    )
    .await;
    assert_eq!(
        server.fake().select_calls(hash).len(),
        selects,
        "prefetch never resumes a paused torrent"
    );
    assert!(server.fake().stopped(hash));
    assert!(server.downloads().await.iter().all(|item| item.paused));

    let resume = server.post(&format!("torrents/{hash}/resume")).await;
    assert_eq!(resume.status(), reqwest::StatusCode::SEE_OTHER);
    eventually(
        "E3 to be prefetched after resume",
        || server.downloads(),
        |items| {
            find(items, "e3.mp4")
                .is_some_and(|item| item.prefetch && item.status == DownloadStatus::Complete)
        },
    )
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn p22_probes_do_not_move_the_cursor() {
    let server = TestServer::start(prefetch_config(1)).await;
    server.fake().set_auto_complete(true);
    let pack = pack();
    let hash = seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    set_meta(&server, &[(1, 1), (1, 2)]);
    for episode in 1..=2u32 {
        set_stream(&server, episode, hash, episode - 1);
    }

    let url = first_stream_url(&server, "tt123:1:1").await;
    let probe = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(probe.bytes().await.unwrap().len(), 1);
    eventually(
        "the probe to finish downloading E1",
        || server.downloads(),
        |items| find(items, "e1.mp4").is_some_and(|item| item.status == DownloadStatus::Complete),
    )
    .await;
    assert_eq!(meta_requests(&server), 0, "a probe records no playback");

    let _ = play(&server, &url).await;
    eventually(
        "the meta request after meaningful playback",
        || async { meta_requests(&server) },
        |count| *count >= 1,
    )
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn p23_switching_cancels_obsolete_prefetch() {
    let server = TestServer::start(prefetch_config(1)).await;
    let pack = pack();
    let hash = seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    let movie = TorrentBuilder::new("movie")
        .single(content(83, 32 * 1024))
        .build();
    let movie_hash = seed_built(&server, &movie);
    server.place_torrent(&movie).await;
    set_meta(&server, &[(1, 1), (1, 2)]);
    set_stream(&server, 1, hash, 0);
    set_stream(&server, 2, hash, 1);

    let url = first_stream_url(&server, "tt123:1:1").await;
    let probe = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().complete_file(hash, FileIdx::new(0));
    assert_eq!(probe.bytes().await.unwrap().len(), 1);
    eventually(
        "E1 to become complete",
        || server.downloads(),
        |items| find(items, "e1.mp4").is_some_and(|item| item.status == DownloadStatus::Complete),
    )
    .await;
    let _ = play(&server, &url).await;
    eventually(
        "E2 to be prefetched",
        || server.downloads(),
        |items| find(items, "e2.mp4").is_some_and(|item| item.prefetch),
    )
    .await;
    assert_eq!(stream_requests(&server, "tt123:1:2"), 1);

    let movie_play = descriptor(
        movie_hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt500",
    );
    let response = server
        .client()
        .get(server.play_url(&movie_play, None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    server.fake().complete_file(movie_hash, FileIdx::new(0));
    let _ = response.bytes().await.unwrap();

    eventually(
        "the obsolete prefetch to be dropped",
        || server.downloads(),
        |items| find(items, "e2.mp4").is_none(),
    )
    .await;
    assert!(
        server
            .fake()
            .deselect_calls(hash)
            .iter()
            .any(|files| files.contains(&FileIdx::new(1))),
        "the obsolete file is deselected in the backend"
    );
    assert_eq!(
        stream_requests(&server, "tt123:1:2"),
        1,
        "the obsolete prefetch is not re-added"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn p24_candidate_preference() {
    let server = TestServer::start(prefetch_config(1)).await;
    server.fake().set_auto_complete(true);
    let pack = pack();
    let hash = seed_built(&server, &pack);
    server.place_torrent(&pack).await;
    let other = TorrentBuilder::new("other")
        .single(content(84, 48 * 1024))
        .build();
    let other_hash = seed_built(&server, &other);
    server.place_torrent(&other).await;
    set_meta(&server, &[(1, 1), (1, 2), (1, 3)]);
    set_stream(&server, 1, hash, 0);

    set_streams(
        &server,
        2,
        serde_json::json!([
            { "name": "Other", "infoHash": other_hash.to_string(), "fileIdx": 0 },
            { "name": "SameHash", "infoHash": hash.to_string(), "fileIdx": 1 }
        ]),
    );

    let url = first_stream_url(&server, "tt123:1:1").await;
    let probe = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(probe.bytes().await.unwrap().len(), 1);
    let _ = play(&server, &url).await;
    eventually(
        "E2 to be prefetched from the same hash",
        || server.downloads(),
        |items| {
            find(items, "e2.mp4").is_some_and(|item| {
                item.info_hash == hash && item.prefetch && item.status == DownloadStatus::Complete
            })
        },
    )
    .await;
    assert!(server.fake().select_calls(other_hash).is_empty());

    set_streams(
        &server,
        3,
        serde_json::json!([
            { "name": "BadIdx", "infoHash": hash.to_string(), "fileIdx": 99 },
            { "name": "Fallback", "infoHash": other_hash.to_string(), "fileIdx": 0 }
        ]),
    );
    let second = first_stream_url(&server, "tt123:1:2").await;
    let _ = play(&server, &second).await;
    eventually(
        "E3 to fall back to the same source",
        || server.downloads(),
        |items| {
            items.iter().any(|item| {
                item.info_hash == other_hash
                    && item.prefetch
                    && item.status == DownloadStatus::Complete
            })
        },
    )
    .await;
    assert!(
        server
            .fake()
            .select_calls(hash)
            .iter()
            .all(|files| !files.contains(&FileIdx::new(99)))
    );

    server.shutdown().await;
}
