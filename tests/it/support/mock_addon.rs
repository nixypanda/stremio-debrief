use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body as AxumBody;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::Value;
use tokio::sync::Notify;

use stremio_debrief::core::stremio::encode_uri_component;

#[derive(Clone)]
pub struct Gate(Arc<GateInner>);

struct GateInner {
    open: AtomicBool,
    notify: Notify,
}

impl Gate {
    pub fn new() -> Self {
        Self(Arc::new(GateInner {
            open: AtomicBool::new(false),
            notify: Notify::new(),
        }))
    }

    pub fn open(&self) {
        self.0.open.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_open(&self) -> bool {
        self.0.open.load(Ordering::SeqCst)
    }

    pub async fn wait(&self) {
        loop {
            if self.is_open() {
                return;
            }
            let notified = self.0.notify.notified();
            if self.is_open() {
                return;
            }
            notified.await;
        }
    }
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gate")
            .field("open", &self.is_open())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: Method,
    pub path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug)]
pub enum Body {
    Json(Value),
    Bytes {
        content_type: String,
        bytes: Vec<u8>,
    },
    Empty,
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub body: Body,
    pub headers: Vec<(String, String)>,
    pub delay: Option<Duration>,
    pub gate: Option<Gate>,
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self {
            status: 200,
            body: Body::Json(value),
            headers: Vec::new(),
            delay: None,
            gate: None,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            body: Body::Empty,
            headers: Vec::new(),
            delay: None,
            gate: None,
        }
    }

    pub fn bytes(content_type: &str, bytes: Vec<u8>) -> Self {
        Self {
            status: 200,
            body: Body::Bytes {
                content_type: content_type.to_string(),
                bytes,
            },
            headers: Vec::new(),
            delay: None,
            gate: None,
        }
    }

    pub fn redirect(location: &str) -> Self {
        Self::status(302).header("location", location)
    }

    #[allow(dead_code)]
    pub fn hang() -> Self {
        Self::status(200).gate(Gate::new())
    }

    #[allow(dead_code)]
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    pub fn gate(mut self, gate: Gate) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

struct Inner {
    base_url: String,
    routes: Mutex<HashMap<String, Reply>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

#[derive(Clone)]
pub struct MockAddon {
    inner: Arc<Inner>,
}

impl MockAddon {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock addon");
        let address = listener.local_addr().expect("mock addon address");
        let inner = Arc::new(Inner {
            base_url: format!("http://127.0.0.1:{}", address.port()),
            routes: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .fallback(any(handle))
            .with_state(inner.clone());
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("mock addon server");
        });
        Self { inner }
    }

    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    pub fn manifest_url(&self) -> String {
        format!("{}/manifest.json", self.base_url())
    }

    pub fn manifest_url_with_query(&self, query: &str) -> String {
        format!("{}/manifest.json?{query}", self.base_url())
    }

    pub fn route(&self, path: &str, reply: Reply) {
        self.inner
            .routes
            .lock()
            .expect("mock addon routes")
            .insert(path.to_string(), reply);
    }

    pub fn stream(&self, kind: &str, id: &str, streams: Value) {
        self.stream_reply(
            kind,
            id,
            Reply::json(serde_json::json!({ "streams": streams })),
        );
    }

    pub fn stream_reply(&self, kind: &str, id: &str, reply: Reply) {
        self.route(
            &format!(
                "/stream/{}/{}.json",
                encode_uri_component(kind),
                encode_uri_component(id)
            ),
            reply,
        );
    }

    pub fn meta(&self, kind: &str, id: &str, meta: Value) {
        self.meta_reply(kind, id, Reply::json(serde_json::json!({ "meta": meta })));
    }

    pub fn meta_reply(&self, kind: &str, id: &str, reply: Reply) {
        self.route(
            &format!(
                "/meta/{}/{}.json",
                encode_uri_component(kind),
                encode_uri_component(id)
            ),
            reply,
        );
    }

    pub fn torrent(&self, path: &str, bytes: Vec<u8>) {
        self.torrent_reply(path, Reply::bytes("application/x-bittorrent", bytes));
    }

    pub fn torrent_reply(&self, path: &str, reply: Reply) {
        self.route(path, reply);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.inner
            .requests
            .lock()
            .expect("mock addon requests")
            .clone()
    }

    pub fn clear_requests(&self) {
        self.inner
            .requests
            .lock()
            .expect("mock addon requests")
            .clear();
    }

    pub async fn wait_for_request(&self, path: &str) -> RecordedRequest {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(request) = self
                .requests()
                .into_iter()
                .find(|request| request.path == path)
            {
                return request;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no request for {path}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn handle(State(inner): State<Arc<Inner>>, request: axum::extract::Request) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers = request.headers().clone();
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap_or_default()
        .to_vec();
    inner
        .requests
        .lock()
        .expect("mock addon requests")
        .push(RecordedRequest {
            method,
            path: uri.path().to_string(),
            query: uri.query().map(str::to_string),
            headers,
            body,
        });
    let reply = inner
        .routes
        .lock()
        .expect("mock addon routes")
        .get(uri.path())
        .cloned();
    let Some(reply) = reply else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    };
    if let Some(gate) = &reply.gate {
        gate.wait().await;
    }
    if let Some(delay) = reply.delay {
        tokio::time::sleep(delay).await;
    }
    let mut builder =
        Response::builder().status(StatusCode::from_u16(reply.status).unwrap_or(StatusCode::OK));
    for (name, value) in &reply.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let body = match &reply.body {
        Body::Json(value) => {
            builder = builder.header("content-type", "application/json");
            AxumBody::from(serde_json::to_vec(value).expect("json body"))
        }
        Body::Bytes {
            content_type,
            bytes,
        } => {
            builder = builder.header("content-type", content_type.as_str());
            AxumBody::from(bytes.clone())
        }
        Body::Empty => AxumBody::empty(),
    };
    builder.body(body).expect("valid mock response")
}
