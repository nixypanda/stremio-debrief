use std::path::Path;
use std::time::Duration;

use axum::http::Method;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use sha2::{Digest, Sha256};
use stremio_debrief::backend::BackendError;
use stremio_debrief::core::Timestamp;
use stremio_debrief::core::cache::{
    ByteSize, CachedFile, FileProgress, Intent, Origin, PeerHints, RunState, TorrentEntry,
};

use stremio_debrief::core::torrent::{ByteLen, FileChoice, FileIdx, InfoHash, MediaType, RelPath};
use stremio_debrief::service::{DownloadStatus, PlayBody};

use super::support::fake_backend::FakeMethod;
use super::support::server::{
    TestConfig, TestSeed, TestServer, descriptor, eventually, origin, seed_built,
};
use super::support::torrent_builder::{TorrentBuilder, content};

fn seeded_entry(
    hash: InfoHash,
    idx: u32,
    path: &str,
    len: u64,
    origin: Origin,
    progress: FileProgress,
    run: RunState,
) -> TorrentEntry {
    let file = CachedFile {
        idx: FileIdx::new(idx),
        path: RelPath::parse(path).unwrap(),
        len: ByteLen::new(len).unwrap(),
        media: MediaType::from_path(Path::new(path)),
        origin,
        intent: Intent::Playback,
        last_access: Timestamp::from_millis(1),
        added_at: Timestamp::from_millis(1),
        progress,
        paused_downloaded: ByteSize::new(0),
    };
    let entry = TorrentEntry::new(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        file,
    );
    match run {
        RunState::Paused => entry.pause(),
        RunState::Active => entry,
    }
}

async fn body_exact(response: reqwest::Response, expected: &[u8]) {
    let bytes = response.bytes().await.unwrap();
    assert_eq!(bytes.as_ref(), expected);
}

#[tokio::test]
async fn p07_cold_play_head_ranges_and_selection() {
    let server = TestServer::start(TestConfig::default()).await;
    let video = content(11, 32 * 1024);
    let note = content(12, 8 * 1024);
    let built = TorrentBuilder::new("pack")
        .piece_len(16 * 1024)
        .file("pack/video.mp4", video.clone())
        .file("pack/note.txt", note.clone())
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100001",
    );
    let url = server.play_url(&descriptor, None);

    let head = server.client().head(url.as_str()).send().await.unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);
    assert_eq!(
        head.headers()[CONTENT_LENGTH].to_str().unwrap(),
        video.len().to_string()
    );
    assert!(server.downloads().await.is_empty(), "HEAD creates no entry");

    let invalid = server
        .client()
        .get(url.as_str())
        .header(RANGE, format!("bytes={}-", video.len()))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        invalid.headers()[CONTENT_RANGE].to_str().unwrap(),
        format!("bytes */{}", video.len())
    );
    assert!(
        server.downloads().await.is_empty(),
        "an invalid range creates no entry"
    );

    let mut probe = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().arrive_pieces(hash, 1);
    let first = probe.chunk().await.unwrap().unwrap();
    assert_eq!(first.as_ref(), &video[..1]);

    let items = eventually(
        "the probe entry",
        || server.downloads(),
        |items| items.len() == 1,
    )
    .await;
    assert_eq!(items[0].status, DownloadStatus::Downloading);
    assert_eq!(items[0].bytes, video.len() as u64);
    assert_eq!(
        server.fake().select_calls(hash),
        vec![vec![FileIdx::new(0)]]
    );
    let written = server.fake().files_on_disk();
    assert!(
        written.iter().all(|(path, _)| !path.ends_with("note.txt")),
        "only the selected file is downloaded: {written:?}"
    );
    assert!(!written.is_empty());

    server.shutdown().await;
}

#[tokio::test]
async fn p08_stream_while_downloading_and_rename() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(21, 96 * 1024);
    let built = TorrentBuilder::new("movie")
        .piece_len(16 * 1024)
        .file("movie/video.mp4", data.clone())
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    server.fake().incomplete_ext(hash, true);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100002",
    );
    let url = server.play_url(&descriptor, None);

    let mut response = server.client().get(url.as_str()).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let mut received = Vec::new();
    for _ in 0..6 {
        server.fake().arrive_pieces(hash, 1);
        let chunk = response.chunk().await.unwrap().unwrap();
        let start = received.len();
        assert_eq!(
            chunk.as_ref(),
            &data[start..start + chunk.len()],
            "chunk at {start} carries the next bytes"
        );
        received.extend_from_slice(&chunk);
    }
    assert_eq!(received, data);
    assert_eq!(
        Sha256::digest(&received).as_slice(),
        Sha256::digest(&data).as_slice()
    );

    let root = server.cache_dir().join(hash.to_string()).join("movie");
    assert!(root.join("video.mp4").exists(), "the last piece renames");
    assert!(!root.join("video.mp4.!qB").exists());

    server.shutdown().await;
}

#[tokio::test]
async fn p09_disconnect_continues_download() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(31, 64 * 1024);
    let built = TorrentBuilder::new("movie")
        .piece_len(16 * 1024)
        .file("movie/video.mp4", data.clone())
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100003",
    );
    let url = server.play_url(&descriptor, None);

    let mut response = server.client().get(url.as_str()).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    server.fake().arrive_pieces(hash, 1);
    let first = response.chunk().await.unwrap().unwrap();
    assert_eq!(first.as_ref(), &data[..first.len()]);
    drop(response);

    server.fake().arrive_all(hash);
    eventually(
        "the detached download to complete",
        || server.downloads(),
        |items| {
            items
                .iter()
                .any(|item| item.status == DownloadStatus::Complete)
        },
    )
    .await;

    let path = server
        .cache_dir()
        .join(hash.to_string())
        .join("movie/video.mp4");
    assert_eq!(std::fs::read(path).unwrap(), data);
    assert_eq!(server.fake().stop_calls(hash), 0);
    assert!(server.fake().removed().is_empty());

    server.shutdown().await;
}

#[tokio::test]
async fn p09_aborted_play_shares_the_ensure() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(32, 32 * 1024);
    let built = TorrentBuilder::new("magnet").single(data.clone()).build();
    let hash = seed_built(&server, &built);
    server.fake().hold_metadata(hash);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100004",
    );
    let url = server.play_url(&descriptor, None);

    let client = server.client().clone();
    let aborted_url = url.clone();
    let aborted = tokio::spawn(async move { client.get(aborted_url.as_str()).send().await });
    eventually(
        "the ensure to poll for metadata",
        || async { server.fake().metadata_polls(hash) },
        |polls| *polls > 0,
    )
    .await;
    aborted.abort();
    let _ = aborted.await;

    server.fake().release_metadata(hash);
    let second = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().arrive_pieces(hash, 1);
    let byte = second.bytes().await.unwrap();
    assert_eq!(byte.len(), 1);
    assert_eq!(server.fake().ensure_calls(hash), 1);

    let pause = format!("torrents/{hash}/pause");
    eventually(
        "pause without a leaked pending request",
        || server.post(&pause),
        |response| response.status() == reqwest::StatusCode::SEE_OTHER,
    )
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn s_metadata_first_poll_is_prompt() {
    let config = TestConfig {
        metadata_timeout_ms: 90_000,
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;
    let data = content(37, 32 * 1024);
    let built = TorrentBuilder::new("prompt").single(data.clone()).build();
    let hash = seed_built(&server, &built);
    server.fake().hold_metadata(hash);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100037",
    );
    let url = server.play_url(&descriptor, None);
    let client = server.client().clone();
    let pending = tokio::spawn(async move {
        client
            .get(url.as_str())
            .header(RANGE, "bytes=0-0")
            .send()
            .await
    });
    eventually(
        "the ensure to poll for metadata",
        || async { server.fake().metadata_polls(hash) },
        |polls| *polls > 0,
    )
    .await;
    server.fake().release_metadata(hash);
    let released = std::time::Instant::now();
    let mut response = pending.await.unwrap().unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().arrive_pieces(hash, 1);
    let first = response.chunk().await.unwrap().unwrap();
    assert_eq!(first.as_ref(), &data[..1]);
    assert!(
        released.elapsed() < Duration::from_millis(750),
        "the first byte after metadata became ready took {:?}",
        released.elapsed()
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn s_metadata_wait_does_not_spin_past_deadline() {
    let config = TestConfig {
        metadata_timeout_ms: 100,
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;
    let data = content(38, 32 * 1024);
    let built = TorrentBuilder::new("spin").single(data).build();
    let hash = seed_built(&server, &built);
    server.fake().hold_metadata(hash);
    server.fake().set_checking(hash, true);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100038",
    );
    let url = server.play_url(&descriptor, None);
    let client = server.client().clone();
    let pending = tokio::spawn(async move {
        client
            .get(url.as_str())
            .header(RANGE, "bytes=0-0")
            .send()
            .await
    });
    eventually(
        "the ensure to poll for metadata",
        || async { server.fake().metadata_polls(hash) },
        |polls| *polls > 0,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = server.fake().metadata_polls(hash);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let polls = server.fake().metadata_polls(hash) - before;
    assert!(
        polls < 10,
        "metadata was polled {polls} times in 500 ms past the deadline"
    );
    pending.abort();
    let _ = pending.await;
    server.shutdown().await;
}

#[tokio::test]
async fn p10_cached_play_with_backend_down() {
    let data = content(41, 40_000);
    let built = TorrentBuilder::new("cached").single(data.clone()).build();
    let hash = built.hash;
    let path = built.files[0].0.clone();
    let entry = seeded_entry(
        hash,
        0,
        &path,
        data.len() as u64,
        origin("movie", "tt0100010"),
        FileProgress::Complete,
        RunState::Paused,
    );
    let config = TestConfig {
        idle_release_ms: 60_000,
        ..TestConfig::default()
    };
    let server = TestServer::start_seeded(
        config,
        TestSeed {
            entries: vec![entry],
            files: vec![(hash, RelPath::parse(&path).unwrap(), data.clone())],
            ..TestSeed::default()
        },
    )
    .await;
    server
        .fake()
        .fail_all(Some(BackendError::Unavailable("backend down".into())));
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100010",
    );
    let url = server.play_url(&descriptor, None);

    let head = server.client().head(url.as_str()).send().await.unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);
    assert_eq!(
        head.headers()[CONTENT_LENGTH].to_str().unwrap(),
        data.len().to_string()
    );

    let ranged = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=100-199")
        .send()
        .await
        .unwrap();
    assert_eq!(ranged.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        ranged.headers()[CONTENT_RANGE].to_str().unwrap(),
        format!("bytes 100-199/{}", data.len())
    );
    body_exact(ranged, &data[100..200]).await;

    let suffix = server
        .client()
        .get(url.as_str())
        .header(RANGE, "bytes=-32")
        .send()
        .await
        .unwrap();
    assert_eq!(suffix.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    body_exact(suffix, &data[data.len() - 32..]).await;

    let full = server.client().get(url.as_str()).send().await.unwrap();
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    body_exact(full, &data).await;

    assert!(
        server
            .fake()
            .calls()
            .iter()
            .all(|call| call.hash != Some(hash)),
        "the direct path never contacts the backend"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn p11_invalid_cache_file_falls_back() {
    let missing_data = content(61, 20_000);
    let missing = TorrentBuilder::new("missing")
        .single(missing_data.clone())
        .build();
    let truncated_data = content(62, 20_000);
    let truncated = TorrentBuilder::new("truncated")
        .single(truncated_data.clone())
        .build();
    let linked_data = content(63, 20_000);
    let linked = TorrentBuilder::new("linked")
        .file("linked/real.mp4", linked_data.clone())
        .build();
    let stale_data = content(64, 20_000);
    let stale = TorrentBuilder::new("stale")
        .single(stale_data.clone())
        .build();

    let cases = [
        (&missing, missing_data, FileProgress::Complete),
        (&truncated, truncated_data.clone(), FileProgress::Complete),
        (&linked, linked_data.clone(), FileProgress::Complete),
        (&stale, stale_data.clone(), FileProgress::Downloading),
    ];
    let mut entries = Vec::new();
    let mut files = Vec::new();
    for (built, data, progress) in &cases {
        let path = match built.hash == linked.hash {
            true => "link.mp4".to_string(),
            false => built.files[0].0.clone(),
        };
        entries.push(seeded_entry(
            built.hash,
            0,
            &path,
            data.len() as u64,
            origin("movie", "tt0100011"),
            progress.clone(),
            RunState::Active,
        ));
        files.push((built.hash, RelPath::parse(&path).unwrap(), data.clone()));
    }
    let server = TestServer::start_seeded(
        TestConfig::default(),
        TestSeed {
            entries,
            files,
            ..TestSeed::default()
        },
    )
    .await;
    server.fake().set_auto_complete(true);

    std::fs::remove_file(
        server
            .cache_dir()
            .join(missing.hash.to_string())
            .join(&missing.files[0].0),
    )
    .unwrap();

    let truncated_path = server
        .cache_dir()
        .join(truncated.hash.to_string())
        .join(&truncated.files[0].0);
    std::fs::write(&truncated_path, &truncated_data[..truncated_data.len() / 2]).unwrap();

    let linked_path = server
        .cache_dir()
        .join(linked.hash.to_string())
        .join("link.mp4");
    std::fs::remove_file(&linked_path).unwrap();
    let outside = server.state_dir().join("outside.mp4");
    let mut outside_data = linked_data.clone();
    outside_data[0] ^= 0xff;
    std::fs::write(&outside, &outside_data).unwrap();
    std::os::unix::fs::symlink(&outside, &linked_path).unwrap();

    for (built, data, _) in &cases {
        seed_built(&server, built);
        let locate_before = server.fake().call_count(FakeMethod::Locate);
        let descriptor = descriptor(
            built.hash,
            FileChoice::Exact(FileIdx::new(0)),
            "movie",
            "tt0100011",
        );
        let response = server
            .client()
            .get(server.play_url(&descriptor, None))
            .header(RANGE, "bytes=0-0")
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::PARTIAL_CONTENT,
            "{} falls back instead of failing",
            built.name
        );
        let byte = response.bytes().await.unwrap();
        assert_eq!(
            byte.as_ref(),
            &data[..1],
            "{} serves the torrent",
            built.name
        );
        assert!(
            server.fake().call_count(FakeMethod::Locate) > locate_before,
            "{} took the backend path",
            built.name
        );
    }

    server.shutdown().await;
}

#[tokio::test]
async fn p12_largest_video_and_explicit_idx() {
    let server = TestServer::start(TestConfig::default()).await;
    let sample = content(51, 40 * 1024);
    let a = content(52, 10 * 1024);
    let b = content(53, 20 * 1024);
    let built = TorrentBuilder::new("pack")
        .piece_len(4 * 1024)
        .file("pack/sample.mp4", sample)
        .file("pack/a.mkv", a.clone())
        .file("pack/b.mp4", b.clone())
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;

    let largest = descriptor(hash, FileChoice::LargestVideo, "movie", "tt0100020");
    let head = server
        .client()
        .head(server.play_url(&largest, None))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);
    assert_eq!(
        head.headers()[CONTENT_LENGTH].to_str().unwrap(),
        b.len().to_string()
    );
    assert!(
        head.headers()[CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .ends_with("b.mp4")
    );

    let exact = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(1)),
        "movie",
        "tt0100020",
    );
    let head = server
        .client()
        .head(server.play_url(&exact, None))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);
    assert_eq!(
        head.headers()[CONTENT_LENGTH].to_str().unwrap(),
        a.len().to_string()
    );
    assert!(
        head.headers()[CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .ends_with("a.mkv")
    );

    server.shutdown().await;
}

#[tokio::test]
async fn s_stream_range_bytes_exact() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(71, 3 * 256 * 1024 + 4096);
    let built = TorrentBuilder::new("stream")
        .piece_len(32 * 1024)
        .file("stream/video.mp4", data.clone())
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    server.fake().set_streaming(true);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100030",
    );
    let url = server.play_url(&descriptor, None);
    let client = server.client();

    let mut response = client
        .get(url.as_str())
        .header(RANGE, "bytes=0-65535")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let mut received = Vec::new();
    while received.len() < 65536 {
        server.fake().arrive_pieces(hash, 1);
        let chunk = tokio::time::timeout(Duration::from_secs(5), response.chunk())
            .await
            .expect("a chunk per piece")
            .expect("the body")
            .expect("no error");
        received.extend_from_slice(&chunk);
    }
    assert_eq!(received, data[..65536]);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), response.chunk())
            .await
            .expect("the body ends")
            .expect("no error")
            .is_none(),
        "no bytes past end"
    );

    let debrief = server.debrief();
    let direct = debrief
        .open(descriptor, Some("bytes=1000-1999"), Method::GET)
        .await
        .unwrap();
    let PlayBody::Stream(direct_stream) = direct.body else {
        panic!("a GET streams");
    };
    let collected = tokio::time::timeout(
        Duration::from_secs(5),
        axum::body::to_bytes(axum::body::Body::new(direct_stream), usize::MAX),
    )
    .await
    .expect("the direct read finishes")
    .expect("the body");
    assert_eq!(collected.as_ref(), &data[1000..2000]);

    let middle = client
        .get(url.as_str())
        .header(RANGE, "bytes=12345-274496")
        .send()
        .await
        .unwrap();
    assert_eq!(middle.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().release_to(hash, FileIdx::new(0), 274_497);
    tokio::time::timeout(
        Duration::from_secs(5),
        body_exact(middle, &data[12345..274497]),
    )
    .await
    .expect("the middle range finishes");

    let last_start = data.len() - 1;
    let last = client
        .get(url.as_str())
        .header(RANGE, format!("bytes={last_start}-{last_start}"))
        .send()
        .await
        .unwrap();
    assert_eq!(last.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    server.fake().arrive_all(hash);
    body_exact(last, &data[last_start..]).await;

    assert!(server.fake().call_count(FakeMethod::OpenStream) >= 3);
    assert!(server.fake().stream_parked() > 0);

    server.shutdown().await;
}

#[tokio::test]
async fn s_stream_client_disconnect_releases_reader() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(72, 64 * 1024);
    let built = TorrentBuilder::new("stream")
        .piece_len(16 * 1024)
        .file("stream/video.mp4", data)
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    server.fake().set_streaming(true);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100031",
    );
    let url = server.play_url(&descriptor, None);

    let response = server.client().get(url.as_str()).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    eventually(
        "the stream reader",
        || async { server.fake().call_count(FakeMethod::OpenStream) },
        |count| *count >= 1,
    )
    .await;
    eventually(
        "the parked stream read",
        || async { server.fake().stream_parked() },
        |count| *count >= 1,
    )
    .await;
    drop(response);

    let pause = format!("torrents/{hash}/pause");
    let paused = tokio::time::timeout(
        Duration::from_secs(5),
        eventually(
            "the disconnect to release the reader",
            || async { server.post(&pause).await },
            |reply| reply.status() == reqwest::StatusCode::SEE_OTHER,
        ),
    )
    .await
    .expect("pause must not stay busy after the client disconnects");
    assert_eq!(paused.status(), reqwest::StatusCode::SEE_OTHER);
    assert!(server.fake().stopped(hash));
    assert!(server.fake().call_count(FakeMethod::OpenStream) >= 1);
    eventually(
        "the stream reader to be dropped",
        || async { server.fake().live_streams() },
        |count| *count == 0,
    )
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn s_stream_torrent_removed_mid_read() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(73, 64 * 1024);
    let built = TorrentBuilder::new("stream")
        .piece_len(16 * 1024)
        .file("stream/video.mp4", data)
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    server.fake().set_streaming(true);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100032",
    );

    let debrief = server.debrief();
    let response = debrief.open(descriptor, None, Method::GET).await.unwrap();
    let PlayBody::Stream(stream) = response.body else {
        panic!("a GET streams");
    };
    eventually(
        "the stream reader",
        || async { server.fake().call_count(FakeMethod::OpenStream) },
        |count| *count >= 1,
    )
    .await;
    eventually(
        "the parked stream read",
        || async { server.fake().stream_parked() },
        |count| *count >= 1,
    )
    .await;
    server.fake().drop_torrent(hash);

    let collected = tokio::time::timeout(
        Duration::from_secs(5),
        axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX),
    )
    .await
    .expect("the watchdog ends a pending read");
    let error = collected.expect_err("a removed torrent must not deliver bytes");
    assert!(error.to_string().contains("torrent stopped"), "{error}");

    server.shutdown().await;
}

#[tokio::test]
async fn s_stream_shutdown_ends_pending_read() {
    let server = TestServer::start(TestConfig::default()).await;
    let data = content(74, 64 * 1024);
    let built = TorrentBuilder::new("stream")
        .piece_len(16 * 1024)
        .file("stream/video.mp4", data)
        .build();
    let hash = seed_built(&server, &built);
    server.place_torrent(&built).await;
    server.fake().set_streaming(true);
    let descriptor = descriptor(
        hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100033",
    );
    let url = server.play_url(&descriptor, None);

    let response = server.client().get(url.as_str()).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    eventually(
        "the stream reader",
        || async { server.fake().call_count(FakeMethod::OpenStream) },
        |count| *count >= 1,
    )
    .await;
    eventually(
        "the parked stream read",
        || async { server.fake().stream_parked() },
        |count| *count >= 1,
    )
    .await;

    let reader = tokio::spawn(async move { response.bytes().await });
    let debrief = server.debrief();
    let started = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(3), debrief.shutdown())
        .await
        .expect("shutdown must not wait for the drain grace");
    assert!(started.elapsed() < Duration::from_secs(3));
    let collected = tokio::time::timeout(Duration::from_secs(5), reader)
        .await
        .expect("the reader finishes")
        .unwrap();
    assert!(
        collected.is_err(),
        "a pending read cut by shutdown must end with an error"
    );

    server.shutdown().await;
}
