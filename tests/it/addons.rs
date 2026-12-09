use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use stremio_debrief::addons::{AddonError, Addons};
use stremio_debrief::core::prefetch::{Meta, MetaVideo};
use stremio_debrief::core::stremio::{
    AddonFlavor, AddonManifest, ContentRef, ManifestUrl, ResourceScope, SourceId, SourceLabel,
    StreamAddonUrl, StreamCandidate, StremioType, encode_uri_component,
};
use stremio_debrief::core::torrent::{
    FileChoice, FileIdx, InfoHash, Tracker, WebSeed, parse_torrent_file,
};

use crate::support::mock_addon::MockAddon;
use crate::support::{Gate, Reply};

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
    tempfile::tempdir().expect("temp dir")
}

fn make_addons(dir: &TempDir, sources: Vec<StreamAddonUrl>) -> Addons {
    addons_with(dir, sources, None)
}

fn addons_with(
    dir: &TempDir,
    sources: Vec<StreamAddonUrl>,
    metadata_source: Option<ManifestUrl>,
) -> Addons {
    Addons::new(dir.path().to_path_buf(), sources, metadata_source)
}

fn stream_path(kind_raw: &str, id: &str) -> String {
    format!(
        "/stream/{}/{}.json",
        encode_uri_component(kind_raw),
        encode_uri_component(id)
    )
}

fn meta_path(kind_raw: &str, id: &str) -> String {
    format!(
        "/meta/{}/{}.json",
        encode_uri_component(kind_raw),
        encode_uri_component(id)
    )
}

fn bytes_value(value: &[u8]) -> Vec<u8> {
    let mut out = format!("{}:", value.len()).into_bytes();
    out.extend_from_slice(value);
    out
}

fn str_value(value: &str) -> Vec<u8> {
    bytes_value(value.as_bytes())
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
    let Ok(entries) = std::fs::read_dir(dir.path().join("torrents")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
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

fn candidates(listings: Vec<(SourceLabel, Vec<StreamCandidate>)>) -> Vec<StreamCandidate> {
    listings
        .into_iter()
        .flat_map(|(_, candidates)| candidates)
        .collect()
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test]
async fn s_classify_addon_streams() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = make_addons(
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
        &["http://announce/1"],
        Some("http://seed/file"),
        true,
    );
    let torrent_hash = parse_torrent_file(&torrent).expect("torrent").hash;
    mock.torrent("/a.torrent", torrent.clone());
    mock.stream(
        "series",
        "tt1:1:1",
        json!([
            {
                "name": "Hex",
                "description": "hex desc",
                "infoHash": H,
                "fileIdx": 2,
                "behaviorHints": {
                    "filename": "hex.mkv",
                    "videoHash": "vh",
                    "videoSize": 123,
                    "bingeGroup": "bg"
                },
                "subtitles": [{"lang": "en"}]
            },
            {"description": "", "title": "Title fallback", "infoHash": H},
            {"infoHash": H, "fileIdx": null},
            {"infoHash": H, "fileIdx": 1.5},
            {"url": "https://example.com/video.mp4"},
            {
                "torrentUrl": format!("{}/a.torrent", mock.base_url()),
                "sources": ["tracker:http://announce/1"]
            }
        ]),
    );

    let listings = addons.streams(&series("tt1:1:1")).await;
    assert_eq!(listings.len(), 1);
    let (label, candidates) = &listings[0];
    assert_eq!(label.id.as_str(), "com.example.addon");
    assert_eq!(label.name, "Example");
    assert_eq!(candidates.len(), 4);

    let hex = &candidates[0];
    assert_eq!(hex.torrent.hash, hash(H));
    assert_eq!(hex.torrent.choice, FileChoice::Exact(FileIdx::new(2)));
    assert_eq!(hex.torrent.filename_hint.as_deref(), Some("hex.mkv"));
    assert_eq!(hex.label, "Hex");
    assert_eq!(hex.description, "hex desc");
    assert_eq!(hex.binge_group.as_deref(), Some("bg"));
    assert_eq!(hex.video_hash.as_deref(), Some("vh"));
    assert_eq!(hex.video_size, Some(123));
    assert_eq!(hex.subtitles, Some(json!([{"lang": "en"}])));

    assert_eq!(candidates[1].description, "Title fallback");
    assert_eq!(candidates[2].torrent.choice, FileChoice::LargestVideo);

    let from_file = &candidates[3];
    assert_eq!(from_file.torrent.hash, torrent_hash);
    assert_eq!(
        from_file.torrent.trackers,
        vec![tracker("http://announce/1")]
    );
    assert_eq!(
        from_file.torrent.web_seeds,
        vec![WebSeed::parse("http://seed/file").unwrap()]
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
    let stored_path = dir
        .path()
        .join("torrents")
        .join(format!("{torrent_hash}.torrent"));
    assert_eq!(
        std::fs::read(&stored_path).expect("stored torrent"),
        torrent
    );
    #[cfg(unix)]
    {
        assert_eq!(mode(&stored_path), 0o600);
        assert_eq!(mode(&dir.path().join("torrents")), 0o700);
    }
}

#[tokio::test]
async fn s_streams_source_failure_table() {
    let mut json_status = Reply::json(json!({"streams": [{"infoHash": H}]}));
    json_status.status = 500;
    let rows: Vec<(&str, Reply)> = vec![
        ("status", Reply::status(500)),
        ("status with a valid body", json_status),
        (
            "invalid json",
            Reply::bytes("application/json", b"not json".to_vec()),
        ),
        ("non-object json", Reply::json(json!([1, 2]))),
    ];
    for (name, reply) in rows {
        let mock = MockAddon::start().await;
        let dir = state_dir();
        let addons = make_addons(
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
        mock.route(&format!("/a{}", stream_path("series", "tt1:1:1")), reply);
        mock.route(
            &format!("/b{}", stream_path("series", "tt1:1:1")),
            Reply::json(json!({"streams": [{"infoHash": H}]})),
        );
        let listings = addons.streams(&series("tt1:1:1")).await;
        assert_eq!(listings.len(), 1, "{name}");
        assert_eq!(listings[0].0.id.as_str(), "b", "{name}");
        assert_eq!(listings[0].0.name, "B", "{name}");
        assert_eq!(listings[0].1.len(), 1, "{name}");
        assert_eq!(listings[0].1[0].torrent.hash, hash(H), "{name}");
    }

    let mock = MockAddon::start().await;
    let dir = state_dir();
    let mut movie_only = manifest("A", Some("a"), true, false);
    movie_only.types = vec![kind("movie")];
    movie_only.stream = vec![ResourceScope {
        types: Some(vec![kind("movie")]),
        id_prefixes: None,
    }];
    let addons = make_addons(
        &dir,
        vec![
            source(&mock, "/a/manifest.json", movie_only),
            source(
                &mock,
                "/b/manifest.json",
                manifest("B", Some("b"), true, false),
            ),
        ],
    );
    mock.route(
        &format!("/a{}", stream_path("series", "tt1:1:1")),
        Reply::json(json!({"streams": [{"infoHash": H}]})),
    );
    mock.route(
        &format!("/b{}", stream_path("series", "tt1:1:1")),
        Reply::json(json!({"streams": [{"infoHash": H}]})),
    );
    let listings = addons.streams(&series("tt1:1:1")).await;
    assert_eq!(listings.len(), 1);
    assert_eq!(listings[0].0.id.as_str(), "b");
    assert!(
        mock.requests()
            .iter()
            .all(|request| !request.path.starts_with("/a/"))
    );

    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = make_addons(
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
        &format!("/a{}", stream_path("series", "tt1:1:1")),
        Reply::json(json!({"streams": [
            {"torrentUrl": format!("{}/a/missing.torrent", mock.base_url())},
            {"infoHash": H}
        ]})),
    );
    mock.route("/a/missing.torrent", Reply::status(404));
    mock.route(
        &format!("/b{}", stream_path("series", "tt1:1:1")),
        Reply::json(json!({"streams": [{"infoHash": H}]})),
    );
    let listings = addons.streams(&series("tt1:1:1")).await;
    assert_eq!(listings.len(), 2);
    assert_eq!(listings[0].0.id.as_str(), "a");
    assert_eq!(listings[0].1.len(), 1);
    assert_eq!(listings[0].1[0].torrent.hash, hash(H));
}

#[tokio::test]
async fn s_streams_queried_in_parallel() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = Arc::new(make_addons(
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
        &format!("/a{}", stream_path("series", "tt1:1:1")),
        Reply::json(json!({"streams": [{"infoHash": H}]})).gate(gate.clone()),
    );
    mock.route(
        &format!("/b{}", stream_path("series", "tt1:1:1")),
        Reply::json(json!({"streams": [{"infoHash": H}]})),
    );
    mock.clear_requests();
    let task = tokio::spawn({
        let addons = addons.clone();
        async move { addons.streams(&series("tt1:1:1")).await }
    });
    mock.wait_for_request(&format!("/b{}", stream_path("series", "tt1:1:1")))
        .await;
    gate.open();
    let listings = task.await.expect("streams task");
    assert_eq!(listings.len(), 2);
    assert_eq!(listings[0].0.id.as_str(), "a");
    assert_eq!(listings[1].0.id.as_str(), "b");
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
    let addons = make_addons(&dir, vec![source.clone()]);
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
        .find(|request| request.path == stream_path("series", "tt1:1:1"))
        .expect("stream request");
    assert_eq!(stream_request.method.as_str(), "GET");
    assert!(stream_request.body.is_empty());
    assert_eq!(
        stream_request.query.as_deref(),
        Some("setting=preserved&x=1")
    );
    let meta_request = requests
        .iter()
        .find(|request| request.path == meta_path("series", "tt1:1:1"))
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
    let addons = make_addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    );
    serve(&mock);
    mock.stream("series", "tt1:1:1", json!([stream(&mock)]));
    let candidates = candidates(addons.streams(&series("tt1:1:1")).await);
    assert_eq!(candidates.len(), usize::from(expected), "{name}");
    assert_eq!(stored_torrents(&dir).len(), usize::from(expected), "{name}");
}

#[tokio::test]
async fn s_classify_torrent_fetch_table() {
    let torrent = torrent_bytes("movie.mkv", 10, &["http://announce/1"], None, false);

    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = make_addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    );
    mock.torrent_reply("/redirect.torrent", Reply::redirect("/real.torrent"));
    mock.torrent("/real.torrent", torrent.clone());
    mock.stream(
        "series",
        "tt1",
        json!([{"torrentUrl": format!("{}/redirect.torrent", mock.base_url())}]),
    );
    let redirected = candidates(addons.streams(&series("tt1")).await);
    assert_eq!(redirected.len(), 1);
    let real_request = mock
        .requests()
        .into_iter()
        .find(|request| request.path == "/real.torrent")
        .expect("redirected request");
    assert!(real_request.headers.get("referer").is_none());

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

    let not_found = torrent.clone();
    torrent_row(
        "not found with torrent bytes",
        move |mock| {
            let mut reply = Reply::bytes("application/x-bittorrent", not_found);
            reply.status = 404;
            mock.torrent_reply("/missing.torrent", reply);
        },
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
}

#[tokio::test]
async fn s_torrent_fetch_dedup_and_overlap() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = Arc::new(make_addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    ));
    let torrent = torrent_bytes("movie.mkv", 10, &[], None, false);
    let torrent_hash = parse_torrent_file(&torrent).expect("torrent").hash;
    let gate = Gate::new();
    mock.torrent_reply(
        "/t1.torrent",
        Reply::bytes("application/x-bittorrent", torrent.clone()).gate(gate.clone()),
    );
    mock.torrent("/t2.torrent", torrent.clone());
    mock.torrent("/t3.torrent", torrent.clone());
    mock.stream(
        "series",
        "tt1",
        json!([
            {"torrentUrl": format!("{}/t1.torrent", mock.base_url())},
            {"torrentUrl": format!("{}/t1.torrent", mock.base_url())},
            {"torrentUrl": format!("{}/t2.torrent", mock.base_url())},
            {"torrentUrl": format!("{}/t3.torrent", mock.base_url())}
        ]),
    );
    let task = tokio::spawn({
        let addons = addons.clone();
        async move { addons.streams(&series("tt1")).await }
    });
    mock.wait_for_request("/t2.torrent").await;
    gate.open();
    let candidates = candidates(task.await.expect("streams task"));
    assert_eq!(candidates.len(), 4);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.torrent.hash == torrent_hash)
    );
    let requests = mock.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/t1.torrent")
            .count(),
        1
    );
}

#[tokio::test]
async fn s_unwritable_state_drops_stream() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    std::fs::write(dir.path().join("torrents"), b"blocked").expect("blocking file");
    let addons = make_addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    );
    let torrent = torrent_bytes("movie.mkv", 10, &[], None, false);
    mock.torrent("/a.torrent", torrent);
    mock.stream(
        "series",
        "tt1",
        json!([
            {"torrentUrl": format!("{}/a.torrent", mock.base_url())},
            {"infoHash": H}
        ]),
    );
    let candidates = candidates(addons.streams(&series("tt1")).await);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].torrent.hash, hash(H));
}

#[tokio::test]
async fn s_proxy_headers_filtered() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = make_addons(
        &dir,
        vec![source(
            &mock,
            "/manifest.json",
            manifest("A", Some("a"), true, false),
        )],
    );
    let torrent = torrent_bytes("movie.mkv", 10, &[], None, false);
    mock.torrent("/proxy.torrent", torrent);
    mock.stream(
        "series",
        "tt1",
        json!([{
            "torrentUrl": format!("{}/proxy.torrent", mock.base_url()),
            "behaviorHints": {"proxyHeaders": {"request": {
                "X-Proxy": "yes",
                "Host": "evil.example",
                "Connection": "close"
            }}}
        }]),
    );
    let candidates = candidates(addons.streams(&series("tt1")).await);
    assert_eq!(candidates.len(), 1);
    let request = mock
        .requests()
        .into_iter()
        .find(|request| request.path == "/proxy.torrent")
        .expect("torrent request");
    assert_eq!(request.headers.get("x-proxy").expect("header"), "yes");
    let authority = mock.base_url().strip_prefix("http://").expect("http url");
    assert_eq!(request.headers.get("host").expect("host"), authority);
    assert_ne!(
        request
            .headers
            .get("connection")
            .map(|value| value.as_bytes()),
        Some(b"close".as_slice())
    );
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
    assert_eq!(manifests.len(), 3);
    assert_eq!(manifests[0].0.as_ref().map(SourceId::as_str), Some("a.id"));
    assert_eq!(manifests[0].1.name, "A");
    assert!(manifests[1].0.is_none());
    assert_eq!(manifests[1].1.name, "Meta");
    assert_eq!(manifests[2].0.as_ref().map(SourceId::as_str), Some("a.id"));
    assert_eq!(manifests[2].1.name, "A2");
    let sources = addons.meta_sources(&kind("series"), "tt1:1:1").await;
    assert_eq!(sources, vec![metadata, meta_only.url.clone()]);
}

#[tokio::test]
async fn s_order_meta_table() {
    let mock = MockAddon::start().await;
    let dir = state_dir();
    let addons = make_addons(&dir, Vec::new());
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
                {"id": "tt1:1:4", "season": 9007199254740992i64, "episode": 1},
                {"id": "tt1:1:5", "season": -9007199254740991i64, "episode": -9007199254740991i64},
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
                },
                MetaVideo {
                    id: "tt1:1:4".to_string(),
                    season: None,
                    episode: Some(1)
                },
                MetaVideo {
                    id: "tt1:1:5".to_string(),
                    season: Some(-9007199254740991),
                    episode: Some(-9007199254740991)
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
    mock.meta_reply("series", "tt4", Reply::json(json!([1, 2])));
    assert!(matches!(
        addons.meta(&source, &kind("series"), "tt4").await,
        Err(AddonError::Invalid)
    ));
}
