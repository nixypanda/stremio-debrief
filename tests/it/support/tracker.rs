use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::response::Response;
use axum::routing::get;
use tokio::task::JoinHandle;

pub struct Tracker {
    announce_url: String,
    peers: Arc<Mutex<Vec<SocketAddr>>>,
    task: JoinHandle<()>,
}

impl Tracker {
    pub async fn start() -> Self {
        let peers: Arc<Mutex<Vec<SocketAddr>>> = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("a free loopback port");
        let port = listener.local_addr().expect("a bound address").port();
        let router = Router::new()
            .route("/announce", get(announce))
            .with_state(peers.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            announce_url: format!("http://127.0.0.1:{port}/announce"),
            peers,
            task,
        }
    }

    pub fn announce_url(&self) -> String {
        self.announce_url.clone()
    }

    pub fn register(&self, peer: SocketAddr) {
        let mut peers = self.peers.lock().expect("the peer list");
        if !peers.contains(&peer) {
            peers.push(peer);
        }
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn announce(
    State(peers): State<Arc<Mutex<Vec<SocketAddr>>>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let announced_port = params.get("port").and_then(|port| port.parse::<u16>().ok());
    let peers: Vec<SocketAddr> = peers
        .lock()
        .expect("the peer list")
        .iter()
        .copied()
        .filter(|peer| Some(peer.port()) != announced_port)
        .collect();
    let mut compact = Vec::with_capacity(peers.len() * 6);
    for peer in peers {
        if let IpAddr::V4(ip) = peer.ip() {
            compact.extend_from_slice(&ip.octets());
            compact.extend_from_slice(&peer.port().to_be_bytes());
        }
    }
    let mut body = b"d8:intervali1e12:min intervali1e5:peers".to_vec();
    body.extend_from_slice(compact.len().to_string().as_bytes());
    body.push(b':');
    body.extend_from_slice(&compact);
    body.push(b'e');
    Response::builder()
        .header("content-type", "text/plain")
        .body(Body::from(body))
        .expect("a tracker response")
}
