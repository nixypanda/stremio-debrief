use std::time::Duration;

use serde_json::{Value, json};

use crate::support::mock_addon::MockAddon;
use crate::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};
use crate::support::web_seed::WebSeed;

use super::common::{post_result, wait_post};
use super::normalize::{
    normalize_downloads, normalize_streams, sha256, wait_downloads, wait_status,
};
use super::target::{SourceSpec, Target, TargetSpec, descriptor};

async fn p13_pause<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    let hash = built.hash.to_string();
    target.place_torrent(built).await;
    let a = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "a.mp4",
        "movie",
        "tt130",
        "mock.addon",
    );
    let b = descriptor(
        built.hash,
        Some(1),
        &[],
        &[],
        "b.mp4",
        "movie",
        "tt130",
        "mock.addon",
    );
    let payload_a = built.files[0].1.clone();
    let payload_b = built.files[1].1.clone();
    let warm = target.play(&a).await;
    assert_eq!(warm.status(), 200);
    assert_eq!(
        warm.bytes().await.expect("the a body").as_ref(),
        payload_a.as_slice()
    );
    wait_status(target, &hash, "a.mp4", "complete", Duration::from_secs(120)).await;

    let mut streaming = target.play(&b).await;
    let first = streaming
        .chunk()
        .await
        .expect("a first chunk")
        .expect("bytes");
    assert!(!first.is_empty());
    let busy = post_result(target.post(&format!("torrents/{hash}/pause")).await).await;
    assert_eq!(busy["status"], json!(409));
    drop(streaming);

    let paused = wait_post(target, &format!("torrents/{hash}/pause"), 303).await;
    let paused_downloads = wait_downloads(
        target,
        "paused downloads",
        Duration::from_secs(60),
        |items| {
            items
                .iter()
                .any(|item| item.get("paused") == Some(&json!(true)))
        },
    )
    .await;
    let paused_downloads = normalize_downloads(&json!({
        "downloads": paused_downloads,
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }));

    target.restart().await;
    let after_restart = normalize_downloads(&target.downloads_json().await);

    let play_incomplete = super::normalize::error_response(target.play(&b).await).await;
    let play_complete = target.play(&a).await;
    let complete_status = play_complete.status().as_u16();
    let complete_body = play_complete.bytes().await.expect("the cached body");
    assert_eq!(complete_body.as_ref(), payload_a.as_slice());

    let resumed = wait_post(target, &format!("torrents/{hash}/resume"), 303).await;
    wait_status(target, &hash, "b.mp4", "complete", Duration::from_secs(120)).await;
    let final_downloads = normalize_downloads(&target.downloads_json().await);
    let full_b = target.play(&b).await;
    let full_b_status = full_b.status().as_u16();
    let full_b_body = full_b.bytes().await.expect("the b body");
    assert_eq!(full_b_body.as_ref(), payload_b.as_slice());

    json!({
        "busy": busy,
        "paused": paused,
        "paused_downloads": paused_downloads,
        "after_restart": after_restart,
        "play_incomplete": play_incomplete,
        "play_complete_status": complete_status,
        "resumed": resumed,
        "final_downloads": final_downloads,
        "full_b_status": full_b_status,
    })
}

#[tokio::test]
#[ignore]
async fn p13_pause_resume() {
    let payload_a = content(130, 32 * 1024);
    let payload_b = content(131, 512 * 1024);
    let seed = WebSeed::start(vec![
        ("Pack/a.mp4".to_string(), payload_a.clone()),
        ("Pack/b.mp4".to_string(), payload_b.clone()),
    ])
    .await;
    seed.gate().open();
    seed.set_throttle(Some(128 * 1024));
    let built = TorrentBuilder::new("Pack")
        .piece_len(16 * 1024)
        .file("Pack/a.mp4", payload_a)
        .file("Pack/b.mp4", payload_b)
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p13_pause, built);
}

async fn p14_measure<T: Target>(target: &T, addon: &MockAddon, built: &BuiltTorrent) -> Value {
    let hash = built.hash.to_string();
    target.place_torrent(built).await;
    let descriptor = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "movie.mp4",
        "movie",
        "tt140",
        "mock.addon",
    );
    let warm = target.play(&descriptor).await;
    assert_eq!(warm.status(), 200);
    let _ = warm.bytes().await.expect("the warm body");
    wait_status(
        target,
        &hash,
        "movie.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    addon.stream(
        "movie",
        "tt140",
        json!([{ "infoHash": hash, "fileIdx": 0, "name": "source" }]),
    );
    let cached_streams = normalize_streams(
        &target
            .get("stream/movie/tt140.json")
            .await
            .json()
            .await
            .expect("streams"),
        &TargetSpec::default().key(),
    );

    let held = target.play_range(&descriptor, "bytes=0-").await;
    assert_eq!(held.status(), 206);
    let busy = post_result(target.post(&format!("torrents/{hash}/evict")).await).await;
    assert_eq!(busy["status"], json!(409));
    drop(held);

    let evicted = wait_post(target, &format!("torrents/{hash}/evict"), 303).await;
    let directory = target.cache_dir().join(&hash).exists();
    let torrent_file = target
        .state_dir()
        .join("torrents")
        .join(format!("{hash}.torrent"))
        .exists();
    let downloads = normalize_downloads(&target.downloads_json().await);
    let after_streams = normalize_streams(
        &target
            .get("stream/movie/tt140.json")
            .await
            .json()
            .await
            .expect("streams"),
        &TargetSpec::default().key(),
    );
    json!({
        "cached_streams": cached_streams,
        "busy": busy,
        "evicted": evicted,
        "directory_exists": directory,
        "torrent_file_exists": torrent_file,
        "downloads": downloads,
        "after_streams": after_streams,
    })
}

#[tokio::test]
#[ignore]
async fn p14_evict() {
    let addon = MockAddon::start().await;
    let payload = content(140, 8 * 1024 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(64 * 1024)
        .single(payload)
        .url_list(seed.url().as_str())
        .build();
    let spec = TargetSpec {
        sources: vec![SourceSpec {
            name: None,
            manifest_url: addon.manifest_url(),
            manifest: Some(json!({
                "id": "mock.addon",
                "name": "Mock",
                "resources": ["stream"],
                "types": ["movie"]
            })),
        }],
        ..Default::default()
    };
    parity!(spec, p14_measure, addon, built);
}

async fn p15_restart<T: Target>(
    target: &T,
    downloading: &BuiltTorrent,
    paused: &BuiltTorrent,
) -> Value {
    let d = descriptor(
        downloading.hash,
        Some(0),
        &[],
        &[],
        "download.mp4",
        "movie",
        "tt150",
        "mock.addon",
    );
    let p = descriptor(
        paused.hash,
        Some(0),
        &[],
        &[],
        "paused.mp4",
        "movie",
        "tt151",
        "mock.addon",
    );
    target.place_torrent(downloading).await;
    target.place_torrent(paused).await;
    let probe = target.play_range(&d, "bytes=0-0").await;
    assert_eq!(probe.status(), 206);
    let _ = probe.bytes().await.expect("the probe body");
    wait_downloads(
        target,
        "the downloading entry",
        Duration::from_secs(20),
        |items| {
            items
                .iter()
                .any(|item| item.get("infoHash") == Some(&json!(downloading.hash.to_string())))
        },
    )
    .await;
    let probe = target.play_range(&p, "bytes=0-0").await;
    assert_eq!(probe.status(), 206);
    let _ = probe.bytes().await.expect("the probe body");
    wait_downloads(
        target,
        "the paused entry",
        Duration::from_secs(60),
        |items| {
            items
                .iter()
                .any(|item| item.get("infoHash") == Some(&json!(paused.hash.to_string())))
        },
    )
    .await;
    let pause = wait_post(target, &format!("torrents/{}/pause", paused.hash), 303).await;

    target.restart().await;
    let after_restart = wait_downloads(
        target,
        "the paused entry after restart",
        Duration::from_secs(60),
        |items| {
            items
                .iter()
                .any(|item| item.get("paused") == Some(&json!(true)))
                && items
                    .iter()
                    .any(|item| item.get("filename") == Some(&json!("download.mp4")))
        },
    )
    .await;
    let paused_after_restart = after_restart
        .iter()
        .find(|item| item.get("filename") == Some(&json!("paused.mp4")))
        .and_then(|item| item.get("paused"))
        .cloned()
        .unwrap_or_default();

    wait_status(
        target,
        &downloading.hash.to_string(),
        "download.mp4",
        "complete",
        Duration::from_secs(180),
    )
    .await;
    let final_downloads = normalize_downloads(&target.downloads_json().await);
    let path = target
        .cache_dir()
        .join(downloading.hash.to_string())
        .join("download.mp4");
    let bytes = tokio::fs::read(&path).await.expect("the downloaded file");
    json!({
        "pause": pause,
        "paused_after_restart": paused_after_restart,
        "final_downloads": final_downloads,
        "sha256": sha256(&bytes),
    })
}

#[tokio::test]
#[ignore]
async fn p15_restart_resumes_and_keeps_paused() {
    let payload = content(150, 512 * 1024);
    let paused_payload = content(151, 64 * 1024);
    let seed = WebSeed::start(vec![("download.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    seed.set_throttle(Some(128 * 1024));
    let paused_seed =
        WebSeed::start(vec![("paused.mp4".to_string(), paused_payload.clone())]).await;
    paused_seed.gate().open();
    let downloading = TorrentBuilder::new("download.mp4")
        .piece_len(16 * 1024)
        .single(payload)
        .url_list(seed.url().as_str())
        .build();
    let paused = TorrentBuilder::new("paused.mp4")
        .piece_len(16 * 1024)
        .single(paused_payload)
        .url_list(paused_seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p15_restart, downloading, paused);
}

async fn p17_cache_limit<T: Target>(
    target: &T,
    first: &BuiltTorrent,
    second: &BuiltTorrent,
) -> Value {
    let first_descriptor = descriptor(
        first.hash,
        Some(0),
        &[],
        &[],
        "first.mp4",
        "movie",
        "tt170",
        "mock.addon",
    );
    let second_descriptor = descriptor(
        second.hash,
        Some(0),
        &[],
        &[],
        "second.mp4",
        "movie",
        "tt171",
        "mock.addon",
    );
    target.place_torrent(first).await;
    target.place_torrent(second).await;
    let warm = target.play(&first_descriptor).await;
    assert_eq!(warm.status(), 200);
    let _ = warm.bytes().await.expect("the first body");
    wait_status(
        target,
        &first.hash.to_string(),
        "first.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    let pause = wait_post(target, &format!("torrents/{}/pause", first.hash), 303).await;
    let rejected = super::normalize::error_response(target.play(&second_descriptor).await).await;
    let first_kept = target
        .cache_dir()
        .join(first.hash.to_string())
        .join("first.mp4")
        .exists();
    let downloads = normalize_downloads(&target.downloads_json().await);
    json!({ "pause": pause, "rejected": rejected, "first_kept": first_kept, "downloads": downloads })
}

#[tokio::test]
#[ignore]
async fn p17_cache_limit_smoke() {
    let first_payload = content(170, 128 * 1024);
    let second_payload = content(171, 256 * 1024);
    let seed = WebSeed::start(vec![("first.mp4".to_string(), first_payload.clone())]).await;
    seed.gate().open();
    let second_seed =
        WebSeed::start(vec![("second.mp4".to_string(), second_payload.clone())]).await;
    second_seed.gate().open();
    let first = TorrentBuilder::new("first.mp4")
        .piece_len(16 * 1024)
        .single(first_payload.clone())
        .url_list(seed.url().as_str())
        .build();
    let second = TorrentBuilder::new("second.mp4")
        .piece_len(16 * 1024)
        .single(second_payload.clone())
        .url_list(second_seed.url().as_str())
        .build();
    let spec = TargetSpec {
        max_cache_bytes: (first_payload.len() + second_payload.len() - 1) as u64,
        ..Default::default()
    };
    parity!(spec, p17_cache_limit, first, second);
}

async fn p26_downloads_shape<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    let hash = built.hash.to_string();
    target.place_torrent(built).await;
    let descriptor = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "movie.mp4",
        "movie",
        "tt260",
        "mock.addon",
    );
    let get = async {
        let response = target.play(&descriptor).await;
        assert_eq!(response.status(), 200);
        let _ = response.bytes().await.expect("the body");
    };
    let poll = async {
        let mut statuses: Vec<String> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            let value = target.downloads_json().await;
            if let Some(item) = value
                .get("downloads")
                .and_then(Value::as_array)
                .and_then(|items| items.first())
            {
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let status = match status {
                    "metadata" | "verifying" => "pending",
                    other => other,
                };
                if statuses.last().map(String::as_str) != Some(status) {
                    statuses.push(status.to_string());
                }
                if status == "complete" {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out: {statuses:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        statuses
    };
    let ((), statuses) = tokio::join!(get, poll);
    let statuses: Vec<String> = statuses
        .into_iter()
        .filter(|status| status != "pending")
        .collect();
    let snapshot = target.downloads_json().await;
    let keys: Vec<Vec<String>> = snapshot
        .get("downloads")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let mut keys: Vec<String> = item
                        .as_object()
                        .map(|object| object.keys().cloned().collect())
                        .unwrap_or_default();
                    keys.sort();
                    keys
                })
                .collect()
        })
        .unwrap_or_default();
    let paused = wait_post(target, &format!("torrents/{hash}/pause"), 303).await;
    let paused_downloads = normalize_downloads(&target.downloads_json().await);
    json!({
        "statuses": statuses,
        "keys": keys,
        "snapshot": normalize_downloads(&snapshot),
        "paused": paused,
        "paused_downloads": paused_downloads,
    })
}

#[tokio::test]
#[ignore]
async fn p26_downloads_shape_and_status_precedence() {
    let payload = content(260, 256 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    seed.set_throttle(Some(64 * 1024));
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(16 * 1024)
        .single(payload)
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p26_downloads_shape, built);
}
