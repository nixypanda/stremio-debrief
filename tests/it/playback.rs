use axum::http::header::{CONTENT_LENGTH, CONTENT_RANGE};
use axum::http::{Method, StatusCode};
use stremio_debrief::addons::Addons;
use stremio_debrief::backend::BackendError;
use stremio_debrief::config::Config;
use stremio_debrief::core::cache::Origin;
use stremio_debrief::core::stremio::{
    ContentId, ContentRef, ImdbId, PlayDescriptor, SourceId, StremioType,
};
use stremio_debrief::core::torrent::{FileChoice, FileIdx, TorrentRef};
use stremio_debrief::service::{Debrief, PlayBody};
use stremio_debrief::store::Store;

use super::support::fake_backend::{FakeBackend, SeedTorrent};
use super::support::server::{TestConfig, TestServer};
use super::support::torrent_builder::{TorrentBuilder, content};

fn assert_shareable<T: Send + Sync + 'static>() {}

#[tokio::test]
async fn smoke_cold_play_streams_whole_file() {
    assert_shareable::<Debrief<FakeBackend>>();
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = content(7, 40_000);
    let built = TorrentBuilder::new("smoke")
        .piece_len(16 * 1024)
        .file("smoke/video.mp4", source.clone())
        .build();
    let backend = FakeBackend::new(cache.path());
    let handle = backend.handle();
    let hash = handle.seed(SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    });

    let config = Config::from_json(
        &serde_json::json!({
            "host": "127.0.0.1",
            "port": 0,
            "baseUrl": "http://127.0.0.1:0",
            "token": "smoke-token-0123456789abcdef",
            "cacheDir": cache.path().to_str().unwrap(),
            "stateDir": state.path().to_str().unwrap(),
            "maxCacheBytes": 64 * 1024 * 1024,
            "minFreeBytes": 0,
            "prefetchEpisodes": 0,
            "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:1" }
        })
        .to_string(),
    )
    .unwrap();
    let store = Store::open(&state.path().join("state.db")).await.unwrap();
    let addons = Addons::new(state.path().to_path_buf(), Vec::new(), None);
    let debrief = Debrief::start(config, store, addons, backend)
        .await
        .unwrap();

    let descriptor = PlayDescriptor {
        torrent: TorrentRef {
            hash,
            choice: FileChoice::Exact(FileIdx::new(0)),
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
            filename_hint: None,
        },
        origin: Origin {
            content: ContentRef {
                kind: StremioType::parse("movie").unwrap(),
                id: ContentId::Movie(ImdbId::parse("tt1234567").unwrap()),
            },
            source: SourceId::new("smoke"),
        },
    };

    let response = debrief
        .open(descriptor.clone(), None, Method::GET)
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.headers.get(CONTENT_LENGTH).unwrap(),
        source.len().to_string().as_str()
    );
    assert!(matches!(response.body, PlayBody::Stream(_)));

    handle.arrive_all(hash);
    let received = axum::body::to_bytes(response.body.into_axum(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(received.as_ref(), source.as_slice());

    handle.fail_all(Some(BackendError::Unavailable("backend down".into())));
    let cached = debrief
        .open(descriptor.clone(), None, Method::GET)
        .await
        .unwrap();
    assert_eq!(cached.status, StatusCode::OK);
    let replay = axum::body::to_bytes(cached.body.into_axum(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(replay.as_ref(), source.as_slice());

    let head = debrief
        .open(descriptor.clone(), None, Method::HEAD)
        .await
        .unwrap();
    assert_eq!(head.status, StatusCode::OK);
    assert!(matches!(head.body, PlayBody::Empty));

    let ranged = debrief
        .open(descriptor, Some("bytes=-1000"), Method::GET)
        .await
        .unwrap();
    assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        ranged.headers.get(CONTENT_RANGE).unwrap(),
        format!(
            "bytes {}-{}/{}",
            source.len() - 1000,
            source.len() - 1,
            source.len()
        )
        .as_str()
    );
    let tail = axum::body::to_bytes(ranged.body.into_axum(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(tail.as_ref(), &source[source.len() - 1000..]);

    debrief.shutdown().await;
}

#[tokio::test]
async fn smoke_cold_play_over_http() {
    let server = TestServer::start(TestConfig::default()).await;
    let source = content(9, 40_000);
    let built = TorrentBuilder::new("http-smoke")
        .piece_len(16 * 1024)
        .file("http-smoke/video.mp4", source.clone())
        .build();
    let hash = server.fake().seed(SeedTorrent {
        torrent: built.bytes.clone(),
        files: built.files.clone(),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    });
    let descriptor = PlayDescriptor {
        torrent: TorrentRef {
            hash,
            choice: FileChoice::Exact(FileIdx::new(0)),
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
            filename_hint: None,
        },
        origin: Origin {
            content: ContentRef {
                kind: StremioType::parse("movie").unwrap(),
                id: ContentId::Movie(ImdbId::parse("tt7654321").unwrap()),
            },
            source: SourceId::new("smoke"),
        },
    };
    let response = server
        .client()
        .get(server.play_url(&descriptor, None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .unwrap(),
        source.len().to_string().as_str()
    );
    server.fake().arrive_all(hash);
    let received = response.bytes().await.unwrap();
    assert_eq!(received.as_ref(), source.as_slice());
    server.shutdown().await;
}
