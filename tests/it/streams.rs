use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use stremio_debrief::config::Config;
use stremio_debrief::core::Timestamp;
use stremio_debrief::core::cache::{
    ByteSize, CachedFile, FileProgress, Intent, Origin, PeerHints, TorrentEntry,
};
use stremio_debrief::core::stremio::{
    AddonFlavor, CACHE_NAME, CACHED_LABEL, CACHED_MARK, ContentId, ContentRef, DOWNLOAD_MARK,
    PlayDescriptor, SourceId, StremioType,
};
use stremio_debrief::core::torrent::{
    ByteLen, FileChoice, FileIdx, InfoHash, MediaType, RelPath, Tracker,
};

use super::support::Reply;
use super::support::mock_addon::MockAddon;
use super::support::server::{SourceSpec, TestConfig, TestSeed, TestServer};
use super::support::server::{descriptor_for_file, seed_of};
use super::support::torrent_builder::{TorrentBuilder, content};

fn link_of(stream: &Value) -> &str {
    stream["url"]
        .as_str()
        .expect("a stream has a url")
        .split("/play/")
        .nth(1)
        .expect("a play url")
        .split('/')
        .next()
        .expect("a link segment")
}

fn decode(server: &TestServer, stream: &Value) -> PlayDescriptor {
    PlayDescriptor::decode(link_of(stream), &server.key()).expect("a signed play link")
}

fn bulky_torrent(pieces_len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"d4:infod6:lengthi1024e4:name9:bulky.mp412:piece lengthi16384e6:pieces");
    out.extend_from_slice(pieces_len.to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(&vec![0u8; pieces_len]);
    out.extend_from_slice(b"ee");
    out
}

fn movie(id: &str) -> ContentRef {
    ContentRef {
        kind: StremioType::parse("movie").unwrap(),
        id: id.parse::<ContentId>().unwrap(),
    }
}

fn torrentio_raw(manifest_url: &str) -> Value {
    json!({
        "host": "127.0.0.1",
        "port": 7810,
        "baseUrl": "http://127.0.0.1:7810",
        "token": "test-token-0123456789abcdef",
        "cacheDir": "/cache",
        "stateDir": "/state",
        "maxCacheBytes": 1024 * 1024,
        "minFreeBytes": 0,
        "prefetchEpisodes": 0,
        "sources": [{ "manifestUrl": manifest_url }],
        "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:1" }
    })
}

#[tokio::test]
async fn p01_manifest_shape_and_type_union() {
    let config = TestConfig {
        metadata_source: Some("http://127.0.0.1:1/meta/manifest.json".to_string()),
        sources: vec![
            SourceSpec {
                name: Some("Inline".to_string()),
                manifest_url: Some("http://127.0.0.1:1/inline/manifest.json".to_string()),
                manifest: Some(json!({
                    "id": "com.example.inline",
                    "name": "Inline",
                    "resources": ["stream"],
                    "types": ["anime", "podcast"]
                })),
            },
            SourceSpec {
                name: Some("Default".to_string()),
                manifest_url: Some("http://127.0.0.1:1/default/manifest.json".to_string()),
                manifest: None,
            },
        ],
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;
    let response = server.get("manifest.json").await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let manifest: Value = response.json().await.unwrap();
    assert_eq!(manifest["id"], "local.stremio.cache");
    assert_eq!(manifest["resources"], json!(["stream"]));
    assert_eq!(manifest["catalogs"], json!([]));
    assert_eq!(
        manifest["behaviorHints"],
        json!({ "configurable": true, "p2p": true })
    );
    assert_eq!(
        manifest["logo"],
        format!("{}/assets/logo.png", server.url("").trim_end_matches('/'))
    );
    assert_eq!(
        manifest["types"],
        json!(["movie", "series", "anime", "other", "podcast"])
    );
    server.shutdown().await;
}

#[tokio::test]
async fn p02_token_cors_options_and_methods() {
    let server = TestServer::start(TestConfig::default()).await;
    let foreign_token = format!(
        "{}/wrong-token-0123456789abcdef/manifest.json",
        server.base_url()
    );
    let wrong = server.client().get(&foreign_token).send().await.unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(
        wrong.headers().get("access-control-allow-origin").unwrap(),
        "*"
    );
    let body: Value = wrong.json().await.unwrap();
    assert_eq!(body, json!({ "error": "Not found." }));

    let options = server
        .client()
        .request(reqwest::Method::OPTIONS, &foreign_token)
        .send()
        .await
        .unwrap();
    assert_eq!(options.status(), reqwest::StatusCode::NO_CONTENT);
    let headers = options.headers();
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");
    assert_eq!(
        headers.get("access-control-allow-methods").unwrap(),
        "GET, HEAD, OPTIONS"
    );
    assert_eq!(
        headers.get("access-control-allow-headers").unwrap(),
        "Range, Content-Type"
    );
    assert_eq!(
        headers.get("access-control-expose-headers").unwrap(),
        "Content-Length, Content-Range, Accept-Ranges"
    );
    assert_eq!(
        headers.get("access-control-allow-private-network").unwrap(),
        "true"
    );

    let post = server.post("manifest.json").await;
    assert_eq!(post.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        post.headers().get("access-control-allow-origin").unwrap(),
        "*"
    );
    assert_eq!(
        post.json::<Value>().await.unwrap(),
        json!({ "error": "Invalid method." })
    );

    let unknown = server.get("no/such/route").await;
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(
        unknown.json::<Value>().await.unwrap(),
        json!({ "error": "Not found." })
    );
    server.shutdown().await;
}

#[tokio::test]
async fn p02_route_path_lengths_table() {
    let server = TestServer::start(TestConfig::default()).await;
    let cases = [
        ("", 200),
        ("manifest.json", 200),
        ("manifest.json/extra", 404),
        ("stream/movie/tt1.json", 200),
        ("stream/movie/tt1.json/extra", 404),
        ("stream/movie/tt1", 404),
        ("assets/logo.png", 200),
        ("assets/logo.png/extra", 404),
        ("assets/missing.png", 404),
        ("downloads.json", 200),
        ("downloads.json/extra", 200),
        ("sources.json", 200),
        ("sources.json/extra", 200),
        ("configure", 200),
        ("configure/extra", 200),
        ("guide", 200),
        ("guide/extra", 200),
        ("play", 404),
    ];
    for (path, status) in cases {
        let response = server.get(path).await;
        assert_eq!(response.status().as_u16(), status, "{path}");
    }

    let video = content(15, 40_000);
    let built = TorrentBuilder::new("routes").single(video.clone()).build();
    let hash = server.fake().seed(seed_of(&built));
    server.place_torrent(&built).await;
    server.fake().complete_file(hash, FileIdx::new(0));
    let play = server.play_url(&descriptor_for_file(hash, 0, "video.mp4"), None);
    let plain = server.client().get(&play).send().await.unwrap();
    assert_eq!(plain.status(), reqwest::StatusCode::OK);
    let body = plain.bytes().await.unwrap();
    assert_eq!(body.as_ref(), video.as_slice());
    let extra = server
        .client()
        .get(format!("{play}/anything/extra"))
        .send()
        .await
        .unwrap();
    assert_eq!(extra.status(), reqwest::StatusCode::OK);
    assert_eq!(extra.bytes().await.unwrap(), body);
    server.shutdown().await;
}

#[tokio::test]
async fn p03_stream_classification() {
    let addon = MockAddon::start().await;
    let config = TestConfig {
        sources: vec![SourceSpec {
            name: Some("Mock".to_string()),
            manifest_url: Some(addon.manifest_url()),
            manifest: None,
        }],
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;

    let hex = "11".repeat(20);
    let base32 = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH";
    let base32_hex = "0123456789abcdef0123456789abcdef01234567";
    let magnet_hash = "22".repeat(20);
    let torrent_url = TorrentBuilder::new("classify-a")
        .single(content(1, 4096))
        .announce("udp://torrent-a.example:80/announce")
        .build();
    let dot_torrent = TorrentBuilder::new("classify-b")
        .single(content(2, 4096))
        .build();
    addon.torrent("/files/a.torrent", torrent_url.bytes.clone());
    addon.torrent("/files/b.torrent", dot_torrent.bytes.clone());
    addon.torrent(
        "/files/oversized.torrent",
        bulky_torrent(16 * 1024 * 1024 + 1),
    );
    addon.stream(
        "movie",
        "tt1000",
        json!([
            { "name": "hex", "infoHash": hex, "fileIdx": 0, "sources": ["tracker:udp://hex.example:80/announce"] },
            { "name": "base32", "infoHash": base32, "fileIdx": 1 },
            { "name": "magnet", "url": format!("magnet:?xt=urn:btih:{magnet_hash}&dn=ep.mp4&tr=udp%3A%2F%2Fmagnet.example%3A80%2Fannounce&ws=http%3A%2F%2Fseed.example%2Ffile"), "fileIdx": 2 },
            { "name": "torrentUrl", "torrentUrl": format!("{}/files/a.torrent", addon.base_url()), "fileIdx": 0 },
            { "name": "dotTorrent", "url": format!("{}/files/b.torrent", addon.base_url()) },
            { "name": "plain", "url": "https://example.com/video.mp4" },
            { "name": "badIdx", "infoHash": "33".repeat(20), "fileIdx": -1 },
            { "name": "oversized", "torrentUrl": format!("{}/files/oversized.torrent", addon.base_url()) }
        ]),
    );

    let response = server.get("stream/movie/tt1000.json").await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["cacheMaxAge"], 30);
    assert_eq!(body["staleRevalidate"], 0);
    assert_eq!(body["staleError"], 0);
    let streams = body["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 5, "{body}");
    let descriptors: Vec<PlayDescriptor> = streams.iter().map(|s| decode(&server, s)).collect();

    assert_eq!(descriptors[0].torrent.hash.to_string(), hex);
    assert_eq!(
        descriptors[0].torrent.choice,
        FileChoice::Exact(FileIdx::new(0))
    );
    assert_eq!(descriptors[1].torrent.hash.to_string(), base32_hex);
    assert_eq!(
        descriptors[1].torrent.choice,
        FileChoice::Exact(FileIdx::new(1))
    );
    assert_eq!(descriptors[2].torrent.hash.to_string(), magnet_hash);
    assert_eq!(
        descriptors[2].torrent.choice,
        FileChoice::Exact(FileIdx::new(2))
    );
    assert_eq!(
        descriptors[2]
            .torrent
            .trackers
            .iter()
            .map(|tracker| tracker.url().as_str())
            .collect::<Vec<_>>(),
        ["udp://magnet.example:80/announce"]
    );
    assert_eq!(
        descriptors[2]
            .torrent
            .web_seeds
            .iter()
            .map(|seed| seed.url().as_str())
            .collect::<Vec<_>>(),
        ["http://seed.example/file"]
    );
    assert_eq!(descriptors[3].torrent.hash, torrent_url.hash);
    assert_eq!(
        descriptors[3].torrent.choice,
        FileChoice::Exact(FileIdx::new(0))
    );
    assert_eq!(descriptors[4].torrent.hash, dot_torrent.hash);
    assert_eq!(descriptors[4].torrent.choice, FileChoice::LargestVideo);

    for built in [&torrent_url, &dot_torrent] {
        let stored = tokio::fs::read(server.torrent_path(built.hash))
            .await
            .expect("a stored torrent file");
        assert_eq!(stored, built.bytes);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn p04_duplicate_merge_and_failing_source() {
    let addon = MockAddon::start().await;
    let config = TestConfig {
        sources: ["a", "b", "c"]
            .iter()
            .map(|name| SourceSpec {
                name: Some((*name).to_string()),
                manifest_url: Some(format!("{}/{name}/manifest.json", addon.base_url())),
                manifest: Some(
                    json!({ "id": format!("com.example.{name}"), "resources": ["stream"] }),
                ),
            })
            .collect(),
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;

    let shared = "aa".repeat(20);
    let second = "bb".repeat(20);
    let third = "cc".repeat(20);
    addon.route(
        "/a/stream/movie/tt2000.json",
        Reply::json(json!({ "streams": [
            { "infoHash": shared, "fileIdx": 0, "sources": ["tracker:udp://a.example:80/announce"] },
            { "infoHash": second, "fileIdx": 0 }
        ]})),
    );
    addon.route(
        "/b/stream/movie/tt2000.json",
        Reply::json(json!({ "streams": [
            { "infoHash": shared, "fileIdx": 0, "sources": ["tracker:udp://b.example:80/announce"] },
            { "infoHash": third, "fileIdx": 0 }
        ]})),
    );
    addon.route("/c/stream/movie/tt2000.json", Reply::status(500));

    let response = server.get("stream/movie/tt2000.json").await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let streams = body["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 3, "{body}");
    let first = decode(&server, &streams[0]);
    assert_eq!(first.torrent.hash.to_string(), shared);
    assert_eq!(
        first
            .torrent
            .trackers
            .iter()
            .map(|tracker| tracker.url().as_str())
            .collect::<Vec<_>>(),
        ["udp://a.example:80/announce", "udp://b.example:80/announce"]
    );
    assert_eq!(
        decode(&server, &streams[1]).torrent.hash.to_string(),
        second
    );
    assert_eq!(decode(&server, &streams[2]).torrent.hash.to_string(), third);
    server.shutdown().await;
}

fn stored_entry(
    hash: InfoHash,
    path: &str,
    len: u64,
    tracker: &str,
    content: ContentRef,
) -> TorrentEntry {
    TorrentEntry::new(
        hash,
        PeerHints {
            trackers: vec![Tracker::parse(tracker).unwrap()],
            web_seeds: Vec::new(),
            private: false,
        },
        CachedFile {
            idx: FileIdx::new(0),
            path: RelPath::parse(path).unwrap(),
            len: ByteLen::new(len).unwrap(),
            media: MediaType::from_path(Path::new(path)),
            origin: Origin {
                content,
                source: SourceId::new("stored-source"),
            },
            intent: Intent::Playback,
            last_access: Timestamp::from_millis(1),
            added_at: Timestamp::from_millis(1),
            progress: FileProgress::Complete,
            paused_downloaded: ByteSize::new(0),
        },
    )
}

#[tokio::test]
async fn p05_stored_first_and_marks() {
    let addon = MockAddon::start().await;
    let config = TestConfig {
        sources: vec![SourceSpec {
            name: Some("Mock Source".to_string()),
            manifest_url: Some(addon.manifest_url()),
            manifest: None,
        }],
        ..TestConfig::default()
    };
    let built = TorrentBuilder::new("stored")
        .single(content(5, 8192))
        .build();
    let hash = built.hash;
    let content_ref = movie("tt3000");
    let entry = stored_entry(
        hash,
        "stored",
        8192,
        "udp://stored.example:80/announce",
        content_ref.clone(),
    );
    let seed = TestSeed {
        entries: vec![entry],
        cursor: None,
        files: vec![(hash, RelPath::parse("stored").unwrap(), content(5, 8192))],
    };
    let server = TestServer::start_seeded(config, seed).await;

    addon.stream(
        "movie",
        "tt3000",
        json!([
            { "name": "S0 source", "infoHash": hash, "fileIdx": 0, "sources": ["tracker:udp://source.example:80/announce"] },
            { "name": "X source", "infoHash": "dd".repeat(20), "fileIdx": 0 },
            { "name": "S none source", "infoHash": hash }
        ]),
    );

    let body: Value = server
        .get("stream/movie/tt3000.json")
        .await
        .json()
        .await
        .unwrap();
    let streams = body["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 3, "{body}");

    assert_eq!(
        streams[0]["name"],
        format!("{CACHE_NAME} {CACHED_MARK}\n{CACHED_LABEL}")
    );
    assert_eq!(streams[0]["description"], "stored");
    assert_eq!(
        streams[0]["behaviorHints"],
        json!({
            "notWebReady": true,
            "filename": "stored",
            "videoSize": 8192,
            "bingeGroup": "cache-local-stored"
        })
    );
    let stored = decode(&server, &streams[0]);
    assert_eq!(stored.torrent.hash, hash);
    assert_eq!(stored.torrent.choice, FileChoice::Exact(FileIdx::new(0)));
    assert_eq!(
        stored
            .torrent
            .trackers
            .iter()
            .map(|tracker| tracker.url().as_str())
            .collect::<Vec<_>>(),
        [
            "udp://stored.example:80/announce",
            "udp://source.example:80/announce"
        ]
    );

    assert_eq!(
        streams[1]["name"],
        format!("{CACHE_NAME} {DOWNLOAD_MARK}\nX source")
    );
    assert_eq!(
        streams[1]["behaviorHints"]["bingeGroup"],
        "cache-local-Mock Source"
    );

    assert_eq!(
        streams[2]["name"],
        format!("{CACHE_NAME} {CACHED_MARK}\nS none source")
    );
    let untargeted = decode(&server, &streams[2]);
    assert_eq!(untargeted.torrent.hash, hash);
    assert_eq!(untargeted.torrent.choice, FileChoice::LargestVideo);
    server.shutdown().await;
}

#[tokio::test]
async fn p06_play_link_errors_and_golden() {
    let golden = include_str!("fixtures/golden-link.txt");
    let field = |key: &str| {
        golden
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let token = field("token");
    let link = field("link");
    let config = TestConfig {
        token: token.to_string(),
        ..TestConfig::default()
    };
    let server = TestServer::start(config).await;
    let golden_hash: InfoHash = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();

    let built = TorrentBuilder::new("Show S01E02 1080p")
        .piece_len(16 * 1024)
        .private()
        .announce("udp://tracker.example:6969/announce")
        .file("Show S01E02 1080p/f0.mp4", content(10, 20_000))
        .file("Show S01E02 1080p/f1.mp4", content(11, 1_000))
        .file("Show S01E02 1080p/f2.mp4", content(12, 1_000))
        .file("Show S01E02 1080p/f3.mkv", content(13, 30_000))
        .build();
    tokio::fs::write(server.torrent_path(golden_hash), &built.bytes)
        .await
        .unwrap();

    let base = server.url("");
    let base = base.trim_end_matches('/');
    let play_url = format!("{base}/play/{link}/video");
    let response = server.client().get(&play_url).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_LENGTH],
        "30000"
    );
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_TYPE],
        "video/x-matroska"
    );
    assert!(
        response.headers()[axum::http::header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .ends_with("filename*=UTF-8''f3.mkv")
    );
    let ensured = server.fake().ensures();
    assert!(ensured.iter().any(|torrent| {
        torrent.hash == golden_hash && torrent.private && torrent.trackers.len() == 2
    }));
    server.fake().arrive_all(golden_hash);
    let body = response.bytes().await.unwrap();
    assert_eq!(body.len(), 30_000);
    assert_eq!(
        server.fake().select_calls(golden_hash),
        vec![vec![FileIdx::new(3)]]
    );

    let (payload, signature) = link.split_once('.').unwrap();
    let mut forged_signature = signature.to_string();
    forged_signature.replace_range(0..1, if signature.starts_with('A') { "B" } else { "A" });
    let forged = server
        .client()
        .get(format!("{base}/play/{payload}.{forged_signature}/video"))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        forged.json::<Value>().await.unwrap(),
        json!({ "error": "Invalid source." })
    );

    let mut tampered_payload = payload.to_string();
    let first = tampered_payload.remove(0);
    tampered_payload.insert(0, if first == 'e' { 'f' } else { 'e' });
    let tampered = server
        .client()
        .get(format!("{base}/play/{tampered_payload}.{signature}/video"))
        .send()
        .await
        .unwrap();
    assert_eq!(tampered.status(), reqwest::StatusCode::FORBIDDEN);

    let bad_payload = URL_SAFE_NO_PAD.encode(br#"{"infoHash":"zz","type":"movie","id":"tt1"}"#);
    let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).unwrap();
    mac.update(bad_payload.as_bytes());
    let bad_signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    let bad_hash = server
        .client()
        .get(format!("{base}/play/{bad_payload}.{bad_signature}/video"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_hash.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_hash.json::<Value>().await.unwrap(),
        json!({ "error": "Invalid torrent." })
    );
    server.shutdown().await;
}

#[test]
fn p25_torrentio_debrid_stripping() {
    let raw = torrentio_raw(
        "https://torrentio.strem.fun/realdebrid=SECRETKEY|sort=qualitysize/manifest.json",
    );
    let config = Config::from_json(&raw.to_string()).expect("the config is valid");
    let source = &config.sources()[0];
    assert_eq!(
        source.url.as_url().path(),
        "/sort=qualitysize/manifest.json"
    );
    match &source.flavor {
        AddonFlavor::Torrentio { stripped } => {
            assert_eq!(stripped, &["realdebrid".to_string()])
        }
        other => panic!("expected a Torrentio flavor, got {other:?}"),
    }
}

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[test]
fn p25_torrentio_stripping_warns() {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let capture = Capture(buffer.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture)
        .with_max_level(tracing::Level::WARN)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let raw = torrentio_raw(
            "https://torrentio.strem.fun/realdebrid=SECRETKEY|sort=qualitysize/manifest.json",
        );
        Config::from_json(&raw.to_string()).expect("the config is valid");
    });
    let log = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("realdebrid"),
        "no warning mentions the key: {log}"
    );
    assert!(!log.contains("SECRETKEY"), "the debrid key leaked: {log}");
}
