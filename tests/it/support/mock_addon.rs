use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::any;
use serde_json::Value;

use stremio_debrief::stdx::encoding::encode_uri_component;

use super::{RecordedRequest, Reply};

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
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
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
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

async fn handle(
    State(inner): State<Arc<Inner>>,
    request: axum::extract::Request,
) -> axum::response::Response {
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
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    };
    if let Some(gate) = &reply.gate {
        gate.wait().await;
    }
    reply.into_response()
}
