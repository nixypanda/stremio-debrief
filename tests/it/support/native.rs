use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, Session, SessionOptions,
};
use stremio_debrief::domain::torrent::{FileIdx, parse_torrent_file};
use stremio_debrief::infra::backends::native::{NativeBackend, NativeOptions};
use tempfile::TempDir;

use super::server::free_port;
use super::torrent_builder::{BuiltTorrent, TorrentBuilder, content};

pub fn single_torrent(
    name: &str,
    seed: u64,
    len: usize,
    announce: Option<&str>,
) -> (BuiltTorrent, Vec<u8>) {
    let data = content(seed, len);
    let mut builder = TorrentBuilder::new(name)
        .piece_len(256 * 1024)
        .single(data.clone());
    if let Some(announce) = announce {
        builder = builder.announce(announce);
    }
    (builder.build(), data)
}

pub fn multi_torrent(
    root: &str,
    files: Vec<(&str, u64, usize)>,
    announce: Option<&str>,
) -> (BuiltTorrent, Vec<Vec<u8>>) {
    let mut builder = TorrentBuilder::new(root).piece_len(256 * 1024);
    let mut payloads = Vec::new();
    for (path, seed, len) in files {
        let data = content(seed, len);
        builder = builder.file(&format!("{root}/{path}"), data.clone());
        payloads.push(data);
    }
    if let Some(announce) = announce {
        builder = builder.announce(announce);
    }
    (builder.build(), payloads)
}

pub async fn start_backend(cache_dir: &Path, state_dir: &Path) -> NativeBackend {
    NativeBackend::start(NativeOptions {
        listen: "127.0.0.1:0".parse().expect("a loopback address"),
        dht: false,
        upnp: false,
        max_streams: NonZeroUsize::new(4).expect("a nonzero stream count"),
        state_dir: state_dir.to_path_buf(),
        cache_dir: cache_dir.to_path_buf(),
    })
    .await
    .expect("the native backend starts")
}

pub struct Seeder {
    session: Arc<Session>,
    addr: SocketAddr,
    _dir: TempDir,
}

impl Seeder {
    pub async fn start(
        built: &BuiltTorrent,
        trackers: Vec<String>,
        upload_bps: Option<u32>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("a temp seeder dir");
        for (path, bytes) in &built.files {
            let target = dir.path().join(path);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .expect("a writable seeder dir");
            }
            tokio::fs::write(&target, bytes)
                .await
                .expect("seed data written");
        }
        let meta = parse_torrent_file(&built.bytes).expect("the built torrent parses");
        let first = meta
            .layout
            .file(FileIdx::new(0))
            .expect("at least one file");
        let mut components = first.path.as_path().components();
        let root = components.next().expect("a first component");
        let output_folder = if components.next().is_some() {
            dir.path().join(root.as_os_str())
        } else {
            dir.path().to_path_buf()
        };
        let output_folder = output_folder
            .to_str()
            .expect("a utf-8 seeder dir")
            .to_string();
        let port = free_port();
        let session = Session::new_with_opts(
            dir.path().to_path_buf(),
            SessionOptions {
                dht: None,
                disable_local_service_discovery: true,
                listen: Some(ListenerOptions {
                    listen_addr: SocketAddr::from(([127, 0, 0, 1], port)),
                    enable_upnp_port_forwarding: false,
                    announce_port: Some(port),
                    ..Default::default()
                }),
                ratelimits: LimitsConfig {
                    upload_bps: upload_bps.and_then(NonZeroU32::new),
                    download_bps: None,
                },
                ..Default::default()
            },
        )
        .await
        .expect("the seeder session starts");
        let addr = session
            .listen_addr()
            .expect("the seeder listens on loopback");
        let response = session
            .add_torrent(
                AddTorrent::from_bytes(built.bytes.clone()),
                Some(AddTorrentOptions {
                    overwrite: true,
                    output_folder: Some(output_folder),
                    trackers: Some(trackers),
                    ..Default::default()
                }),
            )
            .await
            .expect("the seeder adds its torrent");
        let handle = match response {
            AddTorrentResponse::Added(_, handle) => handle,
            AddTorrentResponse::AlreadyManaged(_, handle) => handle,
            AddTorrentResponse::ListOnly(_) => panic!("a seeder add is not list only"),
        };
        tokio::time::timeout(Duration::from_secs(60), handle.wait_until_completed())
            .await
            .expect("the seeder finishes initializing")
            .expect("the seeder torrent completes");
        Self {
            session,
            addr,
            _dir: dir,
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub async fn shutdown(&self) {
        self.session.stop().await;
    }
}
