use std::time::Duration;

use serde_json::{Value, json};

use crate::support::mock_addon::MockAddon;
use crate::support::torrent_builder::{BuiltTorrent, TorrentBuilder, content};
use crate::support::web_seed::WebSeed;

use super::normalize::{find_download, normalize_downloads, wait_downloads, wait_status};
use super::target::{SourceSpec, Target, TargetSpec, descriptor};

async fn pack(name: &str, files: &[(&str, u64)]) -> (BuiltTorrent, WebSeed) {
    let payloads: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(filename, seed)| (format!("{name}/{filename}"), content(*seed, 256 * 1024)))
        .collect();
    let seed = WebSeed::start(payloads.clone()).await;
    seed.gate().open();
    let mut builder = TorrentBuilder::new(name).piece_len(32 * 1024);
    for (path, bytes) in payloads {
        builder = builder.file(&path, bytes);
    }
    (builder.url_list(seed.url().as_str()).build(), seed)
}

fn serve_episode(addon: &MockAddon, id: &str, pack: &BuiltTorrent, file_idx: u32) {
    addon.stream(
        "series",
        id,
        json!([{
            "infoHash": pack.hash.to_string(),
            "fileIdx": file_idx,
            "name": format!("pack-{file_idx}")
        }]),
    );
}

fn meta_videos(addon: &MockAddon, series: &str, count: u32) {
    addon.meta(
        "series",
        series,
        json!({
            "id": series,
            "type": "series",
            "videos": (1..=count)
                .map(|number| json!({
                    "id": format!("{series}:1:{number}"),
                    "season": 1,
                    "episode": number
                }))
                .collect::<Vec<Value>>()
        }),
    );
}

fn downloads_value(items: Vec<Value>) -> Value {
    normalize_downloads(&json!({
        "downloads": items,
        "cacheBytes": Value::Null,
        "cacheLimitBytes": Value::Null,
    }))
}

async fn p20_prefetch_chain<T: Target>(target: &T, pack: &BuiltTorrent) -> Value {
    let hash = pack.hash.to_string();
    target.place_torrent(pack).await;
    let e1 = descriptor(
        pack.hash,
        Some(0),
        &[],
        &[],
        "e1.mp4",
        "series",
        "tt200:1:1",
        "stream-addon",
    );
    let e2 = descriptor(
        pack.hash,
        Some(1),
        &[],
        &[],
        "e2.mp4",
        "series",
        "tt200:1:2",
        "stream-addon",
    );
    let played = target.play(&e1).await;
    assert_eq!(played.status(), 200);
    let _ = played.bytes().await.expect("the e1 body");
    wait_status(
        target,
        &hash,
        "e1.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    let after_e1 = wait_downloads(
        target,
        "the e2 prefetch",
        Duration::from_secs(120),
        |items| {
            let item = find_download(items, &hash, "e2.mp4");
            item.and_then(|item| item.get("prefetch")) == Some(&json!(true))
                && item.and_then(|item| item.get("status")) == Some(&json!("complete"))
        },
    )
    .await;
    assert!(find_download(&after_e1, &hash, "e3.mp4").is_none());
    let played = target.play(&e2).await;
    assert_eq!(played.status(), 200);
    let _ = played.bytes().await.expect("the e2 body");
    let after_e2 = wait_downloads(
        target,
        "the e3 prefetch",
        Duration::from_secs(120),
        |items| {
            let e3 = find_download(items, &hash, "e3.mp4");
            e3.and_then(|item| item.get("prefetch")) == Some(&json!(true))
                && e3.and_then(|item| item.get("status")) == Some(&json!("complete"))
                && find_download(items, &hash, "e2.mp4").and_then(|item| item.get("prefetch"))
                    == Some(&json!(false))
        },
    )
    .await;
    json!({ "after_e1": downloads_value(after_e1), "after_e2": downloads_value(after_e2) })
}

#[tokio::test]
#[ignore]
async fn p20_prefetch_happy_path() {
    let streams = MockAddon::start().await;
    let meta = MockAddon::start().await;
    let (pack, _seed) = pack(
        "Pack",
        &[
            ("e1.mp4", 200),
            ("e2.mp4", 201),
            ("e3.mp4", 202),
            ("e4.mp4", 203),
        ],
    )
    .await;
    for (index, number) in (1..=4).enumerate() {
        serve_episode(&streams, &format!("tt200:1:{number}"), &pack, index as u32);
    }
    meta_videos(&meta, "tt200", 4);
    let spec = TargetSpec {
        prefetch_episodes: 1,
        sources: vec![SourceSpec {
            name: None,
            manifest_url: streams.manifest_url(),
            manifest: Some(json!({
                "id": "stream-addon",
                "name": "Streams",
                "resources": ["stream"],
                "types": ["series"]
            })),
        }],
        metadata_source: Some(meta.manifest_url()),
        ..Default::default()
    };
    parity!(spec, p20_prefetch_chain, pack);
}

async fn p21_prefetch_paused<T: Target>(target: &T, pack: &BuiltTorrent) -> Value {
    let hash = pack.hash.to_string();
    target.place_torrent(pack).await;
    let e1 = descriptor(
        pack.hash,
        Some(0),
        &[],
        &[],
        "e1.mp4",
        "series",
        "tt210:1:1",
        "stream-addon",
    );
    let e2 = descriptor(
        pack.hash,
        Some(1),
        &[],
        &[],
        "e2.mp4",
        "series",
        "tt210:1:2",
        "stream-addon",
    );
    let played = target.play(&e1).await;
    assert_eq!(played.status(), 200);
    let _ = played.bytes().await.expect("the e1 body");
    wait_status(
        target,
        &hash,
        "e2.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    let paused =
        super::common::wait_post(target, &format!("torrents/{}/pause", pack.hash), 303).await;
    let played = target.play(&e2).await;
    assert_eq!(played.status(), 200);
    let _ = played.bytes().await.expect("the e2 body");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let value = target.downloads_json().await;
        let items = value
            .get("downloads")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            find_download(&items, &hash, "e3.mp4").is_none(),
            "e3 was prefetched while the pack was paused"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let resumed =
        super::common::wait_post(target, &format!("torrents/{}/resume", pack.hash), 303).await;
    let after_resume = wait_downloads(
        target,
        "the e3 prefetch",
        Duration::from_secs(120),
        |items| {
            let e3 = find_download(items, &hash, "e3.mp4");
            e3.and_then(|item| item.get("prefetch")) == Some(&json!(true))
                && e3.and_then(|item| item.get("status")) == Some(&json!("complete"))
        },
    )
    .await;
    json!({ "paused": paused, "resumed": resumed, "after_resume": downloads_value(after_resume) })
}

#[tokio::test]
#[ignore]
async fn p21_prefetch_respects_pause() {
    let streams = MockAddon::start().await;
    let meta = MockAddon::start().await;
    let (pack, _seed) = pack("Pack", &[("e1.mp4", 210), ("e2.mp4", 211), ("e3.mp4", 212)]).await;
    for (index, number) in (1..=3).enumerate() {
        serve_episode(&streams, &format!("tt210:1:{number}"), &pack, index as u32);
    }
    meta_videos(&meta, "tt210", 3);
    let spec = TargetSpec {
        prefetch_episodes: 1,
        sources: vec![SourceSpec {
            name: None,
            manifest_url: streams.manifest_url(),
            manifest: Some(json!({
                "id": "stream-addon",
                "name": "Streams",
                "resources": ["stream"],
                "types": ["series"]
            })),
        }],
        metadata_source: Some(meta.manifest_url()),
        ..Default::default()
    };
    parity!(spec, p21_prefetch_paused, pack);
}

async fn p23_switch_and_restart<T: Target>(
    target: &T,
    pack_a: &BuiltTorrent,
    pack_b: &BuiltTorrent,
    no_prefetch: &TargetSpec,
) -> Value {
    target.place_torrent(pack_a).await;
    target.place_torrent(pack_b).await;
    let a1 = descriptor(
        pack_a.hash,
        Some(0),
        &[],
        &[],
        "a1.mp4",
        "series",
        "tt230:1:1",
        "stream-addon",
    );
    let b1 = descriptor(
        pack_b.hash,
        Some(0),
        &[],
        &[],
        "b1.mp4",
        "series",
        "tt231:1:1",
        "stream-addon",
    );
    let played = target.play(&a1).await;
    assert_eq!(played.status(), 200);
    let _ = played.bytes().await.expect("the a1 body");
    wait_status(
        target,
        &pack_a.hash.to_string(),
        "a2.mp4",
        "complete",
        Duration::from_secs(120),
    )
    .await;
    let played = target.play(&b1).await;
    assert_eq!(played.status(), 200);
    let _ = played.bytes().await.expect("the b1 body");
    wait_downloads(
        target,
        "the b2 prefetch",
        Duration::from_secs(120),
        |items| find_download(items, &pack_b.hash.to_string(), "b2.mp4").is_some(),
    )
    .await;
    let before_restart = normalize_downloads(&target.downloads_json().await);
    target.restart_with(no_prefetch).await;
    let after_restart = normalize_downloads(&target.downloads_json().await);
    json!({ "before_restart": before_restart, "after_restart": after_restart })
}

#[tokio::test]
#[ignore]
async fn p23_switch_and_restart_without_prefetch() {
    let streams = MockAddon::start().await;
    let meta = MockAddon::start().await;
    let (pack_a, _seed_a) = pack(
        "PackA",
        &[("a1.mp4", 230), ("a2.mp4", 231), ("a3.mp4", 232)],
    )
    .await;
    let (pack_b, seed_b) = pack("PackB", &[("b1.mp4", 233), ("b2.mp4", 234)]).await;
    seed_b.set_throttle(Some(8 * 1024));
    for (index, number) in (1..=3).enumerate() {
        serve_episode(
            &streams,
            &format!("tt230:1:{number}"),
            &pack_a,
            index as u32,
        );
    }
    for (index, number) in (1..=2).enumerate() {
        serve_episode(
            &streams,
            &format!("tt231:1:{number}"),
            &pack_b,
            index as u32,
        );
    }
    meta_videos(&meta, "tt230", 3);
    meta_videos(&meta, "tt231", 2);
    let spec = TargetSpec {
        prefetch_episodes: 1,
        sources: vec![SourceSpec {
            name: None,
            manifest_url: streams.manifest_url(),
            manifest: Some(json!({
                "id": "stream-addon",
                "name": "Streams",
                "resources": ["stream"],
                "types": ["series"]
            })),
        }],
        metadata_source: Some(meta.manifest_url()),
        ..Default::default()
    };
    let no_prefetch = TargetSpec {
        prefetch_episodes: 0,
        ..spec.clone()
    };
    parity!(spec, p23_switch_and_restart, pack_a, pack_b, no_prefetch);
}
