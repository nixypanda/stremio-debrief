use std::num::NonZeroUsize;
use std::time::Duration;

use stremio_debrief::app::Debrief;
use stremio_debrief::config::Config;
use stremio_debrief::domain::stremio::PlayKey;
use stremio_debrief::domain::torrent::{
    FileChoice, FileIdx, InfoHash, TorrentLayout, TorrentRef, Tracker,
};
use stremio_debrief::infra::addons::Addons;
use stremio_debrief::infra::backends::native::{NativeBackend, NativeOptions};
use stremio_debrief::infra::backends::{
    AnyBackend, BackendError, BackendRef, DownloadBackend, Locator, Metadata, TorrentSource,
};
use stremio_debrief::infra::persistence::sqlite::Store;
use stremio_debrief::stdx::encoding::encode_uri_component;
use stremio_debrief::web::router;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::support::native::{Seeder, multi_torrent, single_torrent, start_backend};
use crate::support::server::{DEFAULT_TOKEN, descriptor};
use crate::support::tracker::Tracker as TestTracker;

fn torrent_ref(hash: InfoHash, tracker: Option<&str>) -> TorrentRef {
    TorrentRef {
        hash,
        choice: FileChoice::Exact(FileIdx::new(0)),
        trackers: tracker.and_then(Tracker::parse).into_iter().collect(),
        web_seeds: Vec::new(),
        private: false,
        filename_hint: None,
    }
}

async fn wait_ready<B: DownloadBackend>(backend: &B, reference: &BackendRef) -> TorrentLayout {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match backend.metadata(reference).await {
            Ok(Metadata::Ready(layout)) => return layout,
            Ok(Metadata::Pending) => {}
            Err(error) => panic!("metadata failed: {error:?}"),
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for metadata"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn status_of<B: DownloadBackend>(
    backend: &B,
    hash: InfoHash,
) -> stremio_debrief::domain::TorrentSnapshot {
    backend
        .status()
        .await
        .expect("the backend status")
        .into_iter()
        .find(|status| status.hash == hash)
        .expect("the torrent in status")
}

async fn wait_downloaded<B: DownloadBackend>(
    backend: &B,
    hash: InfoHash,
    idx: FileIdx,
    at_least: u64,
) -> u64 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let status = status_of(backend, hash).await;
        let downloaded = status
            .files
            .iter()
            .find(|file| file.key.idx == idx)
            .map(|file| file.downloaded)
            .unwrap_or(0);
        if downloaded >= at_least {
            return downloaded;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {at_least} downloaded bytes, have {downloaded}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l3_native_round_trip() {
    let tracker = TestTracker::start().await;
    let (built, payloads) = multi_torrent(
        "Show",
        vec![
            ("video.bin", 101, 512 * 1024),
            ("sub/extra.bin", 102, 256 * 1024),
        ],
        Some(&tracker.announce_url()),
    );
    let seeder = Seeder::start(&built, vec![tracker.announce_url()], None).await;
    tracker.register(seeder.addr());
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let backend = start_backend(cache.path(), state.path()).await;
    let mut reference_torrent = torrent_ref(built.hash, Some(&tracker.announce_url()));
    reference_torrent.filename_hint = Some("Show/video.bin".to_string());
    let reference = backend
        .ensure(&reference_torrent, TorrentSource::File(built.bytes.clone()))
        .await
        .unwrap();
    assert_eq!(reference.hash(), built.hash);
    let layout = wait_ready(&backend, &reference).await;
    let chosen_video = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    let chosen_extra = layout.choose(&FileChoice::Exact(FileIdx::new(1))).unwrap();
    let Locator::LocalPath(extra_path) = backend.locate(&reference, &chosen_extra).await.unwrap()
    else {
        panic!("expected a local path");
    };
    assert_eq!(
        extra_path,
        cache
            .path()
            .join(built.hash.to_string())
            .join("Show/sub/extra.bin")
    );
    backend
        .select(&reference, &[FileIdx::new(0)])
        .await
        .unwrap();
    {
        let mut head_stream = backend
            .open_stream(&reference, &chosen_video, 0)
            .await
            .unwrap()
            .expect("the native backend streams");
        let mut head = vec![0u8; 64 * 1024];
        tokio::time::timeout(Duration::from_secs(30), head_stream.read_exact(&mut head))
            .await
            .expect("the first bytes of file A arrive")
            .unwrap();
        assert_eq!(head.as_slice(), &payloads[0][..head.len()]);
    }
    let mut video_stream = backend
        .open_stream(&reference, &chosen_video, 0)
        .await
        .unwrap()
        .expect("the native backend streams");
    let mut video = Vec::new();
    video_stream.read_to_end(&mut video).await.unwrap();
    drop(video_stream);
    assert_eq!(video, payloads[0]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let status = status_of(&backend, built.hash).await;
        let video_file = status
            .files
            .iter()
            .find(|file| file.key.idx == FileIdx::new(0))
            .expect("file A in status");
        if video_file.done && video_file.selected {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for file A to finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Locator::LocalPath(video_path) = backend.locate(&reference, &chosen_video).await.unwrap()
    else {
        panic!("expected a local path");
    };
    assert_eq!(
        video_path,
        cache
            .path()
            .join(built.hash.to_string())
            .join("Show/video.bin")
    );
    assert_eq!(tokio::fs::read(&video_path).await.unwrap(), payloads[0]);
    backend.stop(&reference).await.unwrap();
    backend.remove(&reference, true).await.unwrap();
    assert!(
        !cache.path().join(built.hash.to_string()).exists(),
        "remove(true) leaves no torrent dir"
    );
    backend.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn l3_native_select_widen_narrow() {
    let tracker = TestTracker::start().await;
    let (built, payloads) = multi_torrent(
        "Show",
        vec![
            ("video.bin", 101, 512 * 1024),
            ("sub/extra.bin", 102, 256 * 1024),
        ],
        Some(&tracker.announce_url()),
    );
    let seeder = Seeder::start(&built, vec![tracker.announce_url()], None).await;
    tracker.register(seeder.addr());
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let backend = start_backend(cache.path(), state.path()).await;
    let reference = backend
        .ensure(
            &torrent_ref(built.hash, Some(&tracker.announce_url())),
            TorrentSource::File(built.bytes.clone()),
        )
        .await
        .unwrap();
    let layout = wait_ready(&backend, &reference).await;
    let chosen_video = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    backend
        .select(&reference, &[FileIdx::new(0)])
        .await
        .unwrap();
    {
        let mut head_stream = backend
            .open_stream(&reference, &chosen_video, 0)
            .await
            .unwrap()
            .expect("the native backend streams");
        let mut head = vec![0u8; 64 * 1024];
        tokio::time::timeout(Duration::from_secs(30), head_stream.read_exact(&mut head))
            .await
            .expect("the first bytes of file A arrive")
            .unwrap();
        assert_eq!(head.as_slice(), &payloads[0][..head.len()]);
    }
    backend
        .select(&reference, &[FileIdx::new(1)])
        .await
        .unwrap();
    let widened = status_of(&backend, built.hash).await;
    let widened_a = widened
        .files
        .iter()
        .find(|file| file.key.idx == FileIdx::new(0))
        .expect("file A in status")
        .selected;
    let widened_b = widened
        .files
        .iter()
        .find(|file| file.key.idx == FileIdx::new(1))
        .expect("file B in status")
        .selected;
    assert!(
        widened_a && widened_b,
        "selecting B keeps A selected (a={widened_a} b={widened_b})"
    );
    let mut video_stream = backend
        .open_stream(&reference, &chosen_video, 0)
        .await
        .unwrap()
        .expect("the native backend streams");
    let mut video = Vec::new();
    video_stream.read_to_end(&mut video).await.unwrap();
    drop(video_stream);
    assert_eq!(video, payloads[0]);
    wait_downloaded(&backend, built.hash, FileIdx::new(1), 256 * 1024).await;
    backend
        .deselect(&reference, &[FileIdx::new(1)])
        .await
        .unwrap();
    let narrowed = status_of(&backend, built.hash).await;
    let narrowed_a = narrowed
        .files
        .iter()
        .find(|file| file.key.idx == FileIdx::new(0))
        .expect("file A in status")
        .selected;
    let narrowed_b = narrowed
        .files
        .iter()
        .find(|file| file.key.idx == FileIdx::new(1))
        .expect("file B in status")
        .selected;
    assert!(
        narrowed_a && !narrowed_b,
        "deselecting B keeps A selected (a={narrowed_a} b={narrowed_b})"
    );
    let (fresh_built, _fresh_data) =
        single_torrent("fresh.bin", 103, 256 * 1024, Some(&tracker.announce_url()));
    let fresh_seeder = Seeder::start(&fresh_built, vec![tracker.announce_url()], None).await;
    tracker.register(fresh_seeder.addr());
    let fresh_ref = backend
        .ensure(
            &torrent_ref(fresh_built.hash, Some(&tracker.announce_url())),
            TorrentSource::File(fresh_built.bytes.clone()),
        )
        .await
        .unwrap();
    let _fresh_layout = wait_ready(&backend, &fresh_ref).await;
    backend
        .deselect(&fresh_ref, &[FileIdx::new(0)])
        .await
        .unwrap();
    let fresh_status = status_of(&backend, fresh_built.hash).await;
    assert_eq!(fresh_status.files.len(), 1);
    assert!(
        !fresh_status.files[0].selected,
        "deselect on a freshly added torrent leaves the file unselected"
    );
    backend.remove(&fresh_ref, true).await.unwrap();
    fresh_seeder.shutdown().await;
    backend.stop(&reference).await.unwrap();
    backend.remove(&reference, true).await.unwrap();
    assert!(
        !cache.path().join(built.hash.to_string()).exists(),
        "remove(true) leaves no torrent dir"
    );
    backend.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn l3_native_magnet_metadata() {
    let tracker = TestTracker::start().await;
    let (built, _data) =
        single_torrent("movie.bin", 201, 256 * 1024, Some(&tracker.announce_url()));
    let seeder = Seeder::start(&built, vec![tracker.announce_url()], None).await;
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let backend = start_backend(cache.path(), state.path()).await;
    let reference = backend
        .ensure(
            &torrent_ref(built.hash, Some(&tracker.announce_url())),
            TorrentSource::Magnet,
        )
        .await
        .unwrap();
    match backend.metadata(&reference).await {
        Ok(Metadata::Pending) => {}
        Ok(Metadata::Ready(_)) => {
            panic!("the magnet became ready before the seeder registered")
        }
        Err(error) => panic!("the magnet failed before the seeder registered: {error:?}"),
    }
    tracker.register(seeder.addr());
    let _layout = wait_ready(&backend, &reference).await;
    let exported = backend.export(&reference).await.unwrap();
    assert_eq!(
        stremio_debrief::domain::torrent::parse_torrent_file(&exported)
            .unwrap()
            .hash,
        built.hash
    );
    backend.remove(&reference, true).await.unwrap();
    assert!(matches!(
        backend.metadata(&reference).await,
        Err(BackendError::NotFound)
    ));

    let empty_tracker = TestTracker::start().await;
    let (orphan, _orphan_data) = single_torrent(
        "orphan.bin",
        202,
        256 * 1024,
        Some(&empty_tracker.announce_url()),
    );
    let orphan_ref = backend
        .ensure(
            &torrent_ref(orphan.hash, Some(&empty_tracker.announce_url())),
            TorrentSource::Magnet,
        )
        .await
        .unwrap();
    match backend.metadata(&orphan_ref).await {
        Ok(Metadata::Pending) => {}
        Ok(Metadata::Ready(_)) => panic!("an orphan magnet became ready"),
        Err(error) => panic!("the orphan magnet failed before removal: {error:?}"),
    }
    backend.remove(&orphan_ref, false).await.unwrap();
    assert!(matches!(
        backend.metadata(&orphan_ref).await,
        Err(BackendError::NotFound)
    ));
    backend.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn s_stream_native_seek_first_byte() {
    let tracker = TestTracker::start().await;
    let (built, data) = single_torrent(
        "movie.bin",
        301,
        64 * 1024 * 1024,
        Some(&tracker.announce_url()),
    );
    let seeder = Seeder::start(&built, vec![tracker.announce_url()], Some(1024 * 1024)).await;
    tracker.register(seeder.addr());
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let backend = start_backend(cache.path(), state.path()).await;
    let reference = backend
        .ensure(
            &torrent_ref(built.hash, Some(&tracker.announce_url())),
            TorrentSource::File(built.bytes.clone()),
        )
        .await
        .unwrap();
    let layout = wait_ready(&backend, &reference).await;
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    backend
        .select(&reference, &[FileIdx::new(0)])
        .await
        .unwrap();
    let offset = 48 * 1024 * 1024u64;
    let started = tokio::time::Instant::now();
    let mut stream = backend
        .open_stream(&reference, &chosen, offset)
        .await
        .unwrap()
        .expect("the native backend streams");
    let mut byte = [0u8; 1];
    tokio::time::timeout(Duration::from_secs(60), stream.read_exact(&mut byte))
        .await
        .expect("the first byte at 48 MiB arrives")
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(byte[0], data[offset as usize]);
    assert!(
        elapsed < Duration::from_secs(15),
        "first byte at 48 MiB took {elapsed:?}; measured about 1.5 s post-burst, and sequential at 1 MiB/s would take about 48 s"
    );
    let status = status_of(&backend, built.hash).await;
    let downloaded: u64 = status.files.iter().map(|file| file.downloaded).sum();
    assert!(
        downloaded < (data.len() as u64) / 4,
        "downloaded {downloaded} of {} before the first byte at 48 MiB; measured one 256 KiB piece",
        data.len()
    );
    drop(stream);
    backend.remove(&reference, true).await.unwrap();
    backend.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn l3_native_restart_resumes() {
    let tracker = TestTracker::start().await;
    let (built, data) = single_torrent(
        "movie.bin",
        401,
        16 * 1024 * 1024,
        Some(&tracker.announce_url()),
    );
    let seeder = Seeder::start(&built, vec![tracker.announce_url()], None).await;
    tracker.register(seeder.addr());
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let first_backend = start_backend(cache.path(), state.path()).await;
    let reference = first_backend
        .ensure(
            &torrent_ref(built.hash, Some(&tracker.announce_url())),
            TorrentSource::File(built.bytes.clone()),
        )
        .await
        .unwrap();
    let layout = wait_ready(&first_backend, &reference).await;
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
    first_backend
        .select(&reference, &[FileIdx::new(0)])
        .await
        .unwrap();
    let _downloaded_before_stop = {
        let mut stream = first_backend
            .open_stream(&reference, &chosen, 0)
            .await
            .unwrap()
            .expect("the native backend streams");
        let mut read = Vec::new();
        tokio::time::timeout(Duration::from_secs(60), stream.read_to_end(&mut read))
            .await
            .expect("the whole file arrives before shutdown")
            .unwrap();
        assert_eq!(read, data);
        drop(stream);
        wait_downloaded(
            &first_backend,
            built.hash,
            FileIdx::new(0),
            data.len() as u64,
        )
        .await
    };
    let bitv_path = state
        .path()
        .join("rqbit")
        .join(format!("{}.bitv", built.hash));
    let bitv_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let bytes = tokio::fs::read(&bitv_path).await.unwrap_or_default();
        if bytes.len() >= 8 && bytes[..8].iter().all(|byte| *byte == 0xff) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < bitv_deadline,
            "the finished bitfield is flushed to disk"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first_backend.stop(&reference).await.unwrap();
    let before_shutdown = {
        let status = status_of(&first_backend, built.hash).await;
        let downloaded = status
            .files
            .iter()
            .find(|file| file.key.idx == FileIdx::new(0))
            .map(|file| file.downloaded)
            .unwrap_or(0);
        assert!(
            downloaded >= 4 * 1024 * 1024,
            "at least 4 MiB downloaded before shutdown, have {downloaded}"
        );
        downloaded
    };
    first_backend.shutdown().await;

    let second_backend = start_backend(cache.path(), state.path()).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let restored = loop {
        let status = second_backend
            .status()
            .await
            .unwrap()
            .into_iter()
            .find(|status| status.hash == built.hash);
        if let Some(status) = status
            && status.phase != stremio_debrief::domain::TorrentPhase::Verifying
        {
            break status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the torrent after restart"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        restored.stopped,
        "the restored torrent is paused before any select"
    );
    let after_restart = restored
        .files
        .iter()
        .find(|file| file.key.idx == FileIdx::new(0))
        .map(|file| file.downloaded)
        .unwrap_or(0);
    assert!(
        after_restart >= before_shutdown && after_restart <= before_shutdown + 256 * 1024,
        "progress after restart {after_restart} is not within one piece of the pre-shutdown {before_shutdown}"
    );
    assert!(after_restart >= 4 * 1024 * 1024);
    let growth_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while tokio::time::Instant::now() < growth_deadline {
        let status = status_of(&second_backend, built.hash).await;
        let downloaded = status
            .files
            .iter()
            .find(|file| file.key.idx == FileIdx::new(0))
            .map(|file| file.downloaded)
            .unwrap_or(0);
        assert!(status.stopped, "the restored torrent stays paused");
        assert_eq!(
            downloaded, after_restart,
            "no download growth between restart and select"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let restarted_ref = BackendRef::new(built.hash);
    let restarted_layout = wait_ready(&second_backend, &restarted_ref).await;
    let restarted_chosen = restarted_layout
        .choose(&FileChoice::Exact(FileIdx::new(0)))
        .unwrap();
    second_backend
        .select(&restarted_ref, &[FileIdx::new(0)])
        .await
        .unwrap();
    let mid_offset = 8 * 1024 * 1024u64;
    let mut stream = second_backend
        .open_stream(&restarted_ref, &restarted_chosen, mid_offset)
        .await
        .unwrap()
        .expect("the native backend streams after restart");
    let mut byte = [0u8; 1];
    tokio::time::timeout(Duration::from_secs(60), stream.read_exact(&mut byte))
        .await
        .expect("a byte at 8 MiB after restart")
        .unwrap();
    assert_eq!(byte[0], data[mid_offset as usize]);
    drop(stream);
    second_backend.remove(&restarted_ref, true).await.unwrap();
    second_backend.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn l3_native_cache_dir_change_refused() {
    let state = tempfile::tempdir().unwrap();
    let cache_a = tempfile::tempdir().unwrap();
    let cache_b = tempfile::tempdir().unwrap();
    let backend = start_backend(cache_a.path(), state.path()).await;
    backend.shutdown().await;
    let refused_options = NativeOptions {
        listen: "127.0.0.1:0".parse().expect("a loopback address"),
        dht: false,
        upnp: false,
        max_streams: NonZeroUsize::new(4).expect("a nonzero stream count"),
        state_dir: state.path().to_path_buf(),
        cache_dir: cache_b.path().to_path_buf(),
    };
    match NativeBackend::start(refused_options).await {
        Err(BackendError::Unavailable(message)) => {
            assert!(
                message.contains("cacheDir"),
                "the refusal names cacheDir: {message}"
            );
        }
        Err(error) => panic!("expected an Unavailable refusal, got {error:?}"),
        Ok(_) => panic!("a changed cacheDir must be refused"),
    }
    let restarted = start_backend(cache_a.path(), state.path()).await;
    restarted.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn l3_native_play_through_service() {
    let tracker = TestTracker::start().await;
    let (built, data) = single_torrent("movie.mp4", 501, 512 * 1024, Some(&tracker.announce_url()));
    let seeder = Seeder::start(&built, vec![tracker.announce_url()], None).await;
    tracker.register(seeder.addr());
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let torrent_dir = state.path().join("torrents");
    tokio::fs::create_dir_all(&torrent_dir).await.unwrap();
    tokio::fs::write(
        torrent_dir.join(format!("{}.torrent", built.hash)),
        &built.bytes,
    )
    .await
    .unwrap();
    let raw = serde_json::json!({
        "host": "127.0.0.1",
        "port": port,
        "baseUrl": base_url,
        "token": DEFAULT_TOKEN,
        "cacheDir": cache.path(),
        "stateDir": state.path(),
        "maxCacheBytes": 64 * 1024 * 1024,
        "minFreeBytes": 0,
        "prefetchEpisodes": 0,
        "metadataSource": serde_json::Value::Null,
        "sources": Vec::<serde_json::Value>::new(),
        "metadataTimeoutMs": 30_000,
        "idleReleaseMs": 60_000,
        "maintenanceIntervalMs": 50,
        "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:1" }
    });
    let parsed = Config::from_json(&raw.to_string()).expect("the test config is valid");
    let store = Store::open(&state.path().join("state.db"))
        .await
        .expect("a temp store");
    let addons = Addons::new(
        state.path().to_path_buf(),
        parsed.sources().to_vec(),
        parsed.metadata_source().cloned(),
    );
    let native = start_backend(cache.path(), state.path()).await;
    let backend = AnyBackend::Native(native);
    let debrief = std::sync::Arc::new(
        Debrief::start(parsed, store, addons, backend)
            .await
            .expect("the service starts over the native backend"),
    );
    let (stop, stopped) = oneshot::channel::<()>();
    let mut stop = Some(stop);
    let http_debrief = debrief.clone();
    let serve = tokio::spawn(async move {
        let _ = axum::serve(listener, router(http_debrief))
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await;
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut play = descriptor(
        built.hash,
        FileChoice::Exact(FileIdx::new(0)),
        "movie",
        "tt0100050",
    );
    play.torrent.trackers = vec![Tracker::parse(&tracker.announce_url()).unwrap()];
    play.torrent.filename_hint = Some("movie.mp4".to_string());
    let key = PlayKey::new(DEFAULT_TOKEN.as_bytes().to_vec());
    let url = format!(
        "{base_url}/{DEFAULT_TOKEN}/play/{}/{}",
        play.encode(&key),
        encode_uri_component("movie.mp4")
    );
    let ranged = client
        .get(url.as_str())
        .header("Range", "bytes=1000-1999")
        .send()
        .await
        .unwrap();
    assert_eq!(ranged.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.bytes().await.unwrap().as_ref(), &data[1000..2000]);
    let full = client.get(url.as_str()).send().await.unwrap();
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    assert_eq!(full.bytes().await.unwrap().as_ref(), data.as_slice());
    debrief.shutdown().await;
    debrief.backend().shutdown().await;
    if let Some(stop) = stop.take() {
        let _ = stop.send(());
    }
    if tokio::time::timeout(Duration::from_secs(10), serve)
        .await
        .is_err()
    {
        panic!("the test server did not stop");
    }
    seeder.shutdown().await;
}
