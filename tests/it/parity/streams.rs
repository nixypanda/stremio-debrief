use serde_json::{Value, json};

use crate::support::Reply;
use crate::support::mock_addon::MockAddon;
use crate::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};
use crate::support::web_seed::WebSeed;

use super::common::{complete_file, torrent_files};
use super::normalize::normalize_streams;
use super::target::{SourceSpec, Target, TargetSpec, descriptor};

const HEX: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE32: &str = "MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U";

async fn p03_classify<T: Target>(
    target: &T,
    addon: &MockAddon,
    stored: &BuiltTorrent,
    fetched: &BuiltTorrent,
    oversized: &BuiltTorrent,
) -> Value {
    let base = addon.base_url();
    addon.stream(
        "movie",
        "tt30",
        json!([
            { "infoHash": HEX, "fileIdx": 0, "name": "hex" },
            { "infoHash": BASE32, "name": "base32" },
            {
                "url": "magnet:?xt=urn:btih:1111111111111111111111111111111111111111&dn=magnet-name&tr=http%3A%2F%2Ftracker.example%2Fannounce",
                "name": "magnet"
            },
            { "torrentUrl": format!("{base}/fetched.torrent"), "fileIdx": 0, "name": "torrent-url", "behaviorHints": { "filename": "fetched.mp4" } },
            { "url": format!("{base}/stored.torrent"), "name": "url-torrent" },
            { "url": "http://example.com/video.mp4", "name": "plain" },
            { "infoHash": HEX, "fileIdx": -1, "name": "negative-file" },
            { "infoHash": HEX, "fileIdx": 1.5, "name": "fractional-file" },
            { "torrentUrl": format!("{base}/oversized.torrent"), "name": "oversized" },
        ]),
    );
    addon.torrent("/fetched.torrent", fetched.bytes.clone());
    addon.torrent("/stored.torrent", stored.bytes.clone());
    addon.torrent("/oversized.torrent", oversized.bytes.clone());

    let response = target.get("stream/movie/tt30.json").await;
    assert_eq!(response.status(), 200);
    let value: Value = response.json().await.expect("a streams response");
    json!({
        "streams": normalize_streams(&value, &TargetSpec::default().key()),
        "torrent_files": torrent_files(target.state_dir()),
    })
}

#[tokio::test]
#[ignore]
async fn p03_stream_classification() {
    let addon = MockAddon::start().await;
    let stored = TorrentBuilder::new("stored.mp4")
        .single(content(30, 4096))
        .build();
    let fetched = TorrentBuilder::new("fetched.mp4")
        .single(content(31, 4096))
        .announce("http://tracker.example/announce")
        .build();
    let oversized = TorrentBuilder::new("oversized.mp4")
        .single(content(32, 64))
        .build();
    addon.torrent_reply(
        "/oversized.torrent",
        Reply::bytes("application/x-bittorrent", vec![0u8; 16 * 1024 * 1024 + 1]),
    );
    let spec = TargetSpec {
        sources: vec![SourceSpec {
            name: None,
            manifest_url: addon.manifest_url(),
            manifest: None,
        }],
        ..Default::default()
    };
    parity!(spec, p03_classify, addon, stored, fetched, oversized);
}

async fn p04_merge<T: Target>(target: &T, addon: &MockAddon) -> Value {
    let hash = "2222222222222222222222222222222222222222";
    addon.route(
        "/a/stream/movie/tt40.json",
        Reply::json(json!({
            "streams": [{
                "infoHash": hash,
                "fileIdx": 0,
                "name": "from-a",
                "sources": ["tracker:http://tracker-a.example/announce"]
            }]
        })),
    );
    addon.route("/b/stream/movie/tt40.json", Reply::status(500));
    addon.route(
        "/c/stream/movie/tt40.json",
        Reply::json(json!({
            "streams": [{
                "infoHash": hash.to_uppercase(),
                "fileIdx": 0,
                "name": "from-c",
                "sources": ["tracker:http://tracker-c.example/announce"]
            }]
        })),
    );
    let response = target.get("stream/movie/tt40.json").await;
    assert_eq!(response.status(), 200);
    let value: Value = response.json().await.expect("a streams response");
    normalize_streams(&value, &TargetSpec::default().key())
}

#[tokio::test]
#[ignore]
async fn p04_duplicate_streams_merge_trackers_and_tolerate_failure() {
    let addon = MockAddon::start().await;
    let manifest = |id: &str, name: &str| {
        Some(json!({
            "id": id,
            "name": name,
            "resources": ["stream"],
            "types": ["movie"]
        }))
    };
    let sources = ["a", "b", "c"]
        .iter()
        .enumerate()
        .map(|(index, prefix)| SourceSpec {
            name: Some(format!("source-{prefix}")),
            manifest_url: format!("{}/{prefix}/manifest.json", addon.base_url()),
            manifest: manifest(&format!("source-{index}"), &format!("Source {prefix}")),
        })
        .collect();
    let spec = TargetSpec {
        sources,
        ..Default::default()
    };
    parity!(spec, p04_merge, addon);
}

async fn p05_stored_first<T: Target>(
    target: &T,
    addon: &MockAddon,
    cached: &BuiltTorrent,
) -> Value {
    let cached_hash = cached.hash.to_string();
    let cached_descriptor = descriptor(
        cached.hash,
        Some(0),
        &[],
        &[],
        "movie-a.mp4",
        "movie",
        "tt50",
        "mock.addon",
    );
    let downloads = complete_file(
        target,
        cached,
        &cached_descriptor,
        "movie-a.mp4",
        &cached.files[0].1,
    )
    .await;
    addon.stream(
        "movie",
        "tt50",
        json!([
            { "infoHash": "3333333333333333333333333333333333333333", "fileIdx": 0, "name": "third" },
            { "infoHash": cached_hash, "fileIdx": 0, "name": "same-as-stored" },
            { "infoHash": "4444444444444444444444444444444444444444", "fileIdx": 0, "name": "second" }
        ]),
    );
    let response = target.get("stream/movie/tt50.json").await;
    assert_eq!(response.status(), 200);
    let value: Value = response.json().await.expect("a streams response");
    json!({
        "streams": normalize_streams(&value, &TargetSpec::default().key()),
        "downloads": super::normalize::normalize_downloads(
            &json!({ "downloads": downloads, "cacheBytes": 0, "cacheLimitBytes": 0 })
        )["downloads"].clone(),
    })
}

#[tokio::test]
#[ignore]
async fn p05_stored_first_and_order_preserved() {
    let addon = MockAddon::start().await;
    let payload = content(50, 64 * 1024);
    let seed = WebSeed::start(vec![("movie-a.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    let cached = TorrentBuilder::new("movie-a.mp4")
        .piece_len(16 * 1024)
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
    parity!(spec, p05_stored_first, addon, cached);
}
