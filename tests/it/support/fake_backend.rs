#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stremio_debrief::backend::{
    BackendError, BackendFileStatus, BackendRef, BackendTorrentStatus, Capabilities,
    DownloadBackend, Locator, Metadata, TorrentPhase, TorrentSource,
};
use stremio_debrief::core::torrent::{
    Availability, ChosenFile, FileChoice, FileIdx, FileKey, InfoHash, PieceMap, RangeRequest,
    RelPath, TorrentLayout, TorrentRef,
};
use tokio::sync::watch;

#[derive(Clone)]
pub struct Gate {
    tx: watch::Sender<bool>,
}

impl Gate {
    pub fn closed() -> Self {
        let (tx, _) = watch::channel(false);
        Self { tx }
    }

    pub fn open() -> Self {
        let (tx, _) = watch::channel(true);
        Self { tx }
    }

    pub fn release(&self) {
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

#[derive(Clone)]
pub struct SeedTorrent {
    pub torrent: Vec<u8>,
    pub files: Vec<(String, Vec<u8>)>,
    pub trackers: Vec<String>,
    pub web_seeds: Vec<String>,
    pub private: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeMethod {
    Ensure,
    Metadata,
    Export,
    Select,
    Deselect,
    Availability,
    Locate,
    Status,
    Stop,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub method: FakeMethod,
    pub hash: Option<InfoHash>,
}

struct Torrent {
    hash: InfoHash,
    torrent: Option<Vec<u8>>,
    layout: Option<TorrentLayout>,
    content: Vec<Option<Vec<u8>>>,
    metadata_open: bool,
    never_metadata: bool,
    metadata_polls: u32,
    selected: Vec<FileIdx>,
    selected_set: HashSet<FileIdx>,
    select_history: Vec<Vec<FileIdx>>,
    deselect_history: Vec<Vec<FileIdx>>,
    released: HashMap<FileIdx, u64>,
    written: HashMap<FileIdx, u64>,
    completed: HashSet<FileIdx>,
    progress: HashMap<FileIdx, (u64, bool)>,
    stopped: bool,
    checking: bool,
    opaque: Option<bool>,
    incomplete_ext: bool,
    peers: u32,
    speed: u64,
}

impl Torrent {
    fn new(
        hash: InfoHash,
        layout: Option<TorrentLayout>,
        torrent: Option<Vec<u8>>,
        metadata_open: bool,
    ) -> Self {
        let content = match &layout {
            Some(layout) => {
                let mut files = Vec::new();
                let mut index = 0u32;
                while layout.file(FileIdx::new(index)).is_some() {
                    files.push(None);
                    index += 1;
                }
                files
            }
            None => Vec::new(),
        };
        Self {
            hash,
            torrent,
            layout,
            content,
            metadata_open,
            never_metadata: false,
            metadata_polls: 0,
            selected: Vec::new(),
            selected_set: HashSet::new(),
            select_history: Vec::new(),
            deselect_history: Vec::new(),
            released: HashMap::new(),
            written: HashMap::new(),
            completed: HashSet::new(),
            progress: HashMap::new(),
            stopped: false,
            checking: false,
            opaque: None,
            incomplete_ext: false,
            peers: 0,
            speed: 0,
        }
    }

    fn file_len(&self, idx: FileIdx) -> Option<u64> {
        self.layout.as_ref()?.file(idx).map(|span| span.len)
    }

    fn is_done(&self, idx: FileIdx) -> bool {
        if self.completed.contains(&idx) {
            return true;
        }
        match self.file_len(idx) {
            Some(len) => self.released.get(&idx).copied().unwrap_or(0) >= len,
            None => false,
        }
    }

    fn downloaded(&self, idx: FileIdx) -> u64 {
        if let Some((downloaded, _)) = self.progress.get(&idx) {
            return *downloaded;
        }
        if let Some(len) = self.file_len(idx)
            && self.completed.contains(&idx)
        {
            return len;
        }
        self.released.get(&idx).copied().unwrap_or(0)
    }

    fn phase(&self) -> TorrentPhase {
        if self.checking {
            TorrentPhase::Verifying
        } else if self.layout.is_some() {
            TorrentPhase::Ready
        } else {
            TorrentPhase::Metadata
        }
    }

    fn status(&self) -> BackendTorrentStatus {
        let mut files = Vec::new();
        if let Some(layout) = &self.layout {
            let mut index = 0u32;
            while layout.file(FileIdx::new(index)).is_some() {
                let idx = FileIdx::new(index);
                let (downloaded, done) = match self.progress.get(&idx) {
                    Some((downloaded, done)) => (*downloaded, *done),
                    None => (self.downloaded(idx), self.is_done(idx)),
                };
                files.push(BackendFileStatus {
                    key: FileKey {
                        hash: self.hash,
                        idx,
                    },
                    done,
                    selected: self.selected_set.contains(&idx),
                    downloaded,
                });
                index += 1;
            }
        }
        BackendTorrentStatus {
            hash: self.hash,
            peers: self.peers,
            speed: self.speed,
            stopped: self.stopped,
            phase: self.phase(),
            files,
        }
    }

    fn write_prefix(&mut self, root: &Path, idx: FileIdx, target: u64) {
        let Some(layout) = &self.layout else {
            return;
        };
        let Some(span) = layout.file(idx) else {
            return;
        };
        let relative = span.path.clone();
        let len = span.len;
        let target = target.min(len);
        let written = self.written.get(&idx).copied().unwrap_or(0);
        if target <= written {
            return;
        }
        let final_path = root.join(self.hash.to_string()).join(relative.as_path());
        let in_progress = self.incomplete_ext && written < len;
        let path = if in_progress {
            incomplete_path(&final_path)
        } else {
            final_path.clone()
        };
        let start = usize::try_from(written).expect("file offset fits usize");
        let end = usize::try_from(target).expect("file offset fits usize");
        let bytes: Vec<u8> = match self
            .content
            .get(idx.get() as usize)
            .and_then(|c| c.as_ref())
        {
            Some(content) => content[start..end].to_vec(),
            None => vec![0; end - start],
        };
        write_at(root, &path, &bytes).expect("fake backend write");
        self.written.insert(idx, target);
        if self.incomplete_ext && target >= len && path != final_path {
            std::fs::rename(&path, &final_path).expect("fake backend rename");
        }
    }

    fn release_to(&mut self, root: &Path, idx: FileIdx, target: u64) {
        self.write_prefix(root, idx, target);
        self.released.insert(idx, target);
    }

    fn next_piece_end(&self, idx: FileIdx) -> Option<u64> {
        let layout = self.layout.as_ref()?;
        let chosen = layout.choose(&FileChoice::Exact(idx)).ok()?;
        let released = self.released.get(&idx).copied().unwrap_or(0);
        piece_ends(&chosen)
            .into_iter()
            .find(|(_, end)| released <= *end)
            .map(|(_, end)| end + 1)
    }
}

fn incomplete_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".!qB");
    path.with_file_name(name)
}

fn write_at(root: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.file_type().is_file()
    {
        if meta.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let root = std::fs::canonicalize(root)?;
        let parent = std::fs::canonicalize(parent)?;
        if !parent.starts_with(&root) {
            return Err(std::io::Error::other("path escapes the cache directory"));
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(bytes)
}

fn local_piece(f: &ChosenFile, local: u64) -> u32 {
    let header = format!("bytes={local}-{local}");
    let request = RangeRequest::parse(Some(&header), f.len()).expect("local range is valid");
    let range = match request {
        RangeRequest::Whole(range) | RangeRequest::Partial(range) => range,
    };
    *f.pieces.pieces_for(range).start()
}

fn piece_ends(f: &ChosenFile) -> Vec<(u32, u64)> {
    let len = f.len().get();
    let mut ends = Vec::new();
    let mut start = 0u64;
    while start < len {
        let piece = local_piece(f, start);
        let (mut low, mut high) = (start, len - 1);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if local_piece(f, mid) == piece {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        ends.push((piece, low));
        start = low + 1;
    }
    ends
}

#[derive(Default)]
struct Holds {
    ensure: HashMap<InfoHash, Gate>,
    select: HashMap<InfoHash, Gate>,
    availability: HashMap<InfoHash, Gate>,
    stop: HashMap<InfoHash, Gate>,
    remove: HashMap<InfoHash, Gate>,
}

#[derive(Default)]
struct HashFailures {
    ensure: HashMap<InfoHash, BackendError>,
    availability: HashMap<InfoHash, BackendError>,
    locate: HashMap<InfoHash, BackendError>,
}

struct Inner {
    cache_dir: PathBuf,
    capabilities: Mutex<Capabilities>,
    auto_complete: AtomicBool,
    torrents: Mutex<HashMap<InfoHash, Torrent>>,
    foreign: Mutex<HashSet<InfoHash>>,
    calls: Mutex<Vec<Call>>,
    ensures: Mutex<Vec<TorrentRef>>,
    removed: Mutex<Vec<(InfoHash, bool)>>,
    exported: Mutex<Vec<InfoHash>>,
    next_failures: Mutex<Vec<(FakeMethod, BackendError)>>,
    all_failure: Mutex<Option<BackendError>>,
    hash_failures: Mutex<HashFailures>,
    holds: Mutex<Holds>,
    piece_gates: Mutex<HashMap<InfoHash, Gate>>,
    stop_latency: Mutex<Option<Gate>>,
    remove_latency: Mutex<Option<Gate>>,
}

impl Inner {
    fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            capabilities: Mutex::new(Capabilities {
                piece_map: true,
                local_files: true,
                sequential: true,
            }),
            auto_complete: AtomicBool::new(false),
            torrents: Mutex::new(HashMap::new()),
            foreign: Mutex::new(HashSet::new()),
            calls: Mutex::new(Vec::new()),
            ensures: Mutex::new(Vec::new()),
            removed: Mutex::new(Vec::new()),
            exported: Mutex::new(Vec::new()),
            next_failures: Mutex::new(Vec::new()),
            all_failure: Mutex::new(None),
            hash_failures: Mutex::new(HashFailures::default()),
            holds: Mutex::new(Holds::default()),
            piece_gates: Mutex::new(HashMap::new()),
            stop_latency: Mutex::new(None),
            remove_latency: Mutex::new(None),
        }
    }
}

#[derive(Clone)]
pub struct FakeBackend {
    inner: Arc<Inner>,
}

#[derive(Clone)]
pub struct FakeHandle {
    inner: Arc<Inner>,
}

impl FakeBackend {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Inner::new(cache_dir.into())),
        }
    }

    pub fn handle(&self) -> FakeHandle {
        FakeHandle {
            inner: self.inner.clone(),
        }
    }

    pub fn capabilities(self, capabilities: Capabilities) -> Self {
        *self.inner.capabilities.lock().unwrap() = capabilities;
        self
    }

    pub fn auto_complete(self, enabled: bool) -> Self {
        self.inner.auto_complete.store(enabled, Ordering::SeqCst);
        self
    }

    fn record(&self, method: FakeMethod, hash: Option<InfoHash>) {
        self.inner.calls.lock().unwrap().push(Call { method, hash });
    }

    fn take_failure(&self, method: FakeMethod) -> Option<BackendError> {
        if let Some(error) = self.inner.all_failure.lock().unwrap().clone() {
            return Some(error);
        }
        let mut failures = self.inner.next_failures.lock().unwrap();
        let index = failures.iter().position(|(m, _)| *m == method)?;
        Some(failures.remove(index).1)
    }

    async fn do_ensure(
        &self,
        t: &TorrentRef,
        src: TorrentSource,
    ) -> Result<BackendRef, BackendError> {
        self.record(FakeMethod::Ensure, Some(t.hash));
        self.inner.ensures.lock().unwrap().push(t.clone());
        if let Some(error) = self.take_failure(FakeMethod::Ensure) {
            return Err(error);
        }
        if self.inner.foreign.lock().unwrap().contains(&t.hash) {
            return Err(BackendError::ForeignTorrent);
        }
        if let Some(error) = self
            .inner
            .hash_failures
            .lock()
            .unwrap()
            .ensure
            .remove(&t.hash)
        {
            return Err(error);
        }
        let gate = self
            .inner
            .holds
            .lock()
            .unwrap()
            .ensure
            .get(&t.hash)
            .cloned();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        let mut torrents = self.inner.torrents.lock().unwrap();
        if torrents.contains_key(&t.hash) {
            return Ok(backend_ref(t.hash));
        }
        let (layout, torrent) = match &src {
            TorrentSource::File(bytes) => {
                match stremio_debrief::core::torrent::parse_torrent_file(bytes) {
                    Ok(meta) => (Some(meta.layout), Some(bytes.clone())),
                    Err(_) => {
                        return Err(BackendError::Unavailable(
                            "invalid torrent file".to_string(),
                        ));
                    }
                }
            }
            TorrentSource::Magnet => (None, None),
        };
        let metadata_open = layout.is_some();
        let mut entry = Torrent::new(t.hash, layout, torrent, metadata_open);
        entry.stopped = true;
        torrents.insert(t.hash, entry);
        Ok(backend_ref(t.hash))
    }

    fn do_metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Metadata, hash);
        if let Some(error) = self.take_failure(FakeMethod::Metadata) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let mut torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get_mut(&hash).ok_or(BackendError::NotFound)?;
        torrent.metadata_polls += 1;
        if torrent.metadata_open
            && let Some(layout) = &torrent.layout
        {
            return Ok(Metadata::Ready(layout.clone()));
        }
        Ok(Metadata::Pending)
    }

    fn do_export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Export, hash);
        if let Some(error) = self.take_failure(FakeMethod::Export) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get(&hash).ok_or(BackendError::NotFound)?;
        let bytes = torrent
            .torrent
            .clone()
            .ok_or_else(|| BackendError::Unavailable("no .torrent bytes".to_string()))?;
        self.inner.exported.lock().unwrap().push(hash);
        Ok(bytes)
    }

    async fn do_select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Select, hash);
        if let Some(error) = self.take_failure(FakeMethod::Select) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let gate = self.inner.holds.lock().unwrap().select.get(&hash).cloned();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        let root = self.inner.cache_dir.clone();
        let auto = self.inner.auto_complete.load(Ordering::SeqCst);
        let mut torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get_mut(&hash).ok_or(BackendError::NotFound)?;
        torrent.select_history.push(files.to_vec());
        for idx in files {
            if torrent
                .layout
                .as_ref()
                .is_some_and(|layout| layout.file(*idx).is_some())
                && torrent.selected_set.insert(*idx)
            {
                torrent.selected.push(*idx);
            }
        }
        torrent.stopped = false;
        if auto {
            for idx in files {
                if let Some(len) = torrent.file_len(*idx) {
                    torrent.release_to(&root, *idx, len);
                }
            }
        }
        Ok(())
    }

    fn do_deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Deselect, hash);
        if let Some(error) = self.take_failure(FakeMethod::Deselect) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let mut torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get_mut(&hash).ok_or(BackendError::NotFound)?;
        torrent.deselect_history.push(files.to_vec());
        for idx in files {
            torrent.selected_set.remove(idx);
            torrent.selected.retain(|selected| selected != idx);
        }
        Ok(())
    }

    async fn do_availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Availability, hash);
        if let Some(error) = self.take_failure(FakeMethod::Availability) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let gate = self
            .inner
            .holds
            .lock()
            .unwrap()
            .availability
            .get(&hash)
            .cloned();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        if let Some(error) = self
            .inner
            .hash_failures
            .lock()
            .unwrap()
            .availability
            .remove(&hash)
        {
            return Err(error);
        }
        let piece_map = self.inner.capabilities.lock().unwrap().piece_map;
        let torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get(&hash).ok_or(BackendError::NotFound)?;
        let len = f.len().get();
        let released = torrent.released.get(&f.idx).copied().unwrap_or(0);
        let done = torrent.completed.contains(&f.idx) || released >= len;
        if let Some(done) = torrent.opaque {
            return Ok(Availability::Opaque { done });
        }
        if !piece_map {
            return Ok(Availability::Opaque { done });
        }
        if done {
            return Ok(Availability::Complete);
        }
        let ends = piece_ends(f);
        let size = ends
            .last()
            .map(|(piece, _)| *piece as usize + 1)
            .unwrap_or(0);
        let mut have = vec![false; size];
        for (piece, end) in ends {
            have[piece as usize] = released > end;
        }
        let map = PieceMap::new(f.pieces, have).expect("piece map covers the chosen file");
        Ok(Availability::Pieces(map))
    }

    fn do_locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Locate, hash);
        if let Some(error) = self.take_failure(FakeMethod::Locate) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        if let Some(error) = self
            .inner
            .hash_failures
            .lock()
            .unwrap()
            .locate
            .remove(&hash)
        {
            return Err(error);
        }
        let torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get(&hash).ok_or(BackendError::NotFound)?;
        let path = self
            .inner
            .cache_dir
            .join(hash.to_string())
            .join(f.path.as_path());
        let path = if torrent.incomplete_ext && !torrent.is_done(f.idx) {
            incomplete_path(&path)
        } else {
            path
        };
        Ok(Locator::LocalPath(path))
    }

    fn statuses(&self) -> Vec<BackendTorrentStatus> {
        let foreign = self.inner.foreign.lock().unwrap().clone();
        let torrents = self.inner.torrents.lock().unwrap();
        let mut out: Vec<BackendTorrentStatus> = torrents
            .values()
            .filter(|torrent| !foreign.contains(&torrent.hash))
            .map(Torrent::status)
            .collect();
        out.sort_by_key(|status| status.hash);
        out
    }

    async fn do_status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        self.record(FakeMethod::Status, None);
        if let Some(error) = self.take_failure(FakeMethod::Status) {
            return Err(error);
        }
        Ok(self.statuses())
    }

    async fn do_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Stop, hash);
        if let Some(error) = self.take_failure(FakeMethod::Stop) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let gate = self.inner.holds.lock().unwrap().stop.get(&hash).cloned();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        let latency = self.inner.stop_latency.lock().unwrap().clone();
        if let Some(gate) = latency {
            gate.wait().await;
        }
        let mut torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents.get_mut(&hash).ok_or(BackendError::NotFound)?;
        torrent.stopped = true;
        Ok(())
    }

    async fn do_remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        let hash = parse_ref(r);
        self.record(FakeMethod::Remove, hash);
        if let Some(error) = self.take_failure(FakeMethod::Remove) {
            return Err(error);
        }
        let hash = hash.ok_or(BackendError::NotFound)?;
        let gate = self.inner.holds.lock().unwrap().remove.get(&hash).cloned();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        let latency = self.inner.remove_latency.lock().unwrap().clone();
        if let Some(gate) = latency {
            gate.wait().await;
        }
        let mut torrents = self.inner.torrents.lock().unwrap();
        torrents.remove(&hash).ok_or(BackendError::NotFound)?;
        drop(torrents);
        if delete_data {
            let _ = std::fs::remove_dir_all(self.inner.cache_dir.join(hash.to_string()));
        }
        self.inner.removed.lock().unwrap().push((hash, delete_data));
        Ok(())
    }
}

fn backend_ref(hash: InfoHash) -> BackendRef {
    BackendRef::new(hash)
}

fn parse_ref(r: &BackendRef) -> Option<InfoHash> {
    Some(r.hash())
}

impl FakeHandle {
    pub fn seed(&self, seed: SeedTorrent) -> InfoHash {
        let meta = stremio_debrief::core::torrent::parse_torrent_file(&seed.torrent)
            .expect("seed torrent parses");
        let file_count = (0u32..)
            .take_while(|index| meta.layout.file(FileIdx::new(*index)).is_some())
            .count();
        let mut content: Vec<Option<Vec<u8>>> = vec![None; file_count];
        for (raw_path, bytes) in seed.files {
            let path = RelPath::parse(&raw_path).expect("seed path parses");
            let index = (0..file_count)
                .find(|index| {
                    meta.layout
                        .file(FileIdx::new(*index as u32))
                        .is_some_and(|span| span.path == path)
                })
                .expect("seed file path matches the torrent layout");
            let span = meta.layout.file(FileIdx::new(index as u32)).unwrap();
            assert_eq!(
                span.len,
                bytes.len() as u64,
                "seed file length matches the torrent layout"
            );
            assert!(
                content[index].replace(bytes).is_none(),
                "seed files are unique"
            );
        }
        assert!(
            content.iter().all(Option::is_some),
            "seed files cover the torrent layout"
        );
        let hash = meta.hash;
        let mut torrent = Torrent::new(hash, Some(meta.layout), Some(seed.torrent), true);
        torrent.content = content;
        self.inner.torrents.lock().unwrap().insert(hash, torrent);
        hash
    }

    pub fn register(&self, torrent: Vec<u8>, files: Vec<(String, Vec<u8>)>) -> InfoHash {
        let meta = stremio_debrief::core::torrent::parse_torrent_file(&torrent)
            .expect("register torrent parses");
        self.seed(SeedTorrent {
            torrent,
            files,
            trackers: meta.trackers.iter().map(|t| t.url().to_string()).collect(),
            web_seeds: meta.web_seeds.iter().map(|w| w.url().to_string()).collect(),
            private: meta.private,
        })
    }

    pub fn register_without_metadata(
        &self,
        hash: InfoHash,
        layout: TorrentLayout,
        content: Vec<u8>,
    ) {
        let mut files = Vec::new();
        let mut offset = 0usize;
        let mut index = 0u32;
        while let Some(span) = layout.file(FileIdx::new(index)) {
            let end = offset + span.len as usize;
            files.push(Some(content[offset..end].to_vec()));
            offset = end;
            index += 1;
        }
        assert_eq!(offset, content.len(), "content covers the layout");
        let mut torrent = Torrent::new(hash, Some(layout), None, false);
        torrent.content = files;
        self.inner.torrents.lock().unwrap().insert(hash, torrent);
    }

    pub fn seed_metadata_only(&self, hash: InfoHash) {
        let mut torrents = self.inner.torrents.lock().unwrap();
        let torrent = torrents
            .get_mut(&hash)
            .expect("seed_metadata_only needs a seeded torrent");
        torrent.torrent = None;
        torrent.metadata_open = true;
    }

    pub fn hold_metadata(&self, hash: InfoHash) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.metadata_open = false;
        }
    }

    pub fn release_metadata(&self, hash: InfoHash) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash)
            && !torrent.never_metadata
        {
            torrent.metadata_open = true;
        }
    }

    pub fn never_metadata(&self, hash: InfoHash) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.never_metadata = true;
            torrent.metadata_open = false;
        }
    }

    pub fn set_metadata_pending(&self, hash: InfoHash, pending: bool) {
        if pending {
            self.hold_metadata(hash);
        } else {
            self.release_metadata(hash);
        }
    }

    pub fn metadata_polls(&self, hash: InfoHash) -> u32 {
        self.inner
            .torrents
            .lock()
            .unwrap()
            .get(&hash)
            .map(|torrent| torrent.metadata_polls)
            .unwrap_or(0)
    }

    pub fn gate_pieces(&self, hash: InfoHash) -> Gate {
        let gate = Gate::closed();
        self.inner
            .piece_gates
            .lock()
            .unwrap()
            .insert(hash, gate.clone());
        gate
    }

    pub fn hold_pieces(&self, hash: InfoHash) {
        self.gate_pieces(hash);
    }

    pub fn release_pieces(&self, hash: InfoHash) {
        if let Some(gate) = self.inner.piece_gates.lock().unwrap().get(&hash) {
            gate.release();
        }
    }

    fn pieces_open(&self, hash: InfoHash) -> bool {
        self.inner
            .piece_gates
            .lock()
            .unwrap()
            .get(&hash)
            .map(Gate::is_open)
            .unwrap_or(true)
    }

    pub fn release_bytes(&self, hash: InfoHash, idx: FileIdx, bytes: u64) {
        let root = self.inner.cache_dir.clone();
        let mut torrents = self.inner.torrents.lock().unwrap();
        let Some(torrent) = torrents.get_mut(&hash) else {
            return;
        };
        if !torrent.selected_set.contains(&idx) {
            return;
        }
        let Some(len) = torrent.file_len(idx) else {
            return;
        };
        let current = torrent.released.get(&idx).copied().unwrap_or(0);
        let target = current.saturating_add(bytes).min(len);
        torrent.release_to(&root, idx, target);
    }

    pub fn arrive_pieces(&self, hash: InfoHash, count: usize) {
        let root = self.inner.cache_dir.clone();
        let open = self.pieces_open(hash);
        if !open {
            return;
        }
        let mut torrents = self.inner.torrents.lock().unwrap();
        let Some(torrent) = torrents.get_mut(&hash) else {
            return;
        };
        let selected = torrent.selected.clone();
        for idx in selected {
            for _ in 0..count {
                let Some(target) = torrent.next_piece_end(idx) else {
                    break;
                };
                torrent.release_to(&root, idx, target);
            }
        }
    }

    pub fn arrive_all(&self, hash: InfoHash) {
        let root = self.inner.cache_dir.clone();
        let open = self.pieces_open(hash);
        if !open {
            return;
        }
        let mut torrents = self.inner.torrents.lock().unwrap();
        let Some(torrent) = torrents.get_mut(&hash) else {
            return;
        };
        let selected = torrent.selected.clone();
        for idx in selected {
            if let Some(len) = torrent.file_len(idx) {
                torrent.release_to(&root, idx, len);
            }
        }
    }

    pub fn complete_file(&self, hash: InfoHash, idx: FileIdx) {
        let root = self.inner.cache_dir.clone();
        let mut torrents = self.inner.torrents.lock().unwrap();
        let Some(torrent) = torrents.get_mut(&hash) else {
            return;
        };
        let Some(len) = torrent.file_len(idx) else {
            return;
        };
        torrent.release_to(&root, idx, len);
        torrent.completed.insert(idx);
    }

    pub fn complete_all(&self, hash: InfoHash) {
        let indices = {
            let torrents = self.inner.torrents.lock().unwrap();
            match torrents.get(&hash) {
                Some(torrent) => torrent.selected.clone(),
                None => return,
            }
        };
        for idx in indices {
            self.complete_file(hash, idx);
        }
    }

    pub fn incomplete_ext(&self, hash: InfoHash, enabled: bool) {
        let root = self.inner.cache_dir.clone();
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.incomplete_ext = enabled;
            if enabled {
                let partial: Vec<(FileIdx, u64)> = torrent
                    .written
                    .iter()
                    .filter(|(idx, written)| {
                        **written > 0 && torrent.file_len(**idx).is_some_and(|len| **written < len)
                    })
                    .map(|(idx, written)| (*idx, *written))
                    .collect();
                for (idx, _) in partial {
                    let Some(relative) = torrent
                        .layout
                        .as_ref()
                        .and_then(|layout| layout.file(idx))
                        .map(|span| span.path.clone())
                    else {
                        continue;
                    };
                    let final_path = root.join(hash.to_string()).join(relative.as_path());
                    let partial_path = incomplete_path(&final_path);
                    if final_path.exists() {
                        std::fs::rename(&final_path, &partial_path).expect("fake backend rename");
                    }
                }
            }
        }
    }

    pub fn have_pieces(&self, hash: InfoHash) -> usize {
        let torrents = self.inner.torrents.lock().unwrap();
        let Some(torrent) = torrents.get(&hash) else {
            return 0;
        };
        let Some(layout) = &torrent.layout else {
            return 0;
        };
        let mut pieces: HashMap<u32, bool> = HashMap::new();
        for idx in &torrent.selected {
            let Ok(chosen) = layout.choose(&FileChoice::Exact(*idx)) else {
                continue;
            };
            let released = torrent.released.get(idx).copied().unwrap_or(0);
            let done = torrent.completed.contains(idx) || released >= chosen.len().get();
            for (piece, end) in piece_ends(&chosen) {
                let have = done || released > end;
                pieces
                    .entry(piece)
                    .and_modify(|value| *value &= have)
                    .or_insert(have);
            }
        }
        pieces.values().filter(|have| **have).count()
    }

    pub fn fail_next(&self, method: FakeMethod, error: BackendError) {
        self.inner
            .next_failures
            .lock()
            .unwrap()
            .push((method, error));
    }

    pub fn fail_all(&self, error: Option<BackendError>) {
        *self.inner.all_failure.lock().unwrap() = error;
    }

    pub fn fail_availability(&self, hash: InfoHash, error: BackendError) {
        self.inner
            .hash_failures
            .lock()
            .unwrap()
            .availability
            .insert(hash, error);
    }

    pub fn fail_locate(&self, hash: InfoHash, error: BackendError) {
        self.inner
            .hash_failures
            .lock()
            .unwrap()
            .locate
            .insert(hash, error);
    }

    pub fn fail_ensure(&self, hash: InfoHash, error: BackendError) {
        self.inner
            .hash_failures
            .lock()
            .unwrap()
            .ensure
            .insert(hash, error);
    }

    pub fn insert_foreign(&self, hash: InfoHash) {
        self.inner.foreign.lock().unwrap().insert(hash);
    }

    pub fn drop_torrent(&self, hash: InfoHash) {
        self.inner.torrents.lock().unwrap().remove(&hash);
    }

    pub fn hold_ensure(&self, hash: InfoHash) -> Gate {
        let gate = Gate::closed();
        self.inner
            .holds
            .lock()
            .unwrap()
            .ensure
            .insert(hash, gate.clone());
        gate
    }

    pub fn hold_availability(&self, hash: InfoHash) -> Gate {
        let gate = Gate::closed();
        self.inner
            .holds
            .lock()
            .unwrap()
            .availability
            .insert(hash, gate.clone());
        gate
    }

    pub fn hold_select(&self, hash: InfoHash) -> Gate {
        let gate = Gate::closed();
        self.inner
            .holds
            .lock()
            .unwrap()
            .select
            .insert(hash, gate.clone());
        gate
    }

    pub fn hold_stop(&self, hash: InfoHash) -> Gate {
        let gate = Gate::closed();
        self.inner
            .holds
            .lock()
            .unwrap()
            .stop
            .insert(hash, gate.clone());
        gate
    }

    pub fn hold_remove(&self, hash: InfoHash) -> Gate {
        let gate = Gate::closed();
        self.inner
            .holds
            .lock()
            .unwrap()
            .remove
            .insert(hash, gate.clone());
        gate
    }

    pub fn set_stop_latency(&self, latency: Duration) {
        let mut slot = self.inner.stop_latency.lock().unwrap();
        if latency.is_zero() {
            if let Some(gate) = slot.take() {
                gate.release();
            }
        } else {
            *slot = Some(Gate::closed());
        }
    }

    pub fn set_remove_latency(&self, latency: Duration) {
        let mut slot = self.inner.remove_latency.lock().unwrap();
        if latency.is_zero() {
            if let Some(gate) = slot.take() {
                gate.release();
            }
        } else {
            *slot = Some(Gate::closed());
        }
    }

    pub fn set_file_progress(&self, hash: InfoHash, idx: FileIdx, downloaded: u64, done: bool) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.progress.insert(idx, (downloaded, done));
        }
    }

    pub fn set_checking(&self, hash: InfoHash, checking: bool) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.checking = checking;
        }
    }

    pub fn set_opaque(&self, hash: InfoHash, done: Option<bool>) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.opaque = done;
        }
    }

    pub fn set_peers(&self, hash: InfoHash, peers: u32, speed: u64) {
        if let Some(torrent) = self.inner.torrents.lock().unwrap().get_mut(&hash) {
            torrent.peers = peers;
            torrent.speed = speed;
        }
    }

    pub fn set_capabilities(&self, capabilities: Capabilities) {
        *self.inner.capabilities.lock().unwrap() = capabilities;
    }

    pub fn set_auto_complete(&self, enabled: bool) {
        self.inner.auto_complete.store(enabled, Ordering::SeqCst);
    }

    pub fn ensures(&self) -> Vec<TorrentRef> {
        self.inner.ensures.lock().unwrap().clone()
    }

    pub fn selected(&self, hash: InfoHash) -> Vec<FileIdx> {
        let torrents = self.inner.torrents.lock().unwrap();
        let Some(torrent) = torrents.get(&hash) else {
            return Vec::new();
        };
        let mut selected = torrent.selected.clone();
        selected.sort();
        selected
    }

    pub fn stopped(&self, hash: InfoHash) -> bool {
        self.inner
            .torrents
            .lock()
            .unwrap()
            .get(&hash)
            .map(|torrent| torrent.stopped)
            .unwrap_or(false)
    }

    pub fn is_stopped(&self, hash: InfoHash) -> bool {
        self.stopped(hash)
    }

    pub fn removed(&self) -> Vec<(InfoHash, bool)> {
        self.inner.removed.lock().unwrap().clone()
    }

    pub fn remove_calls(&self) -> Vec<(InfoHash, bool)> {
        self.removed()
    }

    pub fn exported(&self) -> Vec<InfoHash> {
        self.inner.exported.lock().unwrap().clone()
    }

    pub fn status_of(&self, hash: InfoHash) -> Option<BackendTorrentStatus> {
        let foreign = self.inner.foreign.lock().unwrap().clone();
        if foreign.contains(&hash) {
            return None;
        }
        self.inner
            .torrents
            .lock()
            .unwrap()
            .get(&hash)
            .map(Torrent::status)
    }

    pub fn files_on_disk(&self) -> Vec<(PathBuf, u64)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    walk(&path, out);
                } else if meta.is_file() {
                    out.push((path, meta.len()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.inner.cache_dir, &mut out);
        out.sort();
        out
    }

    pub fn calls(&self) -> Vec<Call> {
        self.inner.calls.lock().unwrap().clone()
    }

    pub fn call_count(&self, method: FakeMethod) -> usize {
        self.inner
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.method == method)
            .count()
    }

    pub fn ensure_calls(&self, hash: InfoHash) -> usize {
        self.inner
            .ensures
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.hash == hash)
            .count()
    }

    pub fn stop_calls(&self, hash: InfoHash) -> usize {
        self.inner
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.method == FakeMethod::Stop && call.hash == Some(hash))
            .count()
    }

    pub fn select_calls(&self, hash: InfoHash) -> Vec<Vec<FileIdx>> {
        self.inner
            .torrents
            .lock()
            .unwrap()
            .get(&hash)
            .map(|torrent| torrent.select_history.clone())
            .unwrap_or_default()
    }

    pub fn deselect_calls(&self, hash: InfoHash) -> Vec<Vec<FileIdx>> {
        self.inner
            .torrents
            .lock()
            .unwrap()
            .get(&hash)
            .map(|torrent| torrent.deselect_history.clone())
            .unwrap_or_default()
    }

    pub fn downloaded(&self, hash: InfoHash, idx: FileIdx) -> u64 {
        self.inner
            .torrents
            .lock()
            .unwrap()
            .get(&hash)
            .map(|torrent| torrent.downloaded(idx))
            .unwrap_or(0)
    }
}

macro_rules! delegate {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        impl FakeBackend {
            $(
                pub fn $name(&self, $($arg: $ty),*) -> $ret {
                    self.handle().$name($($arg),*)
                }
            )*
        }
    };
}

delegate! {
    seed(seed: SeedTorrent) -> InfoHash;
    register(torrent: Vec<u8>, files: Vec<(String, Vec<u8>)>) -> InfoHash;
    register_without_metadata(hash: InfoHash, layout: TorrentLayout, content: Vec<u8>) -> ();
    seed_metadata_only(hash: InfoHash) -> ();
    hold_metadata(hash: InfoHash) -> ();
    release_metadata(hash: InfoHash) -> ();
    never_metadata(hash: InfoHash) -> ();
    set_metadata_pending(hash: InfoHash, pending: bool) -> ();
    metadata_polls(hash: InfoHash) -> u32;
    gate_pieces(hash: InfoHash) -> Gate;
    hold_pieces(hash: InfoHash) -> ();
    release_pieces(hash: InfoHash) -> ();
    release_bytes(hash: InfoHash, idx: FileIdx, bytes: u64) -> ();
    arrive_pieces(hash: InfoHash, count: usize) -> ();
    arrive_all(hash: InfoHash) -> ();
    complete_file(hash: InfoHash, idx: FileIdx) -> ();
    complete_all(hash: InfoHash) -> ();
    incomplete_ext(hash: InfoHash, enabled: bool) -> ();
    have_pieces(hash: InfoHash) -> usize;
    fail_next(method: FakeMethod, error: BackendError) -> ();
    fail_all(error: Option<BackendError>) -> ();
    fail_availability(hash: InfoHash, error: BackendError) -> ();
    fail_locate(hash: InfoHash, error: BackendError) -> ();
    fail_ensure(hash: InfoHash, error: BackendError) -> ();
    insert_foreign(hash: InfoHash) -> ();
    drop_torrent(hash: InfoHash) -> ();
    hold_ensure(hash: InfoHash) -> Gate;
    hold_select(hash: InfoHash) -> Gate;
    hold_stop(hash: InfoHash) -> Gate;
    hold_remove(hash: InfoHash) -> Gate;
    set_stop_latency(latency: Duration) -> ();
    set_remove_latency(latency: Duration) -> ();
    set_file_progress(hash: InfoHash, idx: FileIdx, downloaded: u64, done: bool) -> ();
    set_checking(hash: InfoHash, checking: bool) -> ();
    set_opaque(hash: InfoHash, done: Option<bool>) -> ();
    set_peers(hash: InfoHash, peers: u32, speed: u64) -> ();
    set_capabilities(capabilities: Capabilities) -> ();
    set_auto_complete(enabled: bool) -> ();
    ensures() -> Vec<TorrentRef>;
    selected(hash: InfoHash) -> Vec<FileIdx>;
    stopped(hash: InfoHash) -> bool;
    is_stopped(hash: InfoHash) -> bool;
    removed() -> Vec<(InfoHash, bool)>;
    remove_calls() -> Vec<(InfoHash, bool)>;
    exported() -> Vec<InfoHash>;
    status_of(hash: InfoHash) -> Option<BackendTorrentStatus>;
    files_on_disk() -> Vec<(PathBuf, u64)>;
    calls() -> Vec<Call>;
    call_count(method: FakeMethod) -> usize;
    ensure_calls(hash: InfoHash) -> usize;
    stop_calls(hash: InfoHash) -> usize;
    select_calls(hash: InfoHash) -> Vec<Vec<FileIdx>>;
    deselect_calls(hash: InfoHash) -> Vec<Vec<FileIdx>>;
    downloaded(hash: InfoHash, idx: FileIdx) -> u64;
}

impl DownloadBackend for FakeBackend {
    fn capabilities(&self) -> Capabilities {
        *self.inner.capabilities.lock().unwrap()
    }

    async fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> Result<BackendRef, BackendError> {
        self.do_ensure(t, src).await
    }

    async fn metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        self.do_metadata(r)
    }

    async fn export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        self.do_export(r)
    }

    async fn select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        self.do_select(r, files).await
    }

    async fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        self.do_deselect(r, files)
    }

    async fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        self.do_availability(r, f).await
    }

    async fn locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        self.do_locate(r, f)
    }

    async fn status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        self.do_status().await
    }

    async fn stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.do_stop(r).await
    }

    async fn remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        self.do_remove(r, delete_data).await
    }
}
