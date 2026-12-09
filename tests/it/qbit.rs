use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use stremio_debrief::backend::qbittorrent::QbitBackend;
use stremio_debrief::backend::{
    BackendError, BackendRef, DownloadBackend, Locator, Metadata, TorrentPhase, TorrentSource,
};
use stremio_debrief::core::torrent::{
    Availability, FileChoice, FileIdx, InfoHash, TorrentRef, WebSeed as CoreWebSeed,
};

use crate::support::qbit::{QbitProcess, QbitWebUi, Reply};
use crate::support::torrent_builder::{TorrentBuilder, content};
use crate::support::web_seed::WebSeed;

fn hash() -> InfoHash {
    "0123456789abcdef0123456789abcdef01234567".parse().unwrap()
}

fn reference(hash: InfoHash) -> TorrentRef {
    TorrentRef {
        hash,
        choice: FileChoice::Exact(FileIdx::new(0)),
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
        filename_hint: None,
    }
}

#[test]
fn support_torrent_builder_round_trip() {
    let files = [("a.mkv", content(1, 40_000)), ("b.srt", content(2, 100))];
    let built = TorrentBuilder::new("Show")
        .piece_len(16 * 1024)
        .file(files[0].0, files[0].1.clone())
        .file(files[1].0, files[1].1.clone())
        .announce("http://tracker.example/announce")
        .url_list("http://127.0.0.1:9000/seed")
        .private()
        .build();
    let meta = stremio_debrief::core::torrent::parse_torrent_file(&built.bytes).unwrap();
    assert_eq!(meta.hash, built.hash);
    assert_eq!(meta.name, built.name);
    assert!(meta.private);
    assert_eq!(meta.trackers.len(), 1);
    assert_eq!(meta.web_seeds.len(), 1);
    for (position, (path, bytes)) in built.files.iter().enumerate() {
        let span = meta.layout.file(FileIdx::new(position as u32)).unwrap();
        assert_eq!(span.path.as_path(), Path::new(path));
        assert_eq!(span.len, bytes.len() as u64);
    }
    let mut payload = Vec::new();
    for (_, bytes) in &files {
        payload.extend_from_slice(bytes);
    }
    let pieces: Vec<u8> = payload
        .chunks(16 * 1024)
        .flat_map(|chunk| Sha1::digest(chunk).to_vec())
        .collect();
    assert!(
        built
            .bytes
            .windows(pieces.len())
            .any(|window| window == pieces.as_slice())
    );

    let single = TorrentBuilder::new("movie.mp4")
        .piece_len(1024)
        .single(content(3, 4096))
        .build();
    let meta = stremio_debrief::core::torrent::parse_torrent_file(&single.bytes).unwrap();
    assert_eq!(meta.hash, single.hash);
    assert_eq!(
        meta.layout.file(FileIdx::new(0)).unwrap().path.as_path(),
        Path::new("movie.mp4")
    );
    assert_eq!(meta.layout.file(FileIdx::new(0)).unwrap().len, 4096);
}

async fn wait_until(what: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn support_web_seed_ranges() {
    let data: Vec<u8> = (0..=255u8).collect();
    let seed = WebSeed::start(vec![("file.bin".to_string(), data.clone())]).await;
    let client = reqwest::Client::new();

    let blocked = tokio::spawn({
        let client = client.clone();
        let url = seed.file_url("file.bin");
        async move { client.get(url).send().await.unwrap().bytes().await.unwrap() }
    });
    wait_until("the web seed request", Duration::from_secs(5), || {
        seed.requests().len() == 1
    })
    .await;
    assert!(!blocked.is_finished());
    seed.gate().open();
    assert_eq!(blocked.await.unwrap().as_ref(), data.as_slice());

    let response = client.get(seed.file_url("file.bin")).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["accept-ranges"], "bytes");
    assert_eq!(response.bytes().await.unwrap().as_ref(), data.as_slice());

    let response = client
        .get(seed.file_url("file.bin"))
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.headers()["content-range"], "bytes 0-0/256");
    assert_eq!(response.bytes().await.unwrap().as_ref(), &data[..1]);

    let response = client
        .get(seed.file_url("file.bin"))
        .header("Range", "bytes=-5")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.bytes().await.unwrap().as_ref(), &data[251..]);

    let response = client
        .get(seed.file_url("file.bin"))
        .header("Range", "bytes=250-")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.bytes().await.unwrap().as_ref(), &data[250..]);

    let response = client
        .get(seed.file_url("file.bin"))
        .header("Range", "bytes=999-")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 416);
    assert_eq!(response.headers()["content-range"], "bytes */256");
    assert!(response.bytes().await.unwrap().is_empty());

    let response = client.head(seed.file_url("file.bin")).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-length"], "256");
    assert!(response.bytes().await.unwrap().is_empty());

    assert_eq!(seed.bytes_sent(), 256 + 256 + 1 + 5 + 6);
    assert_eq!(seed.requests().len(), 7);
}

#[tokio::test]
async fn qbit_webui_login_and_403_retry() {
    let webui = QbitWebUi::start().await;
    webui.route(
        "/api/v2/torrents/info",
        vec![Reply::status(403), Reply::json(json!([]))],
    );
    webui.route(
        "/api/v2/auth/login",
        vec![Reply::status(204).header("Set-Cookie", "QBT_SID_1234=abc; Path=/")],
    );
    let backend = QbitBackend::new(
        webui.url(),
        Some("admin".into()),
        "pw".into(),
        None,
        PathBuf::from("/cache"),
    );
    assert!(backend.status().await.unwrap().is_empty());
    let requests = webui.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/api/v2/auth/login")
            .count(),
        1
    );
    let infos: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/api/v2/torrents/info")
        .collect();
    assert_eq!(infos.len(), 2);
    assert_eq!(infos[1].headers.get("cookie").unwrap(), "QBT_SID_1234=abc");

    let webui = QbitWebUi::start().await;
    webui.route(
        "/api/v2/torrents/info",
        vec![Reply::status(403), Reply::status(403)],
    );
    webui.route("/api/v2/auth/login", vec![Reply::status(204)]);
    let backend = QbitBackend::new(
        webui.url(),
        Some("admin".into()),
        "pw".into(),
        None,
        PathBuf::from("/cache"),
    );
    assert!(matches!(
        backend.status().await,
        Err(BackendError::Unavailable(_))
    ));
    assert_eq!(
        webui
            .requests()
            .iter()
            .filter(|request| request.path == "/api/v2/auth/login")
            .count(),
        1
    );
}

#[tokio::test]
async fn qbit_webui_login_failure() {
    let webui = QbitWebUi::start().await;
    webui.route("/api/v2/torrents/info", vec![Reply::status(403)]);
    webui.route("/api/v2/auth/login", vec![Reply::status(401)]);
    let backend = QbitBackend::new(
        webui.url(),
        Some("admin".into()),
        "wrong".into(),
        None,
        PathBuf::from("/cache"),
    );
    assert!(matches!(
        backend.status().await,
        Err(BackendError::Unavailable(_))
    ));
    let requests = webui.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/api/v2/torrents/info")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/api/v2/auth/login")
            .count(),
        1
    );
}

#[tokio::test]
async fn qbit_webui_no_login_without_username() {
    let webui = QbitWebUi::start().await;
    webui.route("/api/v2/torrents/info", vec![Reply::status(403)]);
    let backend = QbitBackend::new(
        webui.url(),
        None,
        String::new(),
        None,
        PathBuf::from("/cache"),
    );
    assert!(matches!(
        backend.status().await,
        Err(BackendError::Unavailable(_))
    ));
    assert!(
        webui
            .requests()
            .iter()
            .all(|request| request.path != "/api/v2/auth/login")
    );
}

#[tokio::test]
async fn qbit_ensure_polls_after_add() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/info",
        vec![
            Reply::json(json!([])),
            Reply::json(json!([{
                "hash": hash.to_string(),
                "category": "stremio-debrief",
                "state": "stoppedDL",
                "has_metadata": true
            }])),
        ],
    );
    webui.route(
        "/api/v2/torrents/add",
        vec![Reply::json(json!({
            "added_torrent_ids": [hash.to_string()],
            "failure_count": 0,
            "pending_count": 0,
            "success_count": 1
        }))],
    );
    webui.route("/api/v2/torrents/trackers", vec![Reply::json(json!([]))]);
    webui.route("/api/v2/torrents/webseeds", vec![Reply::json(json!([]))]);
    let backend = QbitBackend::new(
        webui.url(),
        Some("admin".into()),
        "pw".into(),
        None,
        PathBuf::from("/cache"),
    );
    let added = backend
        .ensure(&reference(hash), TorrentSource::File(vec![1, 2, 3]))
        .await
        .unwrap();
    assert_eq!(added.as_str(), hash.to_string());
    let adds: Vec<_> = webui
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v2/torrents/add")
        .collect();
    assert_eq!(adds.len(), 1);
    let body = String::from_utf8_lossy(&adds[0].body);
    assert!(body.contains("name=\"stopped\""));
    assert!(body.contains("true"));
}

#[tokio::test]
async fn qbit_select_widens_table() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/files",
        vec![
            Reply::json(json!([
                { "index": 0, "size": 10, "progress": 0.0, "priority": 7 },
                { "index": 1, "size": 10, "progress": 0.0, "priority": 0 },
                { "index": 2, "size": 10, "progress": 0.0, "priority": 0 }
            ])),
            Reply::json(json!([
                { "index": 0, "size": 10, "progress": 0.0, "priority": 7 },
                { "index": 1, "size": 10, "progress": 0.0, "priority": 7 },
                { "index": 2, "size": 10, "progress": 0.0, "priority": 0 }
            ])),
        ],
    );
    webui.route(
        "/api/v2/torrents/info",
        vec![
            Reply::json(json!([{ "hash": hash.to_string(), "seq_dl": false, "f_l_piece_prio": false, "state": "stoppedDL" }])),
            Reply::json(json!([{ "hash": hash.to_string(), "seq_dl": true, "f_l_piece_prio": true, "state": "stalledDL" }])),
        ],
    );
    webui.route("/api/v2/torrents/filePrio", vec![Reply::empty()]);
    webui.route(
        "/api/v2/torrents/toggleSequentialDownload",
        vec![Reply::empty()],
    );
    webui.route(
        "/api/v2/torrents/toggleFirstLastPiecePrio",
        vec![Reply::empty()],
    );
    webui.route("/api/v2/torrents/start", vec![Reply::empty()]);
    let backend = QbitBackend::new(
        webui.url(),
        Some("admin".into()),
        "pw".into(),
        None,
        PathBuf::from("/cache"),
    );
    let r = BackendRef::new(hash.to_string());
    backend
        .select(&r, &[FileIdx::new(0), FileIdx::new(1)])
        .await
        .unwrap();
    backend.select(&r, &[FileIdx::new(2)]).await.unwrap();
    backend.deselect(&r, &[FileIdx::new(0)]).await.unwrap();
    let requests = webui.requests();
    let priorities: Vec<(String, String)> = requests
        .iter()
        .filter(|request| request.path == "/api/v2/torrents/filePrio")
        .map(|request| {
            let form: Vec<(String, String)> = url::form_urlencoded::parse(&request.body)
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            let id = form.iter().find(|(key, _)| key == "id").unwrap().1.clone();
            let priority = form
                .iter()
                .find(|(key, _)| key == "priority")
                .unwrap()
                .1
                .clone();
            (id, priority)
        })
        .collect();
    assert_eq!(
        priorities,
        vec![
            ("1".to_string(), "7".to_string()),
            ("2".to_string(), "7".to_string()),
            ("0".to_string(), "0".to_string())
        ]
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/api/v2/torrents/toggleSequentialDownload")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/api/v2/torrents/toggleFirstLastPiecePrio")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == "/api/v2/torrents/start")
            .count(),
        2
    );
}

fn assert_isolated(preferences: &Value, torrent_port: u16) {
    for key in [
        "dht",
        "pex",
        "lsd",
        "upnp",
        "temp_path_enabled",
        "incomplete_files_ext",
        "preallocate_all",
        "max_ratio_enabled",
        "queueing_enabled",
    ] {
        assert_eq!(preferences[key], json!(false), "{key}");
    }
    assert_eq!(
        preferences["current_network_interface"],
        json!(if cfg!(target_os = "macos") {
            "lo0"
        } else {
            "lo"
        })
    );
    assert_eq!(preferences["current_interface_address"], json!("127.0.0.1"));
    assert_eq!(preferences["listen_port"], json!(torrent_port));
}

async fn raw_post(
    process: &QbitProcess,
    path: &str,
    form: Vec<(&str, String)>,
) -> reqwest::Response {
    let body = form
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    reqwest::Client::new()
        .post(process.url().join(path).unwrap())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap()
}

async fn raw_info(process: &QbitProcess, hash: InfoHash) -> Vec<Value> {
    let mut url = process.url().join("api/v2/torrents/info").unwrap();
    url.query_pairs_mut()
        .append_pair("hashes", &hash.to_string());
    let value: Value = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    value.as_array().cloned().unwrap_or_default()
}

async fn raw_add(
    process: &QbitProcess,
    torrent: &[u8],
    category: Option<&str>,
    save: &Path,
    start: bool,
) {
    tokio::fs::create_dir_all(save).await.unwrap();
    let mut form = Form::new()
        .text("savepath", save.display().to_string())
        .text("stopped", if start { "false" } else { "true" })
        .part(
            "torrents",
            Part::bytes(torrent.to_vec()).file_name("test.torrent"),
        );
    if let Some(category) = category {
        form = form.text("category", category.to_string());
    }
    let response = reqwest::Client::new()
        .post(process.url().join("api/v2/torrents/add").unwrap())
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
}

async fn wait_raw(
    process: &QbitProcess,
    hash: InfoHash,
    what: &str,
    timeout: Duration,
    done: impl Fn(&[Value]) -> bool,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let entries = raw_info(process, hash).await;
        if done(&entries) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
#[ignore]
async fn l3_qbit_round_trip() {
    let process = QbitProcess::start().await;
    let preferences = process.preferences().await;
    assert_isolated(&preferences, process.torrent_port());

    let payload = content(7, 256 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(32 * 1024)
        .single(payload.clone())
        .url_list(seed.url().as_str())
        .build();

    let backend = QbitBackend::new(
        process.url(),
        None,
        String::new(),
        Some("stremio-debrief".into()),
        process.cache_dir().to_path_buf(),
    );

    let foreign = TorrentBuilder::new("foreign.bin")
        .single(content(9, 4096))
        .build();
    raw_add(
        &process,
        &foreign.bytes,
        None,
        &process.cache_dir().join("foreign"),
        false,
    )
    .await;
    assert!(matches!(
        backend
            .ensure(
                &reference(foreign.hash),
                TorrentSource::File(foreign.bytes.clone())
            )
            .await,
        Err(BackendError::ForeignTorrent)
    ));
    assert_eq!(raw_info(&process, foreign.hash).await.len(), 1);

    let mut torrent_ref = reference(built.hash);
    torrent_ref.web_seeds = vec![CoreWebSeed::parse(seed.url().as_str()).unwrap()];
    torrent_ref.filename_hint = Some(built.name.clone());
    let r = backend
        .ensure(&torrent_ref, TorrentSource::File(built.bytes.clone()))
        .await
        .unwrap();
    assert_eq!(r.as_str(), built.hash.to_string());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    let layout = loop {
        match backend.metadata(&r).await.unwrap() {
            Metadata::Ready(layout) => break layout,
            Metadata::Pending => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for metadata"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    let exported = backend.export(&r).await.unwrap();
    assert_eq!(
        stremio_debrief::core::torrent::parse_torrent_file(&exported)
            .unwrap()
            .hash,
        built.hash
    );
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    backend.select(&r, &[FileIdx::new(0)]).await.unwrap();
    loop {
        match backend.availability(&r, &chosen).await.unwrap() {
            Availability::Complete => break,
            Availability::Pieces(_) | Availability::Opaque { .. } => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for pieces"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    let Locator::LocalPath(path) = backend.locate(&r, &chosen).await.unwrap() else {
        panic!("expected a local path");
    };
    assert_eq!(tokio::fs::read(&path).await.unwrap(), payload);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        let status = backend
            .status()
            .await
            .unwrap()
            .into_iter()
            .find(|status| status.hash == built.hash)
            .expect("the torrent in status");
        if status.phase == TorrentPhase::Ready && !status.stopped {
            break status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for a ready torrent"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(status.files[0].done);
    assert!(status.files[0].selected);

    backend.stop(&r).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = backend
            .status()
            .await
            .unwrap()
            .into_iter()
            .find(|status| status.hash == built.hash)
            .expect("the torrent in status");
        if status.stopped {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for stop"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    backend.remove(&r, true).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while backend
        .status()
        .await
        .unwrap()
        .iter()
        .any(|status| status.hash == built.hash)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for removal"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !tokio::fs::try_exists(process.cache_dir().join(built.hash.to_string()))
            .await
            .unwrap()
    );

    let _ = raw_post(
        &process,
        "api/v2/torrents/delete",
        vec![
            ("hashes", foreign.hash.to_string()),
            ("deleteFiles", "true".to_string()),
        ],
    )
    .await;
    process.shutdown().await;
}

#[tokio::test]
#[ignore]
async fn l3_qbit_magnet_metadata_from_peer() {
    let a = QbitProcess::start().await;
    let b = QbitProcess::start().await;
    assert_isolated(&a.preferences().await, a.torrent_port());
    assert_isolated(&b.preferences().await, b.torrent_port());

    let payload = content(11, 128 * 1024);
    let seed = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed.gate().open();
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(16 * 1024)
        .single(payload.clone())
        .url_list(seed.url().as_str())
        .build();
    raw_add(
        &a,
        &built.bytes,
        Some("stremio-debrief"),
        &a.cache_dir().join(built.hash.to_string()),
        true,
    )
    .await;
    wait_raw(
        &a,
        built.hash,
        "the seeder",
        Duration::from_secs(120),
        |entries| {
            entries
                .first()
                .and_then(|entry| entry.get("progress"))
                .and_then(Value::as_f64)
                == Some(1.0)
        },
    )
    .await;

    let backend = QbitBackend::new(
        b.url(),
        None,
        String::new(),
        Some("stremio-debrief".into()),
        b.cache_dir().to_path_buf(),
    );
    let r = backend
        .ensure(&reference(built.hash), TorrentSource::Magnet)
        .await
        .unwrap();
    let entries = raw_info(&b, built.hash).await;
    let state = entries[0]["state"].as_str().unwrap();
    assert!(
        !state.starts_with("stopped") && !state.starts_with("paused"),
        "{state}"
    );

    raw_post(
        &b,
        "api/v2/torrents/stop",
        vec![("hashes", built.hash.to_string())],
    )
    .await;
    wait_raw(
        &b,
        built.hash,
        "the stopped magnet",
        Duration::from_secs(30),
        |entries| {
            entries
                .first()
                .and_then(|entry| entry.get("state"))
                .and_then(Value::as_str)
                .is_some_and(|state| state.starts_with("stopped"))
        },
    )
    .await;
    backend
        .ensure(&reference(built.hash), TorrentSource::Magnet)
        .await
        .unwrap();
    wait_raw(
        &b,
        built.hash,
        "the restarted magnet",
        Duration::from_secs(30),
        |entries| {
            entries
                .first()
                .and_then(|entry| entry.get("state"))
                .and_then(Value::as_str)
                .is_some_and(|state| !state.starts_with("stopped") && !state.starts_with("paused"))
        },
    )
    .await;

    raw_post(
        &b,
        "api/v2/torrents/addPeers",
        vec![
            ("hashes", built.hash.to_string()),
            ("peers", format!("127.0.0.1:{}", a.torrent_port())),
        ],
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    let layout = loop {
        match backend.metadata(&r).await.unwrap() {
            Metadata::Ready(layout) => break layout,
            Metadata::Pending => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for magnet metadata"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    backend.select(&r, &[FileIdx::new(0)]).await.unwrap();
    loop {
        match backend.availability(&r, &chosen).await.unwrap() {
            Availability::Complete => break,
            Availability::Pieces(_) | Availability::Opaque { .. } => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for the payload from the peer"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    let Locator::LocalPath(path) = backend.locate(&r, &chosen).await.unwrap() else {
        panic!("expected a local path");
    };
    assert_eq!(tokio::fs::read(&path).await.unwrap(), payload);

    a.shutdown().await;
    b.shutdown().await;
}
