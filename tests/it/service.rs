use std::time::Duration;

use axum::http::{Method, StatusCode};
use stremio_debrief::app::{DownloadStatus, PlayBody, ServiceError};
use stremio_debrief::domain::cache::{
    CachedFile, FileProgress, Intent, PeerHints, RunState, TorrentEntry,
};
use stremio_debrief::domain::torrent::{FileIdx, InfoHash};
use stremio_debrief::infra::backends::BackendError;
use stremio_debrief::infra::persistence::sqlite::Store;
use stremio_debrief::stdx::time::Timestamp;

use super::support::fake_backend::FakeMethod;
use super::support::fixtures::{
    Capture, ServiceFixture, cached_file, cursor_for, descriptor_exact, entry, episode,
    episode_content, file_len, movie, origin_in, wait_until,
};
use super::support::server::hash;
use super::support::torrent_builder::{TorrentBuilder, content};

#[tokio::test]
async fn idle_backend_orphan_is_reclaimed() {
    let built = TorrentBuilder::new("orphan")
        .piece_len(16 * 1024)
        .file("orphan/video.mp4", content(1, 40_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let fx = fx
        .config(serde_json::json!({ "idleReleaseMs": 1, "maintenanceIntervalMs": 20 }))
        .build()
        .await;

    let head = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::HEAD,
        )
        .await
        .unwrap();
    assert!(matches!(head.body, PlayBody::Empty));
    assert!(fx.fake().status_of(hash).is_some());
    wait_until(|| fx.fake().status_of(hash).is_none()).await;
    fx.shutdown().await;
}

#[tokio::test]
async fn aborted_open_finishes_select_and_persists() {
    let victim = TorrentBuilder::new("victim")
        .file("victim/a.mp4", content(2, 20_000))
        .build();
    let wanted = TorrentBuilder::new("wanted")
        .file("wanted/b.mp4", content(3, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let wanted_hash = fx.seed(&wanted);
    let gate = fx.fake().hold_select(wanted_hash);
    let victim_entry = entry(
        victim.hash,
        vec![cached_file(
            0,
            "victim/a.mp4",
            file_len(&victim, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Complete,
        )],
    );
    let victim_dir = fx.cache_dir().join(victim.hash.to_string());
    std::fs::create_dir_all(&victim_dir).unwrap();
    std::fs::write(victim_dir.join("a.mp4"), b"victim bytes").unwrap();
    let fx = fx
        .config(serde_json::json!({ "maxCacheBytes": 30_000 }))
        .entries(vec![victim_entry])
        .build()
        .await;

    let task = fx.spawn_open(
        descriptor_exact(wanted_hash, 0, movie(), "service"),
        None,
        Method::GET,
    );
    wait_until(|| fx.fake().call_count(FakeMethod::Select) >= 1).await;
    task.abort();
    let _ = task.await;
    gate.open();

    let items = fx.wait_downloads(|items| !items.is_empty()).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].info_hash, wanted_hash);
    assert!(!victim_dir.exists());
    assert_eq!(fx.fake().selected(wanted_hash), vec![FileIdx::new(0)]);
    fx.shutdown().await;
}

#[tokio::test]
async fn aborted_open_after_select_persists_row() {
    let built = TorrentBuilder::new("lost")
        .file("lost/a.mp4", content(17, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let gate = fx.fake().hold_availability(hash);
    let fx = fx.build().await;

    let task = fx.spawn_open(
        descriptor_exact(hash, 0, movie(), "service"),
        None,
        Method::GET,
    );
    wait_until(|| !fx.fake().selected(hash).is_empty()).await;
    task.abort();
    let _ = task.await;
    gate.open();

    let items = fx.wait_downloads(|items| !items.is_empty()).await;
    assert_eq!(items.len(), 1);
    assert!(!fx.fake().stopped(hash));
    fx.shutdown().await;
}

#[tokio::test]
async fn shutdown_is_bounded_with_a_stuck_mutation() {
    let built = TorrentBuilder::new("hold")
        .file("hold/a.mp4", content(4, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let gate = fx.fake().hold_stop(hash);
    let entry = entry(
        hash,
        vec![cached_file(
            0,
            "hold/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Downloading,
        )],
    );
    let fx = fx.entries(vec![entry]).build().await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let pause = fx.spawn_pause(hash);
    wait_until(|| fx.fake().call_count(FakeMethod::Stop) >= 1).await;
    let drained = tokio::time::timeout(Duration::from_secs(12), fx.shutdown()).await;
    assert!(
        drained.is_ok(),
        "shutdown is bounded by 5 s drain + 1 s abort drain + 5 s mutation wait"
    );
    gate.open();
    let _ = pause.await;
    fx.shutdown().await;
}

#[tokio::test]
async fn shutdown_ends_stream_with_an_error() {
    let source = content(5, 96 * 1024);
    let built = TorrentBuilder::new("short")
        .piece_len(16 * 1024)
        .file("short/video.mp4", source.clone())
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    fx.fake().hold_pieces(hash);
    let fx = fx.build().await;

    let response = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await
        .unwrap();
    let PlayBody::Stream(stream) = response.body else {
        panic!("a GET streams");
    };
    let reader = tokio::spawn(async move {
        axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    fx.shutdown().await;
    let collected = reader.await.unwrap();
    assert!(
        collected.is_err(),
        "a stream cut by shutdown must end with an error frame"
    );
}

#[tokio::test]
async fn verifying_is_observed_without_a_tick() {
    let built = TorrentBuilder::new("check")
        .file("check/a.mp4", content(6, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    fx.fake().set_checking(hash, true);
    let entry = entry(
        hash,
        vec![cached_file(
            0,
            "check/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Downloading,
        )],
    );
    let fx = fx
        .config(serde_json::json!({ "maintenanceIntervalMs": 60_000 }))
        .entries(vec![entry])
        .build()
        .await;
    wait_until(|| !fx.fake().selected(hash).is_empty()).await;
    let items = fx
        .wait_downloads(|items| {
            items
                .first()
                .is_some_and(|item| item.status == DownloadStatus::Verifying)
        })
        .await;
    assert_eq!(items.len(), 1);
    fx.shutdown().await;
}

#[tokio::test]
async fn aborted_pause_still_applies() {
    let built = TorrentBuilder::new("pause")
        .file("pause/a.mp4", content(13, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let gate = fx.fake().hold_stop(hash);
    let entry = entry(
        hash,
        vec![cached_file(
            0,
            "pause/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Downloading,
        )],
    );
    let fx = fx.entries(vec![entry]).build().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let pause = fx.spawn_pause(hash);
    wait_until(|| fx.fake().call_count(FakeMethod::Stop) >= 1).await;
    pause.abort();
    let _ = pause.await;
    gate.open();
    let items = fx
        .wait_downloads(|items| items.first().is_some_and(|item| item.paused))
        .await;
    assert_eq!(items.len(), 1);
    fx.shutdown().await;
}

#[tokio::test]
async fn select_not_found_reensures() {
    let built = TorrentBuilder::new("dead")
        .file("dead/a.mp4", content(14, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let fx = fx.build().await;

    fx.open(
        descriptor_exact(hash, 0, movie(), "service"),
        None,
        Method::HEAD,
    )
    .await
    .unwrap();
    fx.fake().drop_torrent(hash);
    let first = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await;
    assert!(matches!(first, Err(ServiceError::Stopped)));
    let second = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await
        .unwrap();
    fx.fake().arrive_all(hash);
    let bytes = axum::body::to_bytes(second.body.into_axum(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.len(), 20_000);
    assert_eq!(fx.fake().ensure_calls(hash), 2);
    fx.shutdown().await;
}

#[tokio::test]
async fn prefetch_skips_a_paused_torrent() {
    let fx = ServiceFixture::new().await;
    let series = "tt1234567";
    fx.addon().meta(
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
    fx.addon().stream(
        "series",
        "tt1234567:1:2",
        serde_json::json!([{ "name": "candidate", "url": format!("magnet:?xt=urn:btih:{}", candidate.hash) }]),
    );
    let manifest = serde_json::json!({
        "manifestUrl": fx.addon().manifest_url(),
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
    let cursor = cursor_for(episode(series, 1, 1), current.hash, "service");
    let played = entry(
        current.hash,
        vec![cached_file(
            0,
            "current/a.mp4",
            file_len(&current, 0),
            origin_in(episode_content(1), "service"),
            Intent::Playback,
            FileProgress::Complete,
        )],
    );
    let paused = entry(
        candidate.hash,
        vec![cached_file(
            0,
            "paused/b.mp4",
            file_len(&candidate, 0),
            origin_in(episode_content(5), "service"),
            Intent::Prefetch {
                parent: episode(series, 1, 5),
            },
            FileProgress::Downloading,
        )],
    )
    .pause();
    std::fs::create_dir_all(fx.state_dir().join("torrents")).unwrap();
    std::fs::write(
        fx.state_dir()
            .join("torrents")
            .join(format!("{}.torrent", candidate.hash)),
        &candidate.bytes,
    )
    .unwrap();
    let fx = fx
        .config(serde_json::json!({ "prefetchEpisodes": 1, "sources": [manifest] }))
        .entries(vec![played, paused])
        .cursor(cursor)
        .build()
        .await;

    fx.addon()
        .wait_for_request("/stream/series/tt1234567%3A1%3A2.json")
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        fx.fake().status_of(candidate.hash).is_none(),
        "prefetch re-added a paused torrent"
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn paused_torrents_report_no_peers() {
    let built = TorrentBuilder::new("idle")
        .file("idle/a.mp4", content(19, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    fx.fake().set_peers(hash, 5, 1000);
    let paused = entry(
        hash,
        vec![cached_file(
            0,
            "idle/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Downloading,
        )],
    )
    .pause();
    let fx = fx.entries(vec![paused]).build().await;
    let items = fx.downloads().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].peers, 0);
    assert_eq!(items[0].speed, 0);
    fx.shutdown().await;
}

#[tokio::test]
async fn unsafe_path_from_backend_is_reported() {
    let built = TorrentBuilder::new("unsafe")
        .file("unsafe/a.mp4", content(20, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    fx.fake().fail_ensure(hash, BackendError::UnsafePath);
    let fx = fx.build().await;
    let result = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await;
    assert!(matches!(result, Err(ServiceError::UnsafePath)));
    fx.shutdown().await;
}

#[tokio::test]
async fn resume_selects_each_file_separately() {
    let built = TorrentBuilder::new("pack")
        .piece_len(16 * 1024)
        .file("pack/a.mp4", content(21, 20_000))
        .file("pack/b.mp4", content(22, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let entry = TorrentEntry::restore(
        hash,
        PeerHints {
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        },
        RunState::Paused,
        vec![
            cached_file(
                0,
                "pack/a.mp4",
                file_len(&built, 0),
                origin_in(movie(), "service"),
                Intent::Playback,
                FileProgress::Downloading,
            ),
            cached_file(
                1,
                "pack/b.mp4",
                file_len(&built, 1),
                origin_in(movie(), "service"),
                Intent::Playback,
                FileProgress::Downloading,
            ),
        ],
    )
    .unwrap();
    let fx = fx.entries(vec![entry]).build().await;
    fx.resume(hash).await.unwrap();
    assert_eq!(
        fx.fake().select_calls(hash),
        vec![vec![FileIdx::new(0)], vec![FileIdx::new(1)]]
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn shutdown_right_after_start_is_fast() {
    let fx = ServiceFixture::new().await;
    let fx = fx.build().await;
    let started = tokio::time::Instant::now();
    fx.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn evict_without_cached_ref_reaches_backend() {
    let built = TorrentBuilder::new("linger")
        .file("linger/a.mp4", content(18, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let paused = entry(
        hash,
        vec![cached_file(
            0,
            "linger/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Complete,
        )],
    )
    .pause();
    let fx = fx.entries(vec![paused]).build().await;
    fx.evict(hash).await.unwrap();
    assert!(
        fx.fake().status_of(hash).is_none(),
        "evict must reach the backend without an in-memory ref"
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn evict_reconciles_when_the_directory_is_unsafe() {
    let built = TorrentBuilder::new("escape")
        .file("escape/a.mp4", content(23, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let paused = entry(
        hash,
        vec![cached_file(
            0,
            "escape/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Complete,
        )],
    )
    .pause();
    let unsafe_path = fx.cache_dir().join(hash.to_string());
    std::fs::write(&unsafe_path, b"not a directory").unwrap();
    let fx = fx.entries(vec![paused]).build().await;
    let result = fx.evict(hash).await;
    assert!(matches!(result, Err(ServiceError::UnsafePath)));
    assert!(fx.downloads().await.is_empty());
    assert!(fx.fake().status_of(hash).is_none());
    assert!(unsafe_path.exists());
    fx.shutdown().await;
}

#[tokio::test]
async fn no_mutation_spawns_after_shutdown() {
    let built = TorrentBuilder::new("closed")
        .file("closed/a.mp4", content(24, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let entry = entry(
        hash,
        vec![cached_file(
            0,
            "closed/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Downloading,
        )],
    );
    let fx = fx.entries(vec![entry]).build().await;
    fx.shutdown().await;
    let result = fx.pause(hash).await;
    assert!(matches!(result, Err(ServiceError::Stopped)));
    assert_eq!(fx.fake().stop_calls(hash), 0);
}

#[tokio::test]
async fn shutdown_does_not_abort_a_blocked_store_write() {
    let built = TorrentBuilder::new("slow")
        .file("slow/a.mp4", content(30, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let paused = entry(
        hash,
        vec![cached_file(
            0,
            "slow/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Complete,
        )],
    )
    .pause();
    let fx = fx.entries(vec![paused]).build().await;
    let db = fx.state_dir().join("state.db");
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

    let evict = fx.spawn_evict(hash);
    for _ in 0..1000 {
        if fx.downloads().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let shutdown = tokio::spawn({
        let debrief = fx.debrief();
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
    assert!(fx.fake().status_of(hash).is_none());
    let store = Store::open(&db).await.unwrap();
    assert!(store.load_torrents().await.unwrap().is_empty());
    assert!(
        !fx.state_dir()
            .join("torrents")
            .join(format!("{hash}.torrent"))
            .exists()
    );
}

#[tokio::test]
async fn admission_survives_a_failed_eviction() {
    let wanted = TorrentBuilder::new("wanted")
        .file("wanted/w.mp4", content(31, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let wanted_hash = fx.seed(&wanted);
    let a = hash(0xa1);
    let b = hash(0xb2);
    let victim = |hash: InfoHash, tag: i64| {
        entry(
            hash,
            vec![CachedFile {
                last_access: Timestamp::from_millis(tag),
                ..cached_file(
                    0,
                    "victim/v.mp4",
                    20_000,
                    origin_in(movie(), "service"),
                    Intent::Playback,
                    FileProgress::Complete,
                )
            }],
        )
    };
    let fx = fx
        .config(serde_json::json!({ "maxCacheBytes": 50_000 }))
        .entries(vec![victim(a, 1), victim(b, 2)])
        .build()
        .await;
    fx.fake().fail_next(
        FakeMethod::Remove,
        BackendError::Unavailable("remove failed".into()),
    );
    let response = fx
        .open(
            descriptor_exact(wanted_hash, 0, movie(), "service"),
            Some("bytes=0-0"),
            Method::GET,
        )
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    drop(response.body);
    let items = fx.downloads().await;
    assert!(items.iter().any(|item| item.info_hash == wanted_hash));
    assert!(items.iter().any(|item| item.info_hash == a));
    assert!(!items.iter().any(|item| item.info_hash == b));
    fx.shutdown().await;
}

#[tokio::test]
async fn truncated_stream_ends_with_an_error() {
    let source = content(32, 2 * 1024 * 1024);
    let built = TorrentBuilder::new("big")
        .piece_len(16 * 1024)
        .file("big/video.mp4", source)
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let fx = fx.build().await;
    let response = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await
        .unwrap();
    let body = response.body;
    fx.fake().arrive_all(hash);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = tokio::time::Instant::now();
    fx.shutdown().await;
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
    let source = content(43, 64 * 1024);
    let built = TorrentBuilder::new("transient")
        .piece_len(16 * 1024)
        .file("transient/video.mp4", source.clone())
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let fx = fx.build().await;
    let response = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await
        .unwrap();
    fx.fake().set_stopped(hash, true);
    let before = fx.fake().call_count(FakeMethod::Status);
    wait_until(|| fx.fake().call_count(FakeMethod::Status) > before).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    fx.fake().set_stopped(hash, false);
    fx.fake().arrive_all(hash);
    let PlayBody::Stream(stream) = response.body else {
        panic!("a GET streams");
    };
    let collected = axum::body::to_bytes(axum::body::Body::new(stream), usize::MAX)
        .await
        .expect("a transient stopped reading must not end the stream");
    assert_eq!(collected.as_ref(), source.as_slice());
    fx.shutdown().await;
}

#[tokio::test]
async fn stream_ends_when_the_torrent_stays_stopped() {
    let built = TorrentBuilder::new("stopped")
        .piece_len(16 * 1024)
        .file("stopped/video.mp4", content(44, 64 * 1024))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let fx = fx.build().await;
    let response = fx
        .open(
            descriptor_exact(hash, 0, movie(), "service"),
            None,
            Method::GET,
        )
        .await
        .unwrap();
    fx.fake().set_stopped(hash, true);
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
    fx.shutdown().await;
}

#[tokio::test]
async fn get_during_orphan_reclaim_is_not_stopped() {
    let built = TorrentBuilder::new("orphan")
        .file("orphan/a.mp4", content(33, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let fx = fx
        .config(serde_json::json!({ "idleReleaseMs": 1, "maintenanceIntervalMs": 20 }))
        .build()
        .await;
    let gate = fx.fake().hold_remove(hash);
    fx.open(
        descriptor_exact(hash, 0, movie(), "service"),
        None,
        Method::HEAD,
    )
    .await
    .unwrap();
    wait_until(|| fx.fake().call_count(FakeMethod::Remove) >= 1).await;
    let play = fx.spawn_open(
        descriptor_exact(hash, 0, movie(), "service"),
        None,
        Method::GET,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.open();
    match play.await.unwrap() {
        Ok(_) => {}
        Err(ServiceError::EvictBusy) => {}
        Err(other) => panic!("a play during an orphan reclaim must not get {other}"),
    }
    fx.shutdown().await;
}

#[tokio::test]
async fn meaningful_play_promotes_the_prefetch_intent() {
    let played = TorrentBuilder::new("played")
        .file("played/e2.mp4", content(40, 20_000))
        .build();
    let other = TorrentBuilder::new("other")
        .file("other/o.mp4", content(41, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&played);
    let other_hash = fx.seed(&other);
    let prefetched = entry(
        hash,
        vec![cached_file(
            0,
            "played/e2.mp4",
            file_len(&played, 0),
            origin_in(episode_content(2), "service"),
            Intent::Prefetch {
                parent: episode("tt1234567", 1, 1),
            },
            FileProgress::Downloading,
        )],
    );
    let cursor = cursor_for(episode("tt1234567", 1, 1), hash, "service");
    let fx = fx
        .config(serde_json::json!({
            "maxCacheBytes": 20_500,
            "prefetchEpisodes": 1,
            "metadataTimeoutMs": 1000,
        }))
        .entries(vec![prefetched])
        .cursor(cursor)
        .build()
        .await;
    let response = fx
        .open(
            descriptor_exact(hash, 0, episode_content(2), "service"),
            None,
            Method::GET,
        )
        .await
        .unwrap();
    drop(response.body);
    let items = fx
        .wait_downloads(|items| {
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
    let later = fx
        .open(
            descriptor_exact(other_hash, 0, movie(), "service"),
            Some("bytes=0-0"),
            Method::GET,
        )
        .await;
    assert!(matches!(later, Err(ServiceError::CacheFull)));
    assert!(
        fx.downloads()
            .await
            .iter()
            .any(|item| item.info_hash == hash),
        "a promoted entry is not dropped by a playback admission"
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn second_evict_is_rejected_while_the_first_runs() {
    let built = TorrentBuilder::new("busy")
        .file("busy/a.mp4", content(42, 20_000))
        .build();
    let fx = ServiceFixture::new().await;
    let hash = fx.seed(&built);
    let paused = entry(
        hash,
        vec![cached_file(
            0,
            "busy/a.mp4",
            file_len(&built, 0),
            origin_in(movie(), "service"),
            Intent::Playback,
            FileProgress::Complete,
        )],
    )
    .pause();
    let fx = fx.entries(vec![paused]).build().await;
    let gate = fx.fake().hold_remove(hash);
    let first = fx.spawn_evict(hash);
    wait_until(|| fx.fake().call_count(FakeMethod::Remove) >= 1).await;
    let second = tokio::time::timeout(Duration::from_millis(300), fx.evict(hash)).await;
    assert!(
        matches!(second, Ok(Err(ServiceError::EvictBusy))),
        "a second evict must be refused immediately"
    );
    gate.open();
    first.await.unwrap().unwrap();
    fx.shutdown().await;
}

#[tokio::test]
async fn maintenance_warns_once_per_backend_outage() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let fx = ServiceFixture::new().await;
    let fx = fx
        .config(serde_json::json!({ "maintenanceIntervalMs": 20 }))
        .build()
        .await;
    fx.fake()
        .fail_all(Some(BackendError::Unavailable("outage".into())));
    tokio::time::sleep(Duration::from_millis(200)).await;
    fx.fake().fail_all(None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    fx.fake()
        .fail_all(Some(BackendError::Unavailable("outage".into())));
    tokio::time::sleep(Duration::from_millis(200)).await;
    fx.shutdown().await;
    let log = capture.text();
    assert_eq!(log.matches("maintenance status").count(), 2, "{log}");
    assert_eq!(log.matches("backend reachable again").count(), 1, "{log}");
}
