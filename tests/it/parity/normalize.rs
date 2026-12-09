use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use stremio_debrief::core::stremio::{PlayDescriptor, PlayKey};
use stremio_debrief::core::torrent::FileChoice;

use super::target::Target;

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ByteResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub sha256: String,
    pub bytes: usize,
}

const COMPARED_HEADERS: [&str; 6] = [
    "content-type",
    "accept-ranges",
    "content-length",
    "content-range",
    "content-disposition",
    "cache-control",
];

fn proper_type(filename: &str) -> Option<&'static str> {
    let extension = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())?;
    match extension.as_str() {
        "mkv" => Some("video/x-matroska"),
        "mp4" => Some("video/mp4"),
        "m4v" => Some("video/x-m4v"),
        "avi" => Some("video/x-msvideo"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "ts" | "m2ts" => Some("video/mp2t"),
        "vtt" => Some("text/vtt"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "mp3" => Some("audio/mpeg"),
        "zip" => Some("application/zip"),
        _ => None,
    }
}

fn normalize_content_type(value: &str, filename: &str) -> String {
    let declared = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .is_some_and(|ext| ["mkv", "m4v", "avi", "m2ts"].contains(&ext.as_str()));
    if declared && value == "application/octet-stream" {
        return proper_type(filename)
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string());
    }
    value.to_string()
}

impl ByteResponse {
    pub async fn read(response: reqwest::Response, filename: &str) -> Self {
        let status = response.status().as_u16();
        let headers = COMPARED_HEADERS
            .iter()
            .filter_map(|name| {
                let value = response.headers().get(*name)?;
                let value = value.to_str().ok()?;
                let value = if *name == "content-type" {
                    normalize_content_type(value, filename)
                } else {
                    value.to_string()
                };
                Some((name.to_string(), value))
            })
            .collect();
        let body = response.bytes().await.expect("a response body");
        let sha256: String = Sha256::digest(&body)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            status,
            headers,
            sha256,
            bytes: body.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ErrorResponse {
    pub status: u16,
    pub error: String,
}

pub async fn error_response(response: reqwest::Response) -> ErrorResponse {
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    ErrorResponse {
        status,
        error: body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

pub fn cors_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for name in [
        "access-control-allow-origin",
        "access-control-allow-methods",
        "access-control-allow-headers",
        "access-control-expose-headers",
        "access-control-allow-private-network",
    ] {
        if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
            out.push((name.to_string(), value.to_string()));
        }
    }
    out
}

fn normalize_manifest_id(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_str) {
        Some("local.stremio.cache") => json!("stremio.debrief"),
        Some(id) => json!(id),
        None => value.cloned().unwrap_or(Value::Null),
    }
}

pub fn normalize_manifest(value: &Value, base_url: &str, token: &str) -> Value {
    let logo = value
        .get("logo")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .strip_prefix(base_url)
        .unwrap_or_default();
    let mut types: Vec<String> = value
        .get("types")
        .and_then(Value::as_array)
        .map(|types| {
            types
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    types.sort();
    types.dedup();
    json!({
        "id": normalize_manifest_id(value.get("id")),
        "resources": value.get("resources"),
        "catalogs": value.get("catalogs"),
        "behaviorHints": value.get("behaviorHints"),
        "types": types,
        "logo": logo,
        "logo_is_ours": logo == format!("/{token}/assets/logo.png"),
        "has_name": value.get("name").and_then(Value::as_str).is_some_and(|name| !name.is_empty()),
        "has_description": value.get("description").and_then(Value::as_str).is_some_and(|description| !description.is_empty()),
        "has_version": value.get("version").and_then(Value::as_str).is_some_and(|version| !version.is_empty()),
    })
}

fn descriptor_json(descriptor: &PlayDescriptor) -> Value {
    json!({
        "infoHash": descriptor.torrent.hash.to_string(),
        "fileIdx": match descriptor.torrent.choice {
            FileChoice::Exact(idx) => json!(idx.get()),
            FileChoice::LargestVideo => Value::Null,
        },
        "sources": descriptor.torrent.trackers.iter().map(|tracker| tracker.url().to_string()).collect::<Vec<_>>(),
        "webSeeds": descriptor.torrent.web_seeds.iter().map(|seed| seed.url().to_string()).collect::<Vec<_>>(),
        "private": descriptor.torrent.private,
        "filename": descriptor.torrent.filename_hint,
        "type": descriptor.origin.content.kind.as_str(),
        "id": descriptor.origin.content.id.to_string(),
        "sourceId": descriptor.origin.source.as_str(),
    })
}

fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, without_nulls(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nulls).collect()),
        other => other,
    }
}

fn normalize_binge_group(group: &str) -> String {
    match group.strip_prefix("cache-local-") {
        Some(suffix) => format!("debrief-{suffix}"),
        None => group.to_string(),
    }
}

fn normalize_behavior_hints(value: Value) -> Value {
    let mut value = without_nulls(value);
    let group = value
        .get("bingeGroup")
        .and_then(Value::as_str)
        .map(normalize_binge_group);
    if let Some(group) = group {
        value["bingeGroup"] = json!(group);
    }
    value
}

pub fn decode_play_link(url: &str, key: &PlayKey) -> Option<PlayDescriptor> {
    let link = url.split("/play/").nth(1)?.split('/').next()?;
    PlayDescriptor::decode(link, key).ok()
}

pub fn normalize_streams(value: &Value, key: &PlayKey) -> Value {
    let streams: Vec<Value> = value
        .get("streams")
        .and_then(Value::as_array)
        .map(|streams| {
            streams
                .iter()
                .map(|stream| {
                    let url = stream.get("url").and_then(Value::as_str).unwrap_or_default();
                    let descriptor = decode_play_link(url, key)
                        .map(|descriptor| descriptor_json(&descriptor))
                        .unwrap_or_else(|| json!({ "undecodable": url }));
                    let name = stream.get("name").and_then(Value::as_str).unwrap_or_default();
                    let marker = if name.contains('✓') { "cached" } else { "downloadable" };
                    let label = name
                        .split_once('\n')
                        .map(|(_, label)| label.trim())
                        .unwrap_or_else(|| name.trim());
                    json!({
                        "marker": marker,
                        "label": label,
                        "description": stream.get("description").cloned().unwrap_or(Value::Null),
                        "subtitles": stream.get("subtitles").cloned().unwrap_or(Value::Null),
                        "behaviorHints": normalize_behavior_hints(stream.get("behaviorHints").cloned().unwrap_or(Value::Null)),
                        "descriptor": descriptor,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "streams": streams,
        "cacheMaxAge": value.get("cacheMaxAge"),
        "staleRevalidate": value.get("staleRevalidate"),
        "staleError": value.get("staleError"),
    })
}

pub fn normalize_downloads(value: &Value) -> Value {
    let downloads: Vec<Value> = value
        .get("downloads")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let status = item
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let status = match status {
                        "metadata" | "verifying" => "pending",
                        other => other,
                    };
                    json!({
                        "infoHash": item.get("infoHash"),
                        "filename": item.get("filename"),
                        "status": status,
                        "prefetch": item.get("prefetch"),
                        "paused": item.get("paused"),
                        "bytes": item.get("bytes"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "downloads": downloads,
        "cacheBytes": value.get("cacheBytes"),
        "cacheLimitBytes": value.get("cacheLimitBytes"),
    })
}

pub async fn wait_downloads<T, F>(
    target: &T,
    what: &str,
    timeout: Duration,
    mut done: F,
) -> Vec<Value>
where
    T: Target,
    F: FnMut(&[Value]) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let value = target.downloads_json().await;
        let items = value
            .get("downloads")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if done(&items) {
            return items;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub fn find_download<'a>(items: &'a [Value], hash: &str, filename: &str) -> Option<&'a Value> {
    items.iter().find(|item| {
        item.get("infoHash").and_then(Value::as_str) == Some(hash)
            && item.get("filename").and_then(Value::as_str) == Some(filename)
    })
}

pub fn status_of<'a>(items: &'a [Value], hash: &str, filename: &str) -> Option<&'a str> {
    find_download(items, hash, filename).and_then(|item| item.get("status").and_then(Value::as_str))
}

pub async fn wait_status<T: Target>(
    target: &T,
    hash: &str,
    filename: &str,
    status: &str,
    timeout: Duration,
) -> Vec<Value> {
    wait_downloads(
        target,
        &format!("{filename} to be {status}"),
        timeout,
        |items| status_of(items, hash, filename) == Some(status),
    )
    .await
}
