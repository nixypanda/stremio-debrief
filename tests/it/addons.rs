use std::sync::Arc;

use data_encoding::BASE32_NOPAD;
use serde_json::{Value, json};
use tempfile::TempDir;

use stremio_debrief::addons::{AddonError, Addons};
use stremio_debrief::core::prefetch::{Meta, MetaVideo};
use stremio_debrief::core::stremio::{
    AddonFlavor, AddonManifest, ContentRef, ManifestUrl, ResourceScope, StreamAddonUrl,
    StreamCandidate, StremioType,
};
use stremio_debrief::core::torrent::{
    FileChoice, FileIdx, InfoHash, Tracker, WebSeed, parse_torrent_file,
};

use crate::support::mock_addon::{Gate, MockAddon, Reply};

const H: &str = "0123456789abcdef0123456789abcdef01234567";

fn hash(raw: &str) -> InfoHash {
    raw.parse().expect("info hash")
}

fn kind(raw: &str) -> StremioType {
    StremioType::parse(raw).expect("kind")
}

fn content(kind_raw: &str, id: &str) -> ContentRef {
    ContentRef {
        kind: kind(kind_raw),
        id: id.parse().expect("content id"),
    }
}

fn series(id: &str) -> ContentRef {
    content("series", id)
}

fn tracker(raw: &str) -> Tracker {
    Tracker::parse(raw).expect("tracker")
}

fn manifest(name: &str, id: Option<&str>, stream: bool, meta: bool) -> AddonManifest {
    let types = vec![kind("series")];
    let scope = || ResourceScope {
        types: Some(types.clone()),
        id_prefixes: None,
    };
    AddonManifest {
        id: id.map(str::to_string),
        name: name.to_string(),
        stream: if stream { vec![scope()] } else { Vec::new() },
        meta: if meta { vec![scope()] } else { Vec::new() },
        types,
        id_prefixes: None,
    }
}

fn source(mock: &MockAddon, path: &str, manifest: AddonManifest) -> StreamAddonUrl {
    StreamAddonUrl {
        url: ManifestUrl::parse(&format!("{}{path}", mock.base_url())).expect("manifest url"),
        flavor: AddonFlavor::Generic,
        manifest,
    }
}

fn state_dir() -> TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(dir.path().join("torrents")).expect("torrents dir");
    dir
}

fn addons(dir: &TempDir, sources: Vec<StreamAddonUrl>) -> Addons {
    addons_with(dir, sources, None)
}

fn addons_with(
    dir: &TempDir,
    sources: Vec<StreamAddonUrl>,
    metadata_source: Option<ManifestUrl>,
) -> Addons {
    Addons::new(
        reqwest::Client::new(),
        dir.path().to_path_buf(),
        sources,
        metadata_source,
    )
}

fn pct(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn magnet(hash: &str, trackers: &[&str], seeds: &[&str], name: Option<&str>) -> String {
    let mut out = format!("magnet:?xt=urn:btih:{hash}");
    for tracker in trackers {
        out.push_str(&format!("&tr={}", pct(tracker)));
    }
    for seed in seeds {
        out.push_str(&format!("&ws={}", pct(seed)));
    }
    if let Some(name) = name {
        out.push_str(&format!("&dn={}", pct(name)));
    }
    out
}

fn str_value(value: &str) -> Vec<u8> {
    bytes_value(value.as_bytes())
}

fn bytes_value(value: &[u8]) -> Vec<u8> {
    let mut out = format!("{}:", value.len()).into_bytes();
    out.extend_from_slice(value);
    out
}

fn int_value(value: i64) -> Vec<u8> {
    format!("i{value}e").into_bytes()
}

fn dict_value(mut entries: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = vec![b'd'];
    for (key, value) in entries {
        out.extend_from_slice(&str_value(key));
        out.extend_from_slice(&value);
    }
    out.push(b'e');
    out
}

fn torrent_bytes(
    name: &str,
    len: u64,
    announce: &[&str],
    web_seed: Option<&str>,
    private: bool,
) -> Vec<u8> {
    let mut info = vec![
        ("length", int_value(len as i64)),
        ("name", str_value(name)),
        ("piece length", int_value(4)),
        ("pieces", bytes_value(&[0u8; 20])),
    ];
    if private {
        info.push(("private", int_value(1)));
    }
    let mut top = vec![("info", dict_value(info))];
    if let Some(announce) = announce.first() {
        top.push(("announce", str_value(announce)));
    }
    if let Some(web_seed) = web_seed {
        top.push(("url-list", str_value(web_seed)));
    }
    dict_value(top)
}

fn stored_torrents(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.path().join("torrents"))
        .expect("torrents")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn s_classify_addon_streams() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("Example", Some("com.example.addon"), true, false),
        )],
    );
    let torrent = torrent_bytes(
        "torrent-name.mkv",
        10,
        &["http://torrent-tracker/announce"],
        Some("http://torrent-seed/file"),
        true,
    );
    let torrent_hash = parse_torrent_file(&torrent).expect("torrent").hash;
    mock.torrent("/a.torrent", torrent.clone());
    mock.torrent("/huge.torrent", vec![0u8; 16 * 1024 * 1024 + 1]);
    let base32 = BASE32_NOPAD.encode(hash(H).as_bytes());
    mock.stream(
        "series",
        "tt1:1:1",
        json!([
            {
                "name": "Hex",
                "description": "hex desc",
                "infoHash": H,
                "fileIdx": 2,
                "sources": ["tracker:http://tracker/1", "dht:x"],
                "behaviorHints": {
                    "filename": "hex.mkv",
                    "videoHash": "vh",
                    "videoSize": 123,
                    "bingeGroup": "bg"
                },
                "subtitles": [{"lang": "en"}]
            },
            {"infoHash": base32},
            {"url": magnet(H, &["http://magnet/announce"], &["http://magnet/seed"], Some("Show E1"))},
            {
                "torrentUrl": format!("{}/a.torrent", mock.base_url()),
                "sources": ["tracker:http://extra/announce"]
            },
            {"url": "https://example.com/video.mp4"},
            {"infoHash": H, "fileIdx": -1},
            {"infoHash": H, "fileIdx": "1"},
            {"torrentUrl": format!("{}/huge.torrent", mock.base_url())}
        ]),
    );

    let listings = addons.streams(&series("tt1:1:1")).await;
    assert_eq!(listings.len(), 1);
    let (id, candidates) = &listings[0];
    assert_eq!(id.as_str(), "com.example.addon");
    assert_eq!(candidates.len(), 4);

    let hex = &candidates[0];
    assert_eq!(hex.torrent.hash, hash(H));
    assert_eq!(hex.torrent.choice, FileChoice::Exact(FileIdx::new(2)));
    assert_eq!(hex.torrent.trackers, vec![tracker("http://tracker/1")]);
    assert!(hex.torrent.web_seeds.is_empty());
    assert!(!hex.torrent.private);
    assert_eq!(hex.torrent.filename_hint.as_deref(), Some("hex.mkv"));
    assert_eq!(hex.label, "Hex");
    assert_eq!(hex.description, "hex desc");
    assert_eq!(hex.binge_group.as_deref(), Some("bg"));
    assert_eq!(hex.video_hash.as_deref(), Some("vh"));
    assert_eq!(hex.video_size, Some(123));
    assert_eq!(hex.subtitles, Some(json!([{"lang": "en"}])));

    let base32 = &candidates[1];
    assert_eq!(base32.torrent.hash, hash(H));
    assert_eq!(base32.torrent.choice, FileChoice::LargestVideo);
    assert_eq!(base32.torrent.filename_hint, None);

    let magnet = &candidates[2];
    assert_eq!(magnet.torrent.hash, hash(H));
    assert_eq!(magnet.torrent.choice, FileChoice::LargestVideo);
    assert_eq!(
        magnet.torrent.trackers,
        vec![tracker("http://magnet/announce")]
    );
    assert_eq!(
        magnet.torrent.web_seeds,
        vec![WebSeed::parse("http://magnet/seed").unwrap()]
    );
    assert_eq!(magnet.torrent.filename_hint.as_deref(), Some("Show E1"));
    assert_eq!(magnet.label, "Example");
    assert_eq!(magnet.description, "Example");

    let from_file = &candidates[3];
    assert_eq!(from_file.torrent.hash, torrent_hash);
    assert_eq!(
        from_file.torrent.trackers,
        vec![
            tracker("http://extra/announce"),
            tracker("http://torrent-tracker/announce")
        ]
    );
    assert_eq!(
        from_file.torrent.web_seeds,
        vec![WebSeed::parse("http://torrent-seed/file").unwrap()]
    );
    assert!(from_file.torrent.private);
    assert_eq!(
        from_file.torrent.filename_hint.as_deref(),
        Some("torrent-name.mkv")
    );

    assert_eq!(
        stored_torrents(&dir),
        vec![format!("{torrent_hash}.torrent")]
    );
    let stored = std::fs::read(
        dir.path()
            .join("torrents")
            .join(format!("{torrent_hash}.torrent")),
    )
    .expect("stored torrent");
    assert_eq!(stored, torrent);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(
            dir.path()
                .join("torrents")
                .join(format!("{torrent_hash}.torrent")),
        )
        .expect("stored torrent metadata")
        .permissions()
        .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[tokio::test]
async fn s_streams_source_failure_table() {
    let rows: Vec<(&str, Reply)> = vec![
        ("status", Reply::status(500)),
        (
            "invalid json",
            Reply::bytes("application/json", b"not json".to_vec()),
        ),
    ];
    for (name, reply) in rows {
        let mock = MockAddon::start().await;
        let dir = state_dir();
        let addons = addons(
            &dir,
            vec![
                source(
                    &mock,
                    "/a/manifest.json",
                    manifest("A", Some("a"), true, false),
                ),
                source(
                    &mock,
                    "/b/manifest.json",
                    manifest("B", Some("b"), true, false),
                ),
            ],
        );
        mock.route("/a/stream/series/tt1:1:1.json", reply);
        mock.route(
            "/b/stream/series/tt1:1:1.json",
            Reply::json(json!({"streams": [{"infoHash": H}]})),
        );
        let listings = addons.streams(&series("tt1:1:1")).await;
        assert_eq!(listings.len(), 1, "{name}");
        assert_eq!(listings[0].0.as_str(), "b", "{name}");
        assert_eq!(listings[0].1.len(), 1, "{name}");
        assert_eq!(listings[0].1[0].torrent.hash, hash(H), "{name}");
    }

    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = addons(
        &dir,
        vec![
            source(
                &mock,
                "/a/manifest.json",
                manifest("A", Some("a"), true, false),
            ),
            source(
                &mock,
                "/b/manifest.json",
                manifest("B", Some("b"), true, false),
            ),
        ],
    );
    mock.route(
        "/a/stream/series/tt1:1:1.json",
        Reply::json(json!({"streams": [
            {"torrentUrl": format!("{}/a/missing.torrent", mock.base_url())},
            {"infoHash": H}
        ]})),
    );
    mock.route("/a/missing.torrent", Reply::status(404));
    mock.route(
        "/b/stream/series/tt1:1:1.json",
        Reply::json(json!({"streams": [{"infoHash": H}]})),
    );
    let listings = addons.streams(&series("tt1:1:1")).await;
    assert_eq!(listings.len(), 2);
    assert_eq!(listings[0].0.as_str(), "a");
    assert_eq!(listings[0].1.len(), 1);
    assert_eq!(listings[0].1[0].torrent.hash, hash(H));
}

#[tokio::test]
async fn s_streams_queried_in_parallel() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = Arc::new(addons(
        &dir,
        vec![
            source(
                &mock,
                "/a/manifest.json",
                manifest("A", Some("a"), true, false),
            ),
            source(
                &mock,
                "/b/manifest.json",
                manifest("B", Some("b"), true, false),
            ),
        ],
    ));
    let gate = Gate::new();
    mock.route(
        "/a/stream/series/tt1:1:1.json",
        Reply::json(json!({"streams": [{"infoHash": H}]})).gate(gate.clone()),
    );
    mock.route(
        "/b/stream/series/tt1:1:1.json",
        Reply::json(json!({"streams": [{"infoHash": H}]})),
    );
    mock.clear_requests();
    let task = tokio::spawn({
        let addons = addons.clone();
        async move { addons.streams(&series("tt1:1:1")).await }
    });
    mock.wait_for_request("/b/stream/series/tt1:1:1.json").await;
    gate.open();
    let listings = task.await.expect("streams task");
    assert_eq!(listings.len(), 2);
}

#[tokio::test]
async fn s_streams_manifest_query_preserved() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let manifest_url = mock.manifest_url_with_query("setting=preserved&x=1");
    let source = StreamAddonUrl {
        url: ManifestUrl::parse(&manifest_url).expect("manifest url"),
        flavor: AddonFlavor::Generic,
        manifest: manifest("A", Some("a"), true, true),
    };
    let addons = addons(&dir, vec![source.clone()]);
    mock.stream("series", "tt1:1:1", json!([{"infoHash": H}]));
    mock.meta("series", "tt1:1:1", json!({"id": "tt1", "videos": []}));
    addons.streams(&series("tt1:1:1")).await;
    addons
        .meta(&source.url, &kind("series"), "tt1:1:1")
        .await
        .expect("meta");
    let requests = mock.requests();
    let stream_request = requests
        .iter()
        .find(|request| request.path == "/stream/series/tt1:1:1.json")
        .expect("stream request");
    assert_eq!(stream_request.method.as_str(), "GET");
    assert!(stream_request.body.is_empty());
    assert_eq!(
        stream_request.query.as_deref(),
        Some("setting=preserved&x=1")
    );
    let meta_request = requests
        .iter()
        .find(|request| request.path == "/meta/series/tt1:1:1.json")
        .expect("meta request");
    assert_eq!(meta_request.query.as_deref(), Some("setting=preserved&x=1"));
}

#[tokio::test]
async fn s_manifest_never_fetched() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let metadata = ManifestUrl::parse(&mock.manifest_url()).expect("metadata url");
    let source = source(
        &mock,
        "/manifest.json",
        manifest("A", Some("a"), true, true),
    );
    let addons = addons_with(&dir, vec![source.clone()], Some(metadata));
    mock.stream("series", "tt1:1:1", json!([{"infoHash": H}]));
    mock.meta("series", "tt1:1:1", json!({"id": "tt1", "videos": []}));
    addons.streams(&series("tt1:1:1")).await;
    addons.meta_sources(&kind("series"), "tt1:1:1").await;
    addons
        .meta(&source.url, &kind("series"), "tt1:1:1")
        .await
        .expect("meta");
    assert!(
        mock.requests()
            .iter()
            .all(|request| !request.path.ends_with("/manifest.json"))
    );
}

async fn torrent_row(
    name: &str,
    serve: impl FnOnce(&MockAddon),
    stream: impl FnOnce(&MockAddon) -> Value,
    expected: bool,
) {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    );
    serve(&mock);
    mock.stream("series", "tt1:1:1", json!([stream(&mock)]));
    let listings = addons.streams(&series("tt1:1:1")).await;
    let candidates: Vec<StreamCandidate> = listings
        .into_iter()
        .flat_map(|(_, candidates)| candidates)
        .collect();
    assert_eq!(candidates.len(), usize::from(expected), "{name}");
    assert_eq!(stored_torrents(&dir).len(), usize::from(expected), "{name}");
}

#[tokio::test]
async fn s_classify_torrent_fetch_table() {
    let torrent = torrent_bytes("movie.mkv", 10, &["http://announce/1"], None, false);

    let redirect = torrent.clone();
    torrent_row(
        "redirect",
        move |mock| {
            mock.torrent_reply("/redirect.torrent", Reply::redirect("/real.torrent"));
            mock.torrent("/real.torrent", redirect);
        },
        |mock| json!({"torrentUrl": format!("{}/redirect.torrent", mock.base_url())}),
        true,
    )
    .await;

    let mut exact = torrent.clone();
    exact.resize(16 * 1024 * 1024, 0);
    torrent_row(
        "exactly the cap",
        move |mock| mock.torrent("/exact.torrent", exact),
        |mock| json!({"torrentUrl": format!("{}/exact.torrent", mock.base_url())}),
        true,
    )
    .await;

    let mut over = torrent.clone();
    over.resize(16 * 1024 * 1024 + 1, 0);
    torrent_row(
        "one byte over the cap",
        move |mock| mock.torrent("/over.torrent", over),
        |mock| json!({"torrentUrl": format!("{}/over.torrent", mock.base_url())}),
        false,
    )
    .await;

    torrent_row(
        "not found",
        |mock| mock.torrent_reply("/missing.torrent", Reply::status(404)),
        |mock| json!({"torrentUrl": format!("{}/missing.torrent", mock.base_url())}),
        false,
    )
    .await;

    torrent_row(
        "not a torrent",
        |mock| mock.torrent("/hello.torrent", b"hello".to_vec()),
        |mock| json!({"torrentUrl": format!("{}/hello.torrent", mock.base_url())}),
        false,
    )
    .await;

    let noext = torrent.clone();
    torrent_row(
        "explicit url without extension",
        move |mock| mock.torrent("/noext", noext),
        |mock| json!({"torrentUrl": format!("{}/noext", mock.base_url())}),
        true,
    )
    .await;

    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    );
    mock.torrent("/proxy.torrent", torrent);
    mock.stream(
        "series",
        "tt1:1:1",
        json!([{
            "torrentUrl": format!("{}/proxy.torrent", mock.base_url()),
            "behaviorHints": {"proxyHeaders": {"request": {"X-Proxy": "yes"}}}
        }]),
    );
    let listings = addons.streams(&series("tt1:1:1")).await;
    assert_eq!(listings[0].1.len(), 1);
    let request = mock
        .requests()
        .into_iter()
        .find(|request| request.path == "/proxy.torrent")
        .expect("torrent request");
    assert_eq!(request.headers.get("x-proxy").expect("header"), "yes");
}

#[tokio::test]
async fn s_manifests_configured_table() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let metadata = ManifestUrl::parse(&format!("{}/metadata/manifest.json", mock.base_url()))
        .expect("metadata url");
    let first = source(
        &mock,
        "/a/manifest.json",
        manifest("A", Some("a.id"), true, false),
    );
    let meta_only = source(
        &mock,
        "/m/manifest.json",
        manifest("Meta", None, false, true),
    );
    let duplicate = source(
        &mock,
        "/dup/manifest.json",
        manifest("A2", Some("a.id"), true, false),
    );
    let addons = addons_with(
        &dir,
        vec![first, meta_only.clone(), duplicate],
        Some(metadata.clone()),
    );
    let manifests = addons.configured_manifests();
    assert_eq!(manifests.len(), 2);
    assert_eq!(manifests[0].0.as_str(), "a.id");
    assert_eq!(manifests[0].1.name, "A");
    assert_eq!(manifests[1].0.as_str(), "Meta");
    assert!(manifests.iter().all(|(id, _)| id.as_str() != "Metadata"));
    let sources = addons.meta_sources(&kind("series"), "tt1:1:1").await;
    assert_eq!(sources, vec![metadata, meta_only.url.clone()]);
}

#[tokio::test]
async fn s_order_meta_table() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = addons(&dir, Vec::new());
    let source = ManifestUrl::parse(&mock.manifest_url()).expect("manifest url");
    mock.meta(
        "series",
        "tt1",
        json!({
            "id": "tt1",
            "videos": [
                {"id": "tt1:1:1", "season": 1, "episode": 1},
                {"id": "tt1:1:2", "season": "1", "episode": 2},
                {"id": "tt1:1:3", "season": 1, "episode": null},
                {"id": 7, "season": 1, "episode": 4},
                {"season": 1, "episode": 5}
            ]
        }),
    );
    let meta = addons
        .meta(&source, &kind("series"), "tt1")
        .await
        .expect("meta");
    assert_eq!(
        meta,
        Meta {
            id: Some("tt1".to_string()),
            videos: vec![
                MetaVideo {
                    id: "tt1:1:1".to_string(),
                    season: Some(1),
                    episode: Some(1)
                },
                MetaVideo {
                    id: "tt1:1:2".to_string(),
                    season: None,
                    episode: Some(2)
                },
                MetaVideo {
                    id: "tt1:1:3".to_string(),
                    season: Some(1),
                    episode: None
                }
            ]
        }
    );
    mock.meta_reply("series", "tt2", Reply::status(500));
    assert!(matches!(
        addons.meta(&source, &kind("series"), "tt2").await,
        Err(AddonError::Failed(_))
    ));
    mock.meta_reply(
        "series",
        "tt3",
        Reply::bytes("application/json", b"not json".to_vec()),
    );
    assert!(matches!(
        addons.meta(&source, &kind("series"), "tt3").await,
        Err(AddonError::Invalid)
    ));
}
