use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};
use crate::support::web_seed::WebSeed;

use super::normalize::{
    ByteResponse, error_response, normalize_downloads, sha256, wait_downloads, wait_status,
};
use super::target::{Target, TargetSpec, descriptor};

async fn range_error(response: reqwest::Response) -> Value {
    let content_range = response
        .headers()
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let error = error_response(response).await;
    json!({ "error": error, "content_range": content_range })
}

fn file_state(path: &Path) -> Value {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() == 0 => json!("zero"),
        Ok(meta) => json!(meta.len()),
        Err(_) => json!("absent"),
    }
}

async fn p07_cold_play<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    let payload = built.files[0].1.clone();
    let descriptor = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "e1.mp4",
        "series",
        "tt70:1:1",
        "mock.addon",
    );
    target.place_torrent(built).await;
    let head = ByteResponse::read(target.play_head(&descriptor).await, "e1.mp4").await;
    let empty_after_head = normalize_downloads(&json!({
        "downloads": super::common::wait_empty_downloads(target).await,
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }));
    let invalid = range_error(target.play_range(&descriptor, "bytes=999999-").await).await;
    let empty_after_invalid = normalize_downloads(&json!({
        "downloads": super::common::wait_empty_downloads(target).await,
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }));
    let zero_response = target.play_range(&descriptor, "bytes=0-0").await;
    let zero = ByteResponse::read(zero_response, "e1.mp4").await;
    assert_eq!(zero.status, 206);
    assert_eq!(zero.sha256, sha256(&payload[..1]));
    let created = wait_downloads(target, "the entry", Duration::from_secs(60), |items| {
        items
            .first()
            .and_then(|item| item.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|status| status == "downloading" || status == "complete")
    })
    .await;
    let created = normalize_downloads(&json!({
        "downloads": [{
            "infoHash": created[0].get("infoHash"),
            "filename": created[0].get("filename"),
            "status": "started",
            "prefetch": created[0].get("prefetch"),
            "paused": created[0].get("paused"),
            "bytes": created[0].get("bytes"),
        }],
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }));
    let other = file_state(
        &target
            .cache_dir()
            .join(built.hash.to_string())
            .join("Show/e2.mp4"),
    );
    let full = ByteResponse::read(target.play(&descriptor).await, "e1.mp4").await;
    assert_eq!(full.status, 200);
    assert_eq!(full.sha256, sha256(&payload));
    let complete = wait_status(
        target,
        &built.hash.to_string(),
        "e1.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    let complete = normalize_downloads(&json!({
        "downloads": complete,
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }));
    let head_after = ByteResponse::read(target.play_head(&descriptor).await, "e1.mp4").await;
    json!({
        "head": head,
        "empty_after_head": empty_after_head,
        "invalid": invalid,
        "empty_after_invalid": empty_after_invalid,
        "zero": zero,
        "created": created,
        "other_file": other,
        "full": full,
        "complete": complete,
        "head_after": head_after,
    })
}

#[tokio::test]
#[ignore]
async fn p07_cold_play_head_and_ranges() {
    let payload_a = content(70, 96 * 1024);
    let payload_b = content(71, 32 * 1024);
    let seed = WebSeed::start(vec![
        ("Show/e1.mp4".to_string(), payload_a.clone()),
        ("Show/e2.mp4".to_string(), payload_b.clone()),
    ])
    .await;
    seed.gate().open();
    seed.set_throttle(Some(64 * 1024));
    let built = TorrentBuilder::new("Show")
        .piece_len(16 * 1024)
        .file("Show/e1.mp4", payload_a)
        .file("Show/e2.mp4", payload_b)
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p07_cold_play, built);
}

async fn p08_measure<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    let descriptor = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "movie.mp4",
        "movie",
        "tt80",
        "mock.addon",
    );
    target.place_torrent(built).await;
    json!({ "response": ByteResponse::read(target.play(&descriptor).await, "movie.mp4").await })
}

#[tokio::test]
#[ignore]
async fn p08_stream_while_downloading() {
    let payload = content(80, 256 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    seed.set_throttle(Some(64 * 1024));
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(16 * 1024)
        .single(payload)
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p08_measure, built);
}

async fn p09_disconnect<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    let descriptor = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "movie.mp4",
        "movie",
        "tt90",
        "mock.addon",
    );
    target.place_torrent(built).await;
    let mut response = target.play(&descriptor).await;
    assert_eq!(response.status(), 200);
    let first = response
        .chunk()
        .await
        .expect("a first chunk")
        .expect("bytes");
    assert!(!first.is_empty());
    drop(response);
    let complete = wait_status(
        target,
        &built.hash.to_string(),
        "movie.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    let complete = normalize_downloads(&json!({
        "downloads": complete,
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }));
    let path = target
        .cache_dir()
        .join(built.hash.to_string())
        .join("movie.mp4");
    let bytes = tokio::fs::read(&path).await.expect("the completed file");
    json!({ "complete": complete, "sha256": sha256(&bytes) })
}

#[tokio::test]
#[ignore]
async fn p09_disconnect_continues_download() {
    let payload = content(90, 256 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    seed.set_throttle(Some(128 * 1024));
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(16 * 1024)
        .single(payload)
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p09_disconnect, built);
}

async fn p10_cached_without_backend<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    let payload = built.files[0].1.clone();
    let descriptor = descriptor(
        built.hash,
        Some(0),
        &[],
        &[],
        "movie.mp4",
        "movie",
        "tt100",
        "mock.addon",
    );
    target.place_torrent(built).await;
    let warm = target.play(&descriptor).await;
    assert_eq!(warm.status(), 200);
    let _ = warm.bytes().await.expect("the warm body");
    wait_status(
        target,
        &built.hash.to_string(),
        "movie.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    target.detach_backend().await;
    let full = ByteResponse::read(target.play(&descriptor).await, "movie.mp4").await;
    let head = ByteResponse::read(target.play_head(&descriptor).await, "movie.mp4").await;
    let range = ByteResponse::read(
        target.play_range(&descriptor, "bytes=10-19").await,
        "movie.mp4",
    )
    .await;
    let suffix = ByteResponse::read(
        target.play_range(&descriptor, "bytes=-16").await,
        "movie.mp4",
    )
    .await;
    assert_eq!(full.sha256, sha256(&payload));
    json!({ "full": full, "head": head, "range": range, "suffix": suffix })
}

#[tokio::test]
#[ignore]
async fn p10_cached_play_with_backend_stopped() {
    let payload = content(100, 128 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(16 * 1024)
        .single(payload)
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p10_cached_without_backend, built);
}

async fn p12_untargeted<T: Target>(target: &T, built: &BuiltTorrent) -> Value {
    target.place_torrent(built).await;
    let untargeted = descriptor(
        built.hash,
        None,
        &[],
        &[],
        "video",
        "movie",
        "tt120",
        "mock.addon",
    );
    let explicit = descriptor(
        built.hash,
        Some(1),
        &[],
        &[],
        "movie2.mp4",
        "movie",
        "tt120",
        "mock.addon",
    );
    let untargeted = ByteResponse::read(target.play_head(&untargeted).await, "movie.mp4").await;
    let explicit = ByteResponse::read(target.play_head(&explicit).await, "movie2.mp4").await;
    json!({ "untargeted": untargeted, "explicit": explicit })
}

#[tokio::test]
#[ignore]
async fn p12_untargeted_picks_largest_video() {
    let seed = WebSeed::start(vec![
        ("Show/sample.mkv".to_string(), content(121, 200 * 1024)),
        ("Show/movie.mp4".to_string(), content(122, 150 * 1024)),
        ("Show/movie2.mp4".to_string(), content(123, 120 * 1024)),
        ("Show/notes.txt".to_string(), content(124, 300 * 1024)),
    ])
    .await;
    seed.gate().open();
    let built = TorrentBuilder::new("Show")
        .piece_len(16 * 1024)
        .file("Show/sample.mkv", content(121, 200 * 1024))
        .file("Show/movie.mp4", content(122, 150 * 1024))
        .file("Show/movie2.mp4", content(123, 120 * 1024))
        .file("Show/notes.txt", content(124, 300 * 1024))
        .url_list(seed.url().as_str())
        .build();
    parity!(TargetSpec::default(), p12_untargeted, built);
}

async fn p16_metadata_timeout<T: Target>(
    target: &T,
    descriptor: &stremio_debrief::core::stremio::PlayDescriptor,
) -> Value {
    let first = range_error(target.play(descriptor).await).await;
    let after_first = normalize_downloads(&target.downloads_json().await);
    target.restart().await;
    let second = range_error(target.play(descriptor).await).await;
    let after_second = normalize_downloads(&target.downloads_json().await);
    json!({
        "first": first,
        "after_first": after_first,
        "second": second,
        "after_second": after_second,
    })
}

#[tokio::test]
#[ignore]
async fn p16_metadata_never_arrives() {
    let hash: stremio_debrief::core::torrent::InfoHash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        .parse()
        .expect("a valid hash");
    let descriptor = descriptor(
        hash,
        Some(0),
        &[],
        &[],
        "movie.mp4",
        "movie",
        "tt160",
        "mock.addon",
    );
    let spec = TargetSpec {
        metadata_timeout_ms: 500,
        ..Default::default()
    };
    parity!(spec, p16_metadata_timeout, descriptor);
}
