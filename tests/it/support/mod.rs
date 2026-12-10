use std::fmt;

use axum::body::Body as AxumBody;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use serde_json::Value;
use tokio::sync::watch;

pub mod fake_backend;
pub mod fixtures;
pub mod mock_addon;
pub mod native;
pub mod qbit;
pub mod server;
pub mod torrent_builder;
pub mod tracker;
pub mod web_seed;

#[derive(Clone)]
pub struct Gate {
    tx: watch::Sender<bool>,
}

impl Gate {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(false);
        Self { tx }
    }

    pub fn open(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_open(&self) -> bool {
        *self.tx.borrow()
    }

    pub async fn wait(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|open| *open).await;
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
    pub gate: Option<Gate>,
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self {
            status: 200,
            body: Body::Json(value),
            headers: Vec::new(),
            gate: None,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            body: Body::Empty,
            headers: Vec::new(),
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
            gate: None,
        }
    }

    pub fn empty() -> Self {
        Self::status(200)
    }

    pub fn redirect(location: &str) -> Self {
        Self::status(302).header("location", location)
    }

    pub fn gate(mut self, gate: Gate) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = Response::builder().status(status);
        for (name, value) in &self.headers {
            response = response.header(name, value);
        }
        let body = match self.body {
            Body::Json(value) => {
                response = response.header(header::CONTENT_TYPE, "application/json");
                AxumBody::from(serde_json::to_vec(&value).expect("json body"))
            }
            Body::Bytes {
                content_type,
                bytes,
            } => {
                response = response.header(header::CONTENT_TYPE, content_type);
                AxumBody::from(bytes)
            }
            Body::Empty => AxumBody::empty(),
        };
        response.body(body).expect("valid mock response")
    }
}
