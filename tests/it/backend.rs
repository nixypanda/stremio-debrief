use std::str::FromStr;

use sha1::{Digest, Sha1};
use stremio_debrief::backend::{
    BackendError, DownloadBackend, Locator, Metadata, TorrentPhase, TorrentSource,
};
use stremio_debrief::core::torrent::{Availability, FileChoice, FileIdx, InfoHash, TorrentRef};

use super::support::fake_backend::{FakeBackend, FakeMethod, SeedTorrent};

fn torrent_ref(hash: InfoHash) -> TorrentRef {
    TorrentRef {
        hash,
        choice: FileChoice::LargestVideo,
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
        filename_hint: None,
    }
}

fn bencode_str(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(value.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(value);
}

fn bencode_int(out: &mut Vec<u8>, value: u64) {
    out.push(b'i');
    out.extend_from_slice(value.to_string().as_bytes());
    out.push(b'e');
}

fn torrent_bytes(name: &str, piece_len: u64, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut content = Vec::new();
    for (_, bytes) in files {
        content.extend_from_slice(bytes);
    }
    let mut pieces = Vec::new();
    for chunk in content.chunks(piece_len as usize) {
        pieces.extend_from_slice(Sha1::digest(chunk).as_slice());
    }
    let mut info = Vec::new();
    info.push(b'd');
    bencode_str(&mut info, b"files");
    info.push(b'l');
    for (path, bytes) in files {
        info.push(b'd');
        bencode_str(&mut info, b"length");
        bencode_int(&mut info, bytes.len() as u64);
        bencode_str(&mut info, b"path");
        info.push(b'l');
        for component in path.split('/') {
            bencode_str(&mut info, component.as_bytes());
        }
        info.push(b'e');
        info.push(b'e');
    }
    info.push(b'e');
    bencode_str(&mut info, b"name");
    bencode_str(&mut info, name.as_bytes());
    bencode_str(&mut info, b"piece length");
    bencode_int(&mut info, piece_len);
    bencode_str(&mut info, b"pieces");
    bencode_str(&mut info, &pieces);
    info.push(b'e');
    let mut out = Vec::new();
    out.push(b'd');
    bencode_str(&mut out, b"info");
    out.extend_from_slice(&info);
    out.push(b'e');
    out
}

fn two_file_seed() -> (Vec<u8>, SeedTorrent) {
    let torrent = torrent_bytes(
        "pack",
        4,
        &[("video.mp4", b"ABCDEFGH"), ("note.txt", b"WXYZ")],
    );
    let seed = SeedTorrent {
        torrent: torrent.clone(),
        files: vec![
            ("pack/video.mp4".to_string(), b"ABCDEFGH".to_vec()),
            ("pack/note.txt".to_string(), b"WXYZ".to_vec()),
        ],
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    };
    (torrent, seed)
}

#[tokio::test]
async fn fake_backend_piece_arrival_table() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new(dir.path());
    let (torrent, seed) = two_file_seed();
    let hash = backend.seed(seed);

    let r = backend
        .ensure(&torrent_ref(hash), TorrentSource::Magnet)
        .await
        .unwrap();
    assert_eq!(r.as_str(), hash.to_string());

    let layout = match backend.metadata(&r).await.unwrap() {
        Metadata::Ready(layout) => layout,
        Metadata::Pending => panic!("a seeded torrent has metadata"),
    };
    let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(1))).unwrap();
    backend.select(&r, &[FileIdx::new(1)]).await.unwrap();
    assert_eq!(backend.selected(hash), vec![FileIdx::new(1)]);

    let readable = |availability: Availability| match availability {
        Availability::Pieces(map) => map.readable_from(0, chosen.len().get() - 1),
        Availability::Complete => chosen.len().get(),
        Availability::Opaque { done } => u64::from(done) * chosen.len().get(),
    };

    let gate = backend.gate_pieces(hash);
    assert_eq!(
        readable(backend.availability(&r, &chosen).await.unwrap()),
        0
    );
    backend.release_bytes(hash, FileIdx::new(1), 2);
    assert_eq!(
        readable(backend.availability(&r, &chosen).await.unwrap()),
        0
    );
    backend.incomplete_ext(hash, true);
    let torrent_dir = dir.path().join(hash.to_string()).join("pack");
    assert!(torrent_dir.join("note.txt.!qB").exists());
    assert!(!torrent_dir.join("note.txt").exists());
    backend.release_bytes(hash, FileIdx::new(1), 2);
    assert_eq!(
        readable(backend.availability(&r, &chosen).await.unwrap()),
        4
    );
    assert_eq!(
        std::fs::read(torrent_dir.join("note.txt")).unwrap(),
        b"WXYZ"
    );
    assert!(!torrent_dir.join("note.txt.!qB").exists());
    assert_eq!(backend.have_pieces(hash), 1);

    backend.complete_file(hash, FileIdx::new(1));
    assert!(matches!(
        backend.availability(&r, &chosen).await.unwrap(),
        Availability::Complete
    ));
    let status = backend.status_of(hash).unwrap();
    assert!(status.files[1].done);
    assert!(status.files[1].selected);
    assert_eq!(status.files[1].downloaded, 4);
    assert!(!status.files[0].selected);
    assert_eq!(status.files[0].downloaded, 0);
    assert!(!status.files[0].done);

    match backend.locate(&r, &chosen).await.unwrap() {
        Locator::LocalPath(path) => assert_eq!(
            path,
            dir.path().join(hash.to_string()).join("pack/note.txt")
        ),
        other => panic!("unexpected locator: {other:?}"),
    }

    let files = backend.files_on_disk();
    assert_eq!(
        files,
        vec![(dir.path().join(hash.to_string()).join("pack/note.txt"), 4)]
    );

    assert_eq!(backend.export(&r).await.unwrap(), torrent);
    assert_eq!(backend.exported(), vec![hash]);
    gate.release();
}

#[tokio::test]
async fn fake_backend_scripting_table() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new(dir.path());
    let torrent = torrent_bytes("movie", 4, &[("movie.mp4", b"ABCDEFGH")]);
    let hash = backend.seed(SeedTorrent {
        torrent,
        files: vec![("movie/movie.mp4".to_string(), b"ABCDEFGH".to_vec())],
        trackers: Vec::new(),
        web_seeds: Vec::new(),
        private: false,
    });
    let r = backend
        .ensure(&torrent_ref(hash), TorrentSource::Magnet)
        .await
        .unwrap();

    backend.set_metadata_pending(hash, true);
    assert!(matches!(
        backend.metadata(&r).await.unwrap(),
        Metadata::Pending
    ));
    backend.release_metadata(hash);
    assert!(matches!(
        backend.metadata(&r).await.unwrap(),
        Metadata::Ready(_)
    ));

    let magnet = InfoHash::from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let mr = backend
        .ensure(&torrent_ref(magnet), TorrentSource::Magnet)
        .await
        .unwrap();
    assert!(matches!(
        backend.metadata(&mr).await.unwrap(),
        Metadata::Pending
    ));

    backend.fail_next(
        FakeMethod::Ensure,
        BackendError::Unavailable("boom".to_string()),
    );
    assert!(
        backend
            .ensure(&torrent_ref(hash), TorrentSource::Magnet)
            .await
            .is_err()
    );
    assert!(
        backend
            .ensure(&torrent_ref(hash), TorrentSource::Magnet)
            .await
            .is_ok()
    );

    let foreign = InfoHash::from_str("ffffffffffffffffffffffffffffffffffffffff").unwrap();
    backend.insert_foreign(foreign);
    assert!(matches!(
        backend
            .ensure(&torrent_ref(foreign), TorrentSource::Magnet)
            .await,
        Err(BackendError::ForeignTorrent)
    ));

    backend.select(&r, &[FileIdx::new(0)]).await.unwrap();
    assert_eq!(backend.selected(hash), vec![FileIdx::new(0)]);
    backend.deselect(&r, &[FileIdx::new(0)]).await.unwrap();
    assert!(backend.selected(hash).is_empty());
    assert_eq!(backend.deselect_calls(hash), vec![vec![FileIdx::new(0)]]);

    backend.set_file_progress(hash, FileIdx::new(0), 3, false);
    let status = backend.status_of(hash).unwrap();
    assert_eq!(status.files[0].downloaded, 3);
    assert!(!status.files[0].done);

    backend.set_checking(hash, true);
    assert_eq!(
        backend.status_of(hash).unwrap().phase,
        TorrentPhase::Verifying
    );
    backend.set_checking(hash, false);
    assert_eq!(backend.status_of(hash).unwrap().phase, TorrentPhase::Ready);

    backend.stop(&r).await.unwrap();
    assert!(backend.status_of(hash).unwrap().stopped);
    assert_eq!(backend.stop_calls(hash), 1);

    backend.remove(&r, true).await.unwrap();
    assert_eq!(backend.removed(), vec![(hash, true)]);
    assert!(backend.status_of(hash).is_none());

    backend.fail_all(Some(BackendError::Unavailable("down".to_string())));
    assert!(backend.status().await.is_err());
    backend.fail_all(None);
    assert!(backend.status().await.is_ok());
}
