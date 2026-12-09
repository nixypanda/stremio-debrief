use std::collections::HashMap;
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
    Availability, FileChoice, FileIdx, InfoHash, RelPath, TorrentLayout, TorrentRef,
    WebSeed as CoreWebSeed,
};

use crate::support::RecordedRequest;
use crate::support::Reply;
use crate::support::qbit::{QbitProcess, QbitWebUi};
use crate::support::torrent_builder::{TorrentBuilder, content};
use crate::support::web_seed::WebSeed;

fn hash() -> InfoHash {
    "0123456789abcdef0123456789abcdef01234567".parse().unwrap()
}

fn hash_at(byte: u8) -> InfoHash {
    format!("{byte:02x}").repeat(20).parse().unwrap()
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

fn qbit_backend(webui: &QbitWebUi) -> QbitBackend {
    QbitBackend::new(
        webui.url(),
        Some("admin".into()),
        "pw".into(),
        None,
        PathBuf::from("/cache"),
    )
}

fn form_fields(request: &RecordedRequest) -> HashMap<String, String> {
    url::form_urlencoded::parse(&request.body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn split_bytes<'a>(mut haystack: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    while let Some(position) = haystack
        .windows(needle.len())
        .position(|window| window == needle)
    {
        out.push(&haystack[..position]);
        haystack = &haystack[position + needle.len()..];
    }
    out.push(haystack);
    out
}

fn multipart_fields(request: &RecordedRequest) -> HashMap<String, Vec<u8>> {
    let content_type = request.headers["content-type"].to_str().unwrap();
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .unwrap()
        .trim_matches('"');
    let delimiter = format!("--{boundary}");
    let mut fields = HashMap::new();
    for chunk in split_bytes(&request.body, delimiter.as_bytes()) {
        let chunk = chunk.strip_prefix(b"\r\n").unwrap_or(chunk);
        if chunk.is_empty() || chunk.starts_with(b"--") {
            continue;
        }
        let Some(position) = chunk.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&chunk[..position]);
        let mut value = &chunk[position + 4..];
        value = value.strip_suffix(b"\r\n").unwrap_or(value);
        let name = head
            .split("name=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap();
        fields.insert(name.to_string(), value.to_vec());
    }
    fields
}

fn ours_entry(hash: InfoHash) -> Value {
    json!({
        "hash": hash.to_string(),
        "category": "stremio-debrief",
        "state": "stalledDL",
        "has_metadata": true,
        "save_path": format!("/cache/{hash}"),
        "seq_dl": true,
        "f_l_piece_prio": true
    })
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
    let backend = qbit_backend(&webui);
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
    let backend = qbit_backend(&webui);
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
    let backend = qbit_backend(&webui);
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

#[derive(Clone, Copy, Debug)]
enum Attempt {
    Select,
    Deselect,
    Stop,
    Remove,
    Export,
}

#[tokio::test]
async fn qbit_foreign_torrent_blocks_mutations_table() {
    let hash = hash();
    for attempt in [
        Attempt::Select,
        Attempt::Deselect,
        Attempt::Stop,
        Attempt::Remove,
        Attempt::Export,
    ] {
        let webui = QbitWebUi::start().await;
        webui.route(
            "/api/v2/torrents/info",
            vec![Reply::json(json!([{
                "hash": hash.to_string(),
                "category": "arr",
                "state": "stoppedDL",
                "has_metadata": true
            }]))],
        );
        let cache = tempfile::tempdir().unwrap();
        let torrent_dir = cache.path().join(hash.to_string());
        std::fs::create_dir_all(&torrent_dir).unwrap();
        std::fs::write(torrent_dir.join("keep.bin"), b"keep").unwrap();
        let backend = QbitBackend::new(
            webui.url(),
            Some("admin".into()),
            "pw".into(),
            None,
            cache.path().to_path_buf(),
        );
        let r = BackendRef::new(hash);
        let error = match attempt {
            Attempt::Select => backend.select(&r, &[FileIdx::new(0)]).await.unwrap_err(),
            Attempt::Deselect => backend.deselect(&r, &[FileIdx::new(0)]).await.unwrap_err(),
            Attempt::Stop => backend.stop(&r).await.unwrap_err(),
            Attempt::Remove => backend.remove(&r, true).await.unwrap_err(),
            Attempt::Export => backend.export(&r).await.unwrap_err(),
        };
        assert!(
            matches!(error, BackendError::ForeignTorrent),
            "{attempt:?}: {error:?}"
        );
        assert!(
            webui
                .requests()
                .iter()
                .all(|request| request.path == "/api/v2/torrents/info"),
            "{attempt:?}"
        );
        assert!(torrent_dir.join("keep.bin").exists(), "{attempt:?}");
    }
}

#[tokio::test]
async fn qbit_add_flags_table() {
    for magnet in [false, true] {
        let webui = QbitWebUi::start().await;
        let hash = hash();
        let state = if magnet {
            json!({ "hash": hash.to_string(), "category": "stremio-debrief", "state": "metaDL", "has_metadata": false, "save_path": format!("/cache/{hash}") })
        } else {
            ours_entry(hash)
        };
        webui.route(
            "/api/v2/torrents/info",
            vec![Reply::json(json!([])), Reply::json(json!([state]))],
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
        webui.route("/api/v2/torrents/start", vec![Reply::empty()]);
        let backend = qbit_backend(&webui);
        let source = if magnet {
            TorrentSource::Magnet
        } else {
            TorrentSource::File(vec![1, 2, 3])
        };
        let added = backend.ensure(&reference(hash), source).await.unwrap();
        assert_eq!(added.hash(), hash);
        let adds: Vec<RecordedRequest> = webui
            .requests()
            .into_iter()
            .filter(|request| request.path == "/api/v2/torrents/add")
            .collect();
        assert_eq!(adds.len(), 1);
        let fields = multipart_fields(&adds[0]);
        if magnet {
            assert_eq!(fields["stopped"].as_slice(), b"false");
            assert_eq!(fields["stopCondition"].as_slice(), b"MetadataReceived");
            assert!(
                String::from_utf8_lossy(&fields["urls"])
                    .starts_with(&format!("magnet:?xt=urn:btih:{hash}"))
            );
            assert!(!fields.contains_key("torrents"));
        } else {
            assert_eq!(fields["stopped"].as_slice(), b"true");
            assert!(!fields.contains_key("stopCondition"));
            assert_eq!(fields["torrents"], vec![1u8, 2, 3]);
            assert!(!fields.contains_key("urls"));
        }
    }
}

#[tokio::test]
async fn qbit_select_sends_one_prio_request() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/info",
        vec![Reply::json(json!([ours_entry(hash)]))],
    );
    webui.route(
        "/api/v2/torrents/files",
        vec![Reply::json(json!([
            { "index": 0, "size": 10, "progress": 0.0, "priority": 0 },
            { "index": 1, "size": 10, "progress": 0.0, "priority": 0 }
        ]))],
    );
    webui.route("/api/v2/torrents/filePrio", vec![Reply::empty()]);
    webui.route("/api/v2/torrents/start", vec![Reply::empty()]);
    let backend = qbit_backend(&webui);
    backend
        .select(&BackendRef::new(hash), &[FileIdx::new(0), FileIdx::new(1)])
        .await
        .unwrap();
    let prios: Vec<RecordedRequest> = webui
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v2/torrents/filePrio")
        .collect();
    assert_eq!(prios.len(), 1);
    let fields = form_fields(&prios[0]);
    assert_eq!(fields["id"], "0|1");
    assert_eq!(fields["priority"], "1");
}

#[tokio::test]
async fn qbit_select_waits_until_started() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    let entry = |state: &str| {
        let mut entry = ours_entry(hash);
        entry["state"] = json!(state);
        json!([entry])
    };
    webui.route(
        "/api/v2/torrents/info",
        vec![
            Reply::json(entry("stalledDL")),
            Reply::json(entry("stalledDL")),
            Reply::json(entry("stalledDL")),
            Reply::json(entry("stalledDL")),
            Reply::json(entry("stoppedDL")),
            Reply::json(entry("stoppedDL")),
            Reply::json(entry("stoppedDL")),
            Reply::json(entry("stalledDL")),
        ],
    );
    webui.route(
        "/api/v2/torrents/files",
        vec![Reply::json(json!([
            { "index": 0, "size": 10, "progress": 0.0, "priority": 0 }
        ]))],
    );
    webui.route("/api/v2/torrents/filePrio", vec![Reply::empty()]);
    webui.route("/api/v2/torrents/start", vec![Reply::empty()]);
    let backend = qbit_backend(&webui);
    backend
        .select(&BackendRef::new(hash), &[FileIdx::new(0)])
        .await
        .unwrap();
    let requests = webui.requests();
    let start = requests
        .iter()
        .position(|request| request.path == "/api/v2/torrents/start")
        .expect("a start request");
    let polls = requests[start..]
        .iter()
        .filter(|request| request.path == "/api/v2/torrents/info")
        .count();
    assert!(polls >= 3, "{polls}");
}

#[tokio::test]
async fn qbit_select_never_uses_max_priority() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/info",
        vec![Reply::json(json!([ours_entry(hash)]))],
    );
    webui.route(
        "/api/v2/torrents/files",
        vec![Reply::json(json!([
            { "index": 0, "size": 10, "progress": 0.0, "priority": 0 },
            { "index": 1, "size": 10, "progress": 0.0, "priority": 1 },
            { "index": 2, "size": 10, "progress": 0.0, "priority": 7 }
        ]))],
    );
    webui.route("/api/v2/torrents/filePrio", vec![Reply::empty()]);
    webui.route("/api/v2/torrents/start", vec![Reply::empty()]);
    let backend = qbit_backend(&webui);
    let files = [FileIdx::new(0), FileIdx::new(1), FileIdx::new(2)];
    backend
        .select(&BackendRef::new(hash), &files)
        .await
        .unwrap();
    let prios: Vec<RecordedRequest> = webui
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v2/torrents/filePrio")
        .collect();
    assert!(!prios.is_empty());
    let mut legacy_rewritten = false;
    for request in &prios {
        let fields = form_fields(request);
        assert_eq!(fields["priority"], "1");
        legacy_rewritten |= fields["id"].split('|').any(|id| id == "2");
    }
    assert!(legacy_rewritten);
    assert!(
        prios
            .iter()
            .all(|request| form_fields(request)["priority"] != "7")
    );
}

#[tokio::test]
async fn qbit_select_widens_table() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/files",
        vec![
            Reply::json(json!([
                { "index": 0, "size": 10, "progress": 0.0, "priority": 1 },
                { "index": 1, "size": 10, "progress": 0.0, "priority": 1 },
                { "index": 2, "size": 10, "progress": 0.0, "priority": 1 }
            ])),
            Reply::json(json!([
                { "index": 0, "size": 10, "progress": 0.0, "priority": 1 },
                { "index": 1, "size": 10, "progress": 0.0, "priority": 1 },
                { "index": 2, "size": 10, "progress": 0.0, "priority": 0 }
            ])),
        ],
    );
    let flags = |sequential: bool| {
        Reply::json(json!([{
            "hash": hash.to_string(),
            "category": "stremio-debrief",
            "seq_dl": sequential,
            "f_l_piece_prio": sequential,
            "state": "stalledDL"
        }]))
    };
    webui.route("/api/v2/torrents/info", vec![flags(false)]);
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
    let backend = qbit_backend(&webui);
    let r = BackendRef::new(hash);
    backend
        .select(&r, &[FileIdx::new(0), FileIdx::new(1)])
        .await
        .unwrap();
    let skips: Vec<RecordedRequest> = webui
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v2/torrents/filePrio")
        .collect();
    assert_eq!(skips.len(), 1);
    let fields = form_fields(&skips[0]);
    assert_eq!(fields["id"], "2");
    assert_eq!(fields["priority"], "0");

    webui.route("/api/v2/torrents/info", vec![flags(true)]);
    backend.select(&r, &[FileIdx::new(2)]).await.unwrap();
    let widens: Vec<RecordedRequest> = webui
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v2/torrents/filePrio")
        .skip(1)
        .collect();
    assert_eq!(widens.len(), 1);
    let fields = form_fields(&widens[0]);
    assert_eq!(fields["id"], "2");
    assert_eq!(fields["priority"], "1");
    let mut model: HashMap<u32, u32> = HashMap::from([(0, 1), (1, 1), (2, 0)]);
    for request in &widens {
        let fields = form_fields(request);
        for id in fields["id"].split('|') {
            let id: u32 = id.parse().unwrap();
            let priority: u32 = fields["priority"].parse().unwrap();
            if model[&id] != 0 {
                assert_ne!(priority, 0, "a selected file was lowered");
            }
            model.insert(id, priority);
        }
    }
    assert_eq!(model, HashMap::from([(0, 1), (1, 1), (2, 1)]));

    let toggles: Vec<RecordedRequest> = webui
        .requests()
        .into_iter()
        .filter(|request| {
            request.path == "/api/v2/torrents/toggleSequentialDownload"
                || request.path == "/api/v2/torrents/toggleFirstLastPiecePrio"
        })
        .collect();
    assert_eq!(toggles.len(), 2);
    for request in &toggles {
        assert_eq!(form_fields(request)["hashes"], hash.to_string());
        assert!(request.query.is_none());
    }

    backend.deselect(&r, &[FileIdx::new(0)]).await.unwrap();
    let last = webui
        .requests()
        .into_iter()
        .rfind(|request| request.path == "/api/v2/torrents/filePrio")
        .unwrap();
    let fields = form_fields(&last);
    assert_eq!(fields["id"], "0");
    assert_eq!(fields["priority"], "0");
}

#[tokio::test]
async fn qbit_status_filters_and_priority() {
    let webui = QbitWebUi::start().await;
    let ours = hash_at(1);
    let files = json!([{ "index": 0, "size": 100, "progress": 0.5, "priority": 1 }]);
    webui.route(
        "/api/v2/torrents/info",
        vec![Reply::json(json!([
            { "hash": ours.to_string(), "category": "stremio-debrief", "state": "stalledDL", "has_metadata": true, "files": files },
            { "hash": hash_at(2).to_string(), "category": "stremio-debrief-x", "state": "stalledDL", "has_metadata": true, "files": [] },
            { "hash": hash_at(3).to_string(), "category": "arr", "state": "stalledDL", "has_metadata": true, "files": [] },
            { "hash": hash_at(4).to_string(), "category": "", "state": "stalledDL", "has_metadata": true, "files": [] }
        ]))],
    );
    let backend = qbit_backend(&webui);
    let statuses = backend.status().await.unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].hash, ours);
    assert_eq!(statuses[0].files.len(), 1);
    assert!(statuses[0].files[0].selected);
}

#[tokio::test]
async fn qbit_progress_one_is_complete() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/files",
        vec![Reply::json(json!([
            { "index": 0, "size": 8, "progress": 1.0, "priority": 7 }
        ]))],
    );
    let backend = qbit_backend(&webui);
    let layout = TorrentLayout::new(4, vec![(RelPath::parse("a.mkv").unwrap(), 8)]).unwrap();
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    let availability = backend
        .availability(&BackendRef::new(hash), &chosen)
        .await
        .unwrap();
    assert!(matches!(availability, Availability::Complete));
    assert!(
        webui
            .requests()
            .iter()
            .all(|request| request.path == "/api/v2/torrents/files")
    );
}

#[tokio::test]
async fn qbit_symlink_cache_not_followed() {
    for (index, outside_target) in [(1u8, true), (2u8, false)] {
        let cache = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("sentinel"), b"x").unwrap();
        let victim = cache.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("sentinel"), b"x").unwrap();
        let target = if outside_target {
            outside.path()
        } else {
            victim.as_path()
        };
        let link = cache.path().join(hash_at(index).to_string());
        std::os::unix::fs::symlink(target, &link).unwrap();
        let webui = QbitWebUi::start().await;
        webui.route(
            "/api/v2/torrents/info",
            vec![Reply::json(json!([ours_entry(hash_at(index))]))],
        );
        webui.route("/api/v2/torrents/delete", vec![Reply::empty()]);
        let backend = QbitBackend::new(
            webui.url(),
            None,
            String::new(),
            None,
            cache.path().to_path_buf(),
        );
        backend
            .remove(&BackendRef::new(hash_at(index)), true)
            .await
            .unwrap();
        assert!(outside.path().join("sentinel").exists());
        assert!(victim.join("sentinel").exists());
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    let cache = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("sentinel"), b"x").unwrap();
    let webui = QbitWebUi::start().await;
    webui.route("/api/v2/torrents/info", vec![Reply::json(json!([]))]);
    let backend = QbitBackend::new(
        webui.url(),
        None,
        String::new(),
        None,
        cache.path().to_path_buf(),
    );
    let real = cache.path().join(hash_at(3).to_string());
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(outside.path(), real.join("inner")).unwrap();
    backend
        .remove(&BackendRef::new(hash_at(3)), true)
        .await
        .unwrap();
    assert!(outside.path().join("sentinel").exists());
    assert!(!real.exists());
}

#[tokio::test]
async fn qbit_failed_add_is_removed() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/info",
        vec![
            Reply::json(json!([])),
            Reply::json(json!([ours_entry(hash)])),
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
    webui.route("/api/v2/torrents/addWebSeeds", vec![Reply::status(500)]);
    webui.route("/api/v2/torrents/delete", vec![Reply::empty()]);
    let backend = qbit_backend(&webui);
    let mut torrent_ref = reference(hash);
    torrent_ref.web_seeds = vec![
        CoreWebSeed::parse("http://127.0.0.1:9/one").unwrap(),
        CoreWebSeed::parse("http://127.0.0.1:9/two").unwrap(),
    ];
    assert!(matches!(
        backend
            .ensure(&torrent_ref, TorrentSource::File(vec![1, 2, 3]))
            .await,
        Err(BackendError::Unavailable(_))
    ));
    let requests = webui.requests();
    let webseed_adds: Vec<&RecordedRequest> = requests
        .iter()
        .filter(|request| request.path == "/api/v2/torrents/addWebSeeds")
        .collect();
    assert_eq!(webseed_adds.len(), 1);
    assert_eq!(
        form_fields(webseed_adds[0])["urls"],
        "http://127.0.0.1:9/one|http://127.0.0.1:9/two"
    );
    let deletes: Vec<&RecordedRequest> = requests
        .iter()
        .filter(|request| request.path == "/api/v2/torrents/delete")
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(form_fields(deletes[0])["deleteFiles"], "false");
}

#[tokio::test]
async fn qbit_ensure_rejects_foreign_save_path() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    webui.route(
        "/api/v2/torrents/info",
        vec![Reply::json(json!([{
            "hash": hash.to_string(),
            "category": "stremio-debrief",
            "state": "stoppedDL",
            "has_metadata": true,
            "save_path": "/elsewhere"
        }]))],
    );
    let backend = QbitBackend::new(
        webui.url(),
        None,
        String::new(),
        None,
        PathBuf::from("/cache"),
    );
    assert!(matches!(
        backend
            .ensure(&reference(hash), TorrentSource::File(vec![1, 2, 3]))
            .await,
        Err(BackendError::Unavailable(_))
    ));
    assert!(
        webui
            .requests()
            .iter()
            .all(|request| request.path != "/api/v2/torrents/add")
    );
}

#[tokio::test]
async fn qbit_stop_accepts_checking() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    let checking = json!([{
        "hash": hash.to_string(),
        "category": "stremio-debrief",
        "state": "checkingUP",
        "has_metadata": true
    }]);
    webui.route("/api/v2/torrents/info", vec![Reply::json(checking)]);
    webui.route(
        "/api/v2/app/version",
        vec![Reply::bytes("text/plain", b"v5.3.1".to_vec())],
    );
    webui.route("/api/v2/torrents/stop", vec![Reply::empty()]);
    let backend = qbit_backend(&webui);
    backend.stop(&BackendRef::new(hash)).await.unwrap();
}

#[tokio::test]
async fn qbit_force_start_when_queued() {
    let webui = QbitWebUi::start().await;
    let hash = hash();
    let queued = json!([{ "hash": hash.to_string(), "category": "stremio-debrief", "state": "queuedDL", "has_metadata": true, "seq_dl": true, "f_l_piece_prio": true }]);
    let forced = json!([{ "hash": hash.to_string(), "category": "stremio-debrief", "state": "forcedDL", "has_metadata": true, "seq_dl": true, "f_l_piece_prio": true }]);
    webui.route(
        "/api/v2/torrents/info",
        vec![
            Reply::json(queued.clone()),
            Reply::json(queued.clone()),
            Reply::json(queued.clone()),
            Reply::json(queued.clone()),
            Reply::json(queued),
            Reply::json(forced),
        ],
    );
    webui.route(
        "/api/v2/torrents/files",
        vec![Reply::json(json!([
            { "index": 0, "size": 10, "progress": 0.0, "priority": 0 }
        ]))],
    );
    webui.route("/api/v2/torrents/filePrio", vec![Reply::empty()]);
    webui.route("/api/v2/torrents/start", vec![Reply::empty()]);
    webui.route("/api/v2/torrents/setForceStart", vec![Reply::empty()]);
    let backend = qbit_backend(&webui);
    backend
        .select(&BackendRef::new(hash), &[FileIdx::new(0)])
        .await
        .unwrap();
    let force: Vec<RecordedRequest> = webui
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v2/torrents/setForceStart")
        .collect();
    assert_eq!(force.len(), 1);
    let fields = form_fields(&force[0]);
    assert_eq!(fields["hashes"], hash.to_string());
    assert_eq!(fields["value"], "true");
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

async fn raw_webseeds(process: &QbitProcess, hash: InfoHash) -> Vec<String> {
    let mut url = process.url().join("api/v2/torrents/webseeds").unwrap();
    url.query_pairs_mut().append_pair("hash", &hash.to_string());
    let value: Value = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    value
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| entry.get("url").and_then(Value::as_str).map(str::to_string))
        .collect()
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

fn state_is_stopped(entries: &[Value]) -> bool {
    entries
        .first()
        .and_then(|entry| entry.get("state"))
        .and_then(Value::as_str)
        .is_some_and(|state| state.starts_with("stopped") || state.starts_with("paused"))
}

#[tokio::test]
#[ignore]
async fn l3_qbit_round_trip() {
    let process = QbitProcess::start().await;
    assert_isolated(&process.preferences().await, process.torrent_port());

    let payload = content(7, 256 * 1024);
    let seed_a = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    let seed_b = WebSeed::start(vec![("movie.mp4".to_string(), payload.clone())]).await;
    seed_a.gate().open();
    seed_b.gate().open();
    let built = TorrentBuilder::new("movie.mp4")
        .piece_len(32 * 1024)
        .single(payload.clone())
        .url_list(seed_a.url().as_str())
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
    let foreign_dir = process.cache_dir().join("foreign");
    raw_add(&process, &foreign.bytes, None, &foreign_dir, false).await;
    let foreign_ref = BackendRef::new(foreign.hash);
    assert!(matches!(
        backend
            .ensure(
                &reference(foreign.hash),
                TorrentSource::File(foreign.bytes.clone())
            )
            .await,
        Err(BackendError::ForeignTorrent)
    ));
    assert!(matches!(
        backend.select(&foreign_ref, &[FileIdx::new(0)]).await,
        Err(BackendError::ForeignTorrent)
    ));
    assert!(matches!(
        backend.deselect(&foreign_ref, &[FileIdx::new(0)]).await,
        Err(BackendError::ForeignTorrent)
    ));
    assert!(matches!(
        backend.stop(&foreign_ref).await,
        Err(BackendError::ForeignTorrent)
    ));
    assert!(matches!(
        backend.remove(&foreign_ref, true).await,
        Err(BackendError::ForeignTorrent)
    ));
    assert!(matches!(
        backend.export(&foreign_ref).await,
        Err(BackendError::ForeignTorrent)
    ));
    assert_eq!(raw_info(&process, foreign.hash).await.len(), 1);

    let mut torrent_ref = reference(built.hash);
    torrent_ref.web_seeds = vec![CoreWebSeed::parse(seed_b.url().as_str()).unwrap()];
    torrent_ref.filename_hint = Some(built.name.clone());
    let r = backend
        .ensure(&torrent_ref, TorrentSource::File(built.bytes.clone()))
        .await
        .unwrap();
    assert_eq!(r.hash(), built.hash);
    let webseeds = raw_webseeds(&process, built.hash).await;
    for seed in [&seed_a, &seed_b] {
        let expected = seed.url();
        assert!(
            webseeds
                .iter()
                .any(|url| url.trim_end_matches('/') == expected.as_str().trim_end_matches('/')),
            "{webseeds:?} missing {expected}"
        );
    }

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

    for path in [
        "api/v2/torrents/toggleSequentialDownload",
        "api/v2/torrents/toggleFirstLastPiecePrio",
    ] {
        raw_post(&process, path, vec![("hashes", built.hash.to_string())]).await;
    }
    wait_raw(
        &process,
        built.hash,
        "flags off",
        Duration::from_secs(30),
        |entries| {
            entries.first().is_some_and(|entry| {
                entry["seq_dl"] == json!(false) && entry["f_l_piece_prio"] == json!(false)
            })
        },
    )
    .await;
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    backend.select(&r, &[FileIdx::new(0)]).await.unwrap();
    wait_raw(
        &process,
        built.hash,
        "flags on",
        Duration::from_secs(30),
        |entries| {
            entries.first().is_some_and(|entry| {
                entry["seq_dl"] == json!(true) && entry["f_l_piece_prio"] == json!(true)
            })
        },
    )
    .await;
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

    let misplaced = TorrentBuilder::new("misplaced.bin")
        .single(content(10, 1024))
        .build();
    raw_add(
        &process,
        &misplaced.bytes,
        Some("stremio-debrief"),
        &process.cache_dir().join("elsewhere"),
        false,
    )
    .await;
    assert!(matches!(
        backend
            .ensure(
                &reference(misplaced.hash),
                TorrentSource::File(misplaced.bytes.clone())
            )
            .await,
        Err(BackendError::Unavailable(_))
    ));
    assert_eq!(raw_info(&process, misplaced.hash).await.len(), 1);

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

    for hash in [foreign.hash, misplaced.hash] {
        let _ = raw_post(
            &process,
            "api/v2/torrents/delete",
            vec![
                ("hashes", hash.to_string()),
                ("deleteFiles", "true".to_string()),
            ],
        )
        .await;
    }
    process.shutdown().await;
}

#[tokio::test]
#[ignore]
async fn l3_qbit_force_start_when_queued() {
    let process = QbitProcess::start().await;
    assert_isolated(&process.preferences().await, process.torrent_port());
    raw_post(
        &process,
        "api/v2/app/setPreferences",
        vec![(
            "json",
            json!({ "queueing_enabled": true, "max_active_downloads": 1 }).to_string(),
        )],
    )
    .await;
    let backend = QbitBackend::new(
        process.url(),
        None,
        String::new(),
        Some("stremio-debrief".into()),
        process.cache_dir().to_path_buf(),
    );

    let seed_a = WebSeed::start(vec![("a.bin".to_string(), content(21, 64 * 1024))]).await;
    let built_a = TorrentBuilder::new("a.bin")
        .piece_len(16 * 1024)
        .single(content(21, 64 * 1024))
        .url_list(seed_a.url().as_str())
        .build();
    let ra = backend
        .ensure(
            &reference(built_a.hash),
            TorrentSource::File(built_a.bytes.clone()),
        )
        .await
        .unwrap();
    backend.select(&ra, &[FileIdx::new(0)]).await.unwrap();

    let seed_b = WebSeed::start(vec![("b.bin".to_string(), content(22, 64 * 1024))]).await;
    let built_b = TorrentBuilder::new("b.bin")
        .piece_len(16 * 1024)
        .single(content(22, 64 * 1024))
        .url_list(seed_b.url().as_str())
        .build();
    let rb = backend
        .ensure(
            &reference(built_b.hash),
            TorrentSource::File(built_b.bytes.clone()),
        )
        .await
        .unwrap();

    let _ = raw_post(
        &process,
        "api/v2/torrents/start",
        vec![("hashes", built_b.hash.to_string())],
    )
    .await;
    wait_raw(
        &process,
        built_b.hash,
        "the queued torrent",
        Duration::from_secs(30),
        |entries| {
            entries
                .first()
                .and_then(|entry| entry.get("state"))
                .and_then(Value::as_str)
                .is_some_and(|state| state.starts_with("queued"))
        },
    )
    .await;

    backend.select(&rb, &[FileIdx::new(0)]).await.unwrap();
    let entries = raw_info(&process, built_b.hash).await;
    let state = entries[0]["state"].as_str().unwrap();
    assert!(!state.starts_with("queued"), "{state}");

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
        state_is_stopped,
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
