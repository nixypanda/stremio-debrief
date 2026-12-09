#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use stremio_debrief::core::stremio::PlayDescriptor;

use crate::support::torrent_builder::BuiltTorrent;
use crate::support::web_seed::WebSeed;

use super::normalize::{wait_downloads, wait_status};
use super::target::Target;

pub async fn seed_torrent(built: &BuiltTorrent) -> WebSeed {
    let seed = WebSeed::start(built.files.clone()).await;
    seed.gate().open();
    seed
}

pub async fn complete_file<T: Target>(
    target: &T,
    built: &BuiltTorrent,
    descriptor: &PlayDescriptor,
    filename: &str,
    expected: &[u8],
) -> Vec<Value> {
    target.place_torrent(built).await;
    let response = target.play(descriptor).await;
    assert_eq!(response.status(), 200);
    let body = response.bytes().await.expect("the file body");
    assert_eq!(body.as_ref(), expected);
    wait_status(
        target,
        &built.hash.to_string(),
        filename,
        "complete",
        Duration::from_secs(120),
    )
    .await
}

pub async fn complete_range<T: Target>(
    target: &T,
    built: &BuiltTorrent,
    descriptor: &PlayDescriptor,
    filename: &str,
    range: &str,
) -> Vec<Value> {
    target.place_torrent(built).await;
    let response = target.play_range(descriptor, range).await;
    assert_eq!(response.status(), 206);
    let _ = response.bytes().await.expect("the range body");
    wait_status(
        target,
        &built.hash.to_string(),
        filename,
        "complete",
        Duration::from_secs(120),
    )
    .await
}

pub fn torrent_files(state_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(state_dir.join("torrents"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

pub async fn wait_for_files<T: Target>(
    target: &T,
    what: &str,
    timeout: Duration,
    done: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let files = torrent_files(target.state_dir());
        if done(&files) {
            return files;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {files:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn wait_empty_downloads<T: Target>(target: &T) -> Vec<Value> {
    wait_downloads(target, "no downloads", Duration::from_secs(30), |items| {
        items.is_empty()
    })
    .await
}

pub async fn post_result(response: reqwest::Response) -> Value {
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        });
    let error = if content_type.as_deref() == Some("application/json") {
        response.json::<Value>().await.ok().and_then(|value| {
            value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
    } else {
        None
    };
    json!({
        "status": status,
        "location": location,
        "content_type": content_type,
        "error": error,
    })
}

pub async fn wait_post<T: Target>(target: &T, path: &str, status: u16) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let result = post_result(target.post(path).await).await;
        if result["status"] == json!(status) {
            return result;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for POST {path} to be {status}: {result}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
