#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::Value;
use tempfile::TempDir;
use url::Url;

use super::web_seed::RecordedRequest;

#[derive(Clone, Debug)]
pub enum ReplyBody {
    Json(Value),
    Bytes {
        content_type: String,
        bytes: Vec<u8>,
    },
    Empty,
}

#[derive(Clone, Debug)]
pub struct Reply {
    status: u16,
    body: ReplyBody,
    headers: Vec<(String, String)>,
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self {
            status: 200,
            body: ReplyBody::Json(value),
            headers: Vec::new(),
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            body: ReplyBody::Empty,
            headers: Vec::new(),
        }
    }

    pub fn bytes(content_type: &str, bytes: Vec<u8>) -> Self {
        Self {
            status: 200,
            body: ReplyBody::Bytes {
                content_type: content_type.to_string(),
                bytes,
            },
            headers: Vec::new(),
        }
    }

    pub fn empty() -> Self {
        Self::status(200)
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    fn without_files(mut self) -> Self {
        if let ReplyBody::Json(Value::Array(entries)) = &mut self.body {
            for entry in entries {
                if let Value::Object(entry) = entry {
                    entry.remove("files");
                }
            }
        }
        self
    }

    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = Response::builder().status(status);
        for (name, value) in &self.headers {
            response = response.header(name, value);
        }
        let body = match self.body {
            ReplyBody::Json(value) => {
                response = response.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&value).expect("serializable JSON"))
            }
            ReplyBody::Bytes {
                content_type,
                bytes,
            } => {
                response = response.header(header::CONTENT_TYPE, content_type);
                Body::from(bytes)
            }
            ReplyBody::Empty => Body::empty(),
        };
        response.body(body).expect("a valid response")
    }
}

struct WebUiState {
    routes: Mutex<HashMap<String, Vec<Reply>>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

pub struct QbitWebUi {
    url: Url,
    state: Arc<WebUiState>,
    task: tokio::task::JoinHandle<()>,
}

impl QbitWebUi {
    pub async fn start() -> Self {
        let state = Arc::new(WebUiState {
            routes: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
        });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("a free loopback port");
        let address = listener.local_addr().expect("a bound address");
        let router = Router::new().fallback(handle).with_state(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            url: Url::parse(&format!("http://127.0.0.1:{}", address.port()))
                .expect("a valid loopback URL"),
            state,
            task,
        }
    }

    pub fn url(&self) -> Url {
        self.url.clone()
    }

    pub fn route(&self, path: &str, replies: Vec<Reply>) {
        assert!(!replies.is_empty(), "a route needs at least one reply");
        self.state
            .routes
            .lock()
            .expect("route table")
            .insert(path.to_string(), replies);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().expect("request log").clone()
    }
}

impl Drop for QbitWebUi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(State(state): State<Arc<WebUiState>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20)
        .await
        .unwrap_or_default()
        .to_vec();
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().map(str::to_string);
    let method = parts.method;
    state
        .requests
        .lock()
        .expect("request log")
        .push(RecordedRequest {
            method: method.clone(),
            path: path.clone(),
            query: query.clone(),
            headers: parts.headers,
            body: body.clone(),
        });
    if method == axum::http::Method::POST
        && let Some(query) = &query
    {
        let body_keys: Vec<String> = url::form_urlencoded::parse(&body)
            .map(|(key, _)| key.into_owned())
            .collect();
        let missing_in_body = url::form_urlencoded::parse(query.as_bytes())
            .any(|(key, _)| !body_keys.iter().any(|body_key| body_key == key.as_ref()));
        if missing_in_body {
            return Reply::status(400).into_response();
        }
    }
    let mut reply = {
        let mut routes = state.routes.lock().expect("route table");
        match routes.get_mut(&path) {
            Some(queue) if queue.len() > 1 => queue.remove(0),
            Some(queue) => queue.first().cloned().unwrap_or_else(Reply::empty),
            None => Reply::status(404),
        }
    };
    let include_files = query
        .as_deref()
        .is_some_and(|query| query.split('&').any(|pair| pair == "includeFiles=true"));
    if path == "/api/v2/torrents/info" && !include_files {
        reply = reply.without_files();
    }
    reply.into_response()
}

pub struct QbitProcess {
    dir: TempDir,
    child: Option<Child>,
    url: Url,
    cache_dir: PathBuf,
    torrent_port: u16,
    config_path: PathBuf,
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free loopback port");
    listener.local_addr().expect("a bound address").port()
}

impl QbitProcess {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        let root = dir.path().to_path_buf();
        let webui_port = free_port();
        let mut torrent_port = free_port();
        while torrent_port == webui_port {
            torrent_port = free_port();
        }
        let cache_dir = root.join("cache");
        let downloads = root.join("downloads");
        let temp = root.join("temp");
        for path in [&cache_dir, &downloads, &temp] {
            tokio::fs::create_dir_all(path)
                .await
                .expect("a writable test directory");
        }
        let config_dir = root.join("qBittorrent").join("config");
        tokio::fs::create_dir_all(&config_dir)
            .await
            .expect("a writable config directory");
        let config_path = if cfg!(target_os = "macos") {
            config_dir.join("qBittorrent.ini")
        } else {
            config_dir.join("qBittorrent.conf")
        };
        let interface = if cfg!(target_os = "macos") {
            "lo0"
        } else {
            "lo"
        };
        let ini = format!(
            "[LegalNotice]\nAccepted=true\n\n[BitTorrent]\nSession\\DefaultSavePath={downloads}\nSession\\TempPath={temp}\nSession\\TempPathEnabled=false\nSession\\QueueingSystemEnabled=false\nSession\\DHTEnabled=false\nSession\\PeXEnabled=false\nSession\\LSDEnabled=false\nSession\\Interface={interface}\nSession\\InterfaceAddress=127.0.0.1\nSession\\Port={torrent_port}\nSession\\UPnPEnabled=false\n\n[Network]\nPortForwardingEnabled=false\n\n[WebUI]\nAddress=127.0.0.1\nPort={webui_port}\nLocalHostAuth=false\nUsername=admin\n",
            downloads = downloads.display(),
            temp = temp.display(),
        );
        tokio::fs::write(&config_path, ini)
            .await
            .expect("a writable config file");
        let child = Command::new("qbittorrent-nox")
            .arg(format!("--profile={}", root.display()))
            .arg(format!("--webui-port={webui_port}"))
            .arg(format!("--torrenting-port={torrent_port}"))
            .arg("--confirm-legal-notice")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("qbittorrent-nox in PATH (run inside nix develop)");
        let url = Url::parse(&format!("http://127.0.0.1:{webui_port}/")).expect("a valid URL");
        let mut process = Self {
            dir,
            child: Some(child),
            url,
            cache_dir,
            torrent_port,
            config_path,
        };
        process.wait_webui().await;
        process
    }

    async fn wait_webui(&mut self) {
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(child) = self.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                panic!("qbittorrent-nox exited during startup: {status}");
            }
            let probe = client
                .get(
                    self.url
                        .join("api/v2/app/webapiVersion")
                        .expect("a valid URL"),
                )
                .timeout(Duration::from_secs(2))
                .send()
                .await;
            if probe.is_ok_and(|response| response.status().is_success()) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "qbittorrent-nox did not start its WebUI"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn url(&self) -> Url {
        self.url.clone()
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn torrent_port(&self) -> u16 {
        self.torrent_port
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub async fn preferences(&self) -> Value {
        reqwest::Client::new()
            .get(
                self.url
                    .join("api/v2/app/preferences")
                    .expect("a valid URL"),
            )
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .expect("the qBittorrent WebUI to answer")
            .json()
            .await
            .expect("qBittorrent preferences JSON")
    }

    pub async fn shutdown(mut self) {
        let client = reqwest::Client::new();
        let _ = client
            .post(self.url.join("api/v2/app/shutdown").expect("a valid URL"))
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let exited = match self.child.as_mut() {
                Some(child) => !matches!(child.try_wait(), Ok(None)),
                None => true,
            };
            if exited {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                if let Some(child) = self.child.as_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.child = None;
    }
}

impl Drop for QbitProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
