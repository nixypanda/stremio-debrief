use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::Value;
use url::Url;

use crate::backend::{
    BackendError, BackendFileStatus, BackendRef, BackendTorrentStatus, Capabilities,
    DownloadBackend, Locator, Metadata, TorrentPhase, TorrentSource,
};
use crate::core::torrent::{
    Availability, ChosenFile, FileIdx, FileKey, InfoHash, PieceMap, RelPath, TorrentLayout,
    TorrentRef, Tracker, WebSeed,
};

const DEFAULT_CATEGORY: &str = "stremio-debrief";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const SELECTED_PRIORITY: u32 = 1;
const LEGACY_MAX_PRIORITY: u32 = 7;

pub struct QbitBackend {
    client: Client,
    base_url: Url,
    username: Option<String>,
    password: String,
    category: String,
    cache_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ownership {
    Absent,
    Ours,
    Foreign,
}

struct AddForm {
    fields: Vec<(&'static str, String)>,
    magnet: Option<String>,
    torrent: Option<Vec<u8>>,
}

impl QbitBackend {
    pub fn new(
        url: Url,
        username: Option<String>,
        password: String,
        category: Option<String>,
        cache_dir: PathBuf,
    ) -> Self {
        let client = Client::builder()
            .cookie_store(true)
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .expect("reqwest client with the compiled TLS backend");
        Self {
            client,
            base_url: url,
            username,
            password,
            category: category.unwrap_or_else(|| DEFAULT_CATEGORY.to_string()),
            cache_dir,
        }
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut url = self.base_url.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .expect("an HTTP base URL is hierarchical");
            segments.pop_if_empty();
            for segment in path.split('/') {
                segments.push(segment);
            }
        }
        url
    }

    fn query(&self, path: &str, pairs: &[(&str, &str)]) -> Url {
        let mut url = self.endpoint(path);
        url.query_pairs_mut().extend_pairs(pairs);
        url
    }

    fn hash_query(&self, path: &str, key: &str, hash: InfoHash) -> Url {
        self.query(path, &[(key, &hash.to_string())])
    }

    async fn login(&self) -> Result<(), BackendError> {
        let Some(username) = self.username.as_deref() else {
            return Err(BackendError::Unavailable(
                "qBittorrent requires authentication".into(),
            ));
        };
        let form = vec![
            ("username", username.to_string()),
            ("password", self.password.clone()),
        ];
        let response = self
            .client
            .post(self.endpoint("api/v2/auth/login"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form_body(&form))
            .send()
            .await
            .map_err(network)?;
        match response.status() {
            StatusCode::OK | StatusCode::NO_CONTENT => Ok(()),
            StatusCode::UNAUTHORIZED => Err(BackendError::Unavailable(
                "qBittorrent rejected the credentials".into(),
            )),
            status => Err(BackendError::Unavailable(format!(
                "qBittorrent login failed: {status}"
            ))),
        }
    }

    async fn send(&self, build: impl Fn() -> RequestBuilder) -> Result<Response, BackendError> {
        let response = build().send().await.map_err(network)?;
        match response.status() {
            StatusCode::UNAUTHORIZED => Err(BackendError::Unavailable(
                "qBittorrent rejected the request".into(),
            )),
            StatusCode::FORBIDDEN => {
                self.login().await?;
                let retried = build().send().await.map_err(network)?;
                match retried.status() {
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(
                        BackendError::Unavailable("qBittorrent authentication failed".into()),
                    ),
                    _ => Ok(retried),
                }
            }
            _ => Ok(response),
        }
    }

    async fn get(&self, url: Url) -> Result<Response, BackendError> {
        self.send(|| self.client.get(url.clone())).await
    }

    async fn get_json(&self, url: Url) -> Result<Value, BackendError> {
        json(self.get(url).await?).await
    }

    async fn post(&self, url: Url, form: Vec<(&str, String)>) -> Result<Response, BackendError> {
        self.send(|| {
            self.client
                .post(url.clone())
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(form_body(&form))
        })
        .await
    }

    async fn inspect(&self, hash: InfoHash) -> Result<(Ownership, Option<Value>), BackendError> {
        let value = self
            .get_json(self.hash_query("api/v2/torrents/info", "hashes", hash))
            .await?;
        let ownership = ownership_from(&value, &self.category)?;
        let entry = match ownership {
            Ownership::Ours => value
                .as_array()
                .and_then(|entries| entries.first())
                .cloned(),
            _ => None,
        };
        Ok((ownership, entry))
    }

    async fn require_ours(&self, hash: InfoHash) -> Result<Value, BackendError> {
        match self.inspect(hash).await? {
            (Ownership::Ours, Some(entry)) => Ok(entry),
            (Ownership::Foreign, _) => Err(BackendError::ForeignTorrent),
            _ => Err(BackendError::NotFound),
        }
    }

    async fn post_owned(
        &self,
        hash: InfoHash,
        url: Url,
        form: Vec<(&str, String)>,
    ) -> Result<Response, BackendError> {
        self.require_ours(hash).await?;
        self.post(url, form).await
    }

    async fn wait_listed(&self, hash: InfoHash) -> Result<(), BackendError> {
        let deadline = tokio::time::Instant::now() + LIST_TIMEOUT;
        loop {
            match self.inspect(hash).await?.0 {
                Ownership::Ours => return Ok(()),
                Ownership::Foreign => return Err(BackendError::ForeignTorrent),
                Ownership::Absent => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BackendError::Unavailable(
                    "qBittorrent did not list the added torrent".into(),
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    async fn start(&self, hash: InfoHash) -> Result<(), BackendError> {
        let response = self
            .post_owned(
                hash,
                self.endpoint("api/v2/torrents/start"),
                vec![("hashes", hash.to_string())],
            )
            .await?;
        success(response).await?;
        let entry = self.require_ours(hash).await?;
        if state_is_queued(state_of(&entry)) {
            self.force_start(hash).await?;
        }
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        loop {
            let entry = self.require_ours(hash).await?;
            if !state_is_stopped(state_of(&entry)) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BackendError::Unavailable(
                    "qBittorrent did not start the torrent".into(),
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    async fn force_start(&self, hash: InfoHash) -> Result<(), BackendError> {
        let response = self
            .post_owned(
                hash,
                self.endpoint("api/v2/torrents/setForceStart"),
                vec![("hashes", hash.to_string()), ("value", "true".into())],
            )
            .await?;
        success(response).await?;
        let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
        loop {
            let entry = self.require_ours(hash).await?;
            if !state_is_queued(state_of(&entry)) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BackendError::Unavailable(
                    "qBittorrent kept the torrent queued".into(),
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    async fn add_peers(&self, hash: InfoHash, t: &TorrentRef) -> Result<(), BackendError> {
        self.require_ours(hash).await?;
        let trackers = self
            .get_json(self.hash_query("api/v2/torrents/trackers", "hash", hash))
            .await?;
        let seeds = self
            .get_json(self.hash_query("api/v2/torrents/webseeds", "hash", hash))
            .await?;
        let (trackers, seeds) =
            missing_peers(&trackers, &seeds, &t.trackers, &t.web_seeds, t.private);
        if !trackers.is_empty() {
            let response = self
                .post_owned(
                    hash,
                    self.endpoint("api/v2/torrents/addTrackers"),
                    vec![("hash", hash.to_string()), ("urls", trackers.join("\n"))],
                )
                .await?;
            success(response).await?;
        }
        if !seeds.is_empty() {
            let response = self
                .post_owned(
                    hash,
                    self.endpoint("api/v2/torrents/addWebSeeds"),
                    vec![("hash", hash.to_string()), ("urls", seeds.join("|"))],
                )
                .await?;
            success(response).await?;
        }
        Ok(())
    }

    async fn priorities(&self, hash: InfoHash) -> Result<Vec<(u32, u32)>, BackendError> {
        let value = self
            .get_json(self.hash_query("api/v2/torrents/files", "hash", hash))
            .await?;
        let entries = value
            .as_array()
            .ok_or_else(|| BackendError::Unavailable("qBittorrent returned no file list".into()))?;
        entries
            .iter()
            .enumerate()
            .map(|(position, entry)| {
                let index = entry
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(position as u32);
                let priority = entry
                    .get("priority")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0);
                Ok((index, priority))
            })
            .collect()
    }

    async fn set_priorities(
        &self,
        hash: InfoHash,
        ids: &[u32],
        priority: u32,
    ) -> Result<(), BackendError> {
        if ids.is_empty() {
            return Ok(());
        }
        let joined = ids.iter().map(u32::to_string).collect::<Vec<_>>().join("|");
        let response = self
            .post_owned(
                hash,
                self.endpoint("api/v2/torrents/filePrio"),
                vec![
                    ("hash", hash.to_string()),
                    ("id", joined),
                    ("priority", priority.to_string()),
                ],
            )
            .await?;
        success(response).await.map(|_| ())
    }

    async fn sequential(&self, hash: InfoHash) -> Result<(), BackendError> {
        let entry = self.require_ours(hash).await?;
        if !entry
            .get("seq_dl")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let response = self
                .post_owned(
                    hash,
                    self.endpoint("api/v2/torrents/toggleSequentialDownload"),
                    vec![("hashes", hash.to_string())],
                )
                .await?;
            success(response).await?;
        }
        if !entry
            .get("f_l_piece_prio")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let response = self
                .post_owned(
                    hash,
                    self.endpoint("api/v2/torrents/toggleFirstLastPiecePrio"),
                    vec![("hashes", hash.to_string())],
                )
                .await?;
            success(response).await?;
        }
        Ok(())
    }

    async fn wait_stopped(&self, hash: InfoHash) -> Result<(), BackendError> {
        let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
        loop {
            let (ownership, entry) = self.inspect(hash).await?;
            match ownership {
                Ownership::Foreign => return Err(BackendError::ForeignTorrent),
                Ownership::Absent => return Err(BackendError::NotFound),
                Ownership::Ours => {}
            }
            let state = entry.as_ref().map(state_of).unwrap_or("");
            if state_is_stopped(state) || state_is_checking(state) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BackendError::Unavailable(
                    "qBittorrent did not stop the torrent".into(),
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    async fn clean_cache(&self, hash: InfoHash) -> Result<(), BackendError> {
        let dir = self.cache_dir.join(hash.to_string());
        let metadata = match tokio::fs::symlink_metadata(&dir).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(BackendError::UnsafePath);
        }
        let cache = tokio::fs::canonicalize(&self.cache_dir).await.map_err(io)?;
        let resolved = tokio::fs::canonicalize(&dir).await.map_err(io)?;
        if resolved != cache.join(hash.to_string()) {
            return Err(BackendError::UnsafePath);
        }
        tokio::fs::remove_dir_all(&dir).await.map_err(io)
    }

    async fn clean_cache_or_log(&self, hash: InfoHash) {
        if let Err(error) = self.clean_cache(hash).await {
            tracing::warn!(%error, "cache cleanup after torrent removal failed");
        }
    }
}

impl DownloadBackend for QbitBackend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            piece_map: true,
            local_files: true,
            sequential: true,
        }
    }

    async fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> Result<BackendRef, BackendError> {
        let hash = t.hash;
        match self.inspect(hash).await? {
            (Ownership::Foreign, _) => return Err(BackendError::ForeignTorrent),
            (Ownership::Ours, entry) => {
                let entry = entry.ok_or(BackendError::NotFound)?;
                let expected = self.cache_dir.join(hash.to_string());
                let save_path = entry
                    .get("save_path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !same_path(Path::new(save_path), &expected).await {
                    return Err(BackendError::Unavailable(format!(
                        "qBittorrent stores torrent {hash} at {save_path}, not in the cache directory"
                    )));
                }
                let stopped = state_is_stopped(state_of(&entry));
                let metadata = entry
                    .get("has_metadata")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if stopped && !metadata {
                    self.start(hash).await?;
                }
                self.add_peers(hash, t).await?;
                return Ok(BackendRef::new(hash));
            }
            (Ownership::Absent, _) => {}
        }
        let form = AddForm::new(t, &src, &self.cache_dir, &self.category);
        let add_url = self.endpoint("api/v2/torrents/add");
        let response = self
            .send(|| form.request(&self.client, add_url.clone()))
            .await?;
        match response.status() {
            status if status.is_success() => {}
            StatusCode::CONFLICT => {
                return match self.inspect(hash).await? {
                    (Ownership::Ours, _) => Ok(BackendRef::new(hash)),
                    (Ownership::Foreign, _) => Err(BackendError::ForeignTorrent),
                    (Ownership::Absent, _) => Err(BackendError::Unavailable(
                        "qBittorrent reported a duplicate but has no such torrent".into(),
                    )),
                };
            }
            status => {
                return Err(BackendError::Unavailable(format!(
                    "qBittorrent rejected the torrent: {status}"
                )));
            }
        }
        let result = async {
            self.wait_listed(hash).await?;
            self.add_peers(hash, t).await
        }
        .await;
        if let Err(error) = result {
            if let Err(cleanup) = self.remove(&BackendRef::new(hash), false).await {
                tracing::warn!(%cleanup, "removing a failed add failed");
            }
            return Err(error);
        }
        Ok(BackendRef::new(hash))
    }

    async fn metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        let hash = r.hash();
        let files = self
            .get_json(self.hash_query("api/v2/torrents/files", "hash", hash))
            .await?;
        let properties = self
            .get_json(self.hash_query("api/v2/torrents/properties", "hash", hash))
            .await?;
        let piece_size = properties
            .get("piece_size")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let has_metadata = properties
            .get("has_metadata")
            .and_then(Value::as_bool)
            .unwrap_or(piece_size > 0);
        if !has_metadata {
            return Ok(Metadata::Pending);
        }
        layout_from_files(&files, piece_size)
    }

    async fn export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        let hash = r.hash();
        match self.inspect(hash).await?.0 {
            Ownership::Foreign => return Err(BackendError::ForeignTorrent),
            Ownership::Absent => return Err(BackendError::NotFound),
            Ownership::Ours => {}
        }
        let response = self
            .get(self.hash_query("api/v2/torrents/export", "hash", hash))
            .await?;
        match response.status() {
            status if status.is_success() => {
                response.bytes().await.map(|b| b.to_vec()).map_err(network)
            }
            StatusCode::NOT_FOUND => Err(BackendError::NotFound),
            status => Err(BackendError::Unavailable(format!(
                "qBittorrent could not export the torrent: {status}"
            ))),
        }
    }

    async fn select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        let hash = r.hash();
        self.require_ours(hash).await?;
        let priorities = self.priorities(hash).await?;
        let requested: BTreeSet<u32> = files.iter().map(|file| file.get()).collect();
        let fresh = priorities.iter().all(|(_, priority)| *priority != 0);
        if fresh {
            let skip: Vec<u32> = priorities
                .iter()
                .filter(|(index, priority)| {
                    *priority != 0 && *priority != LEGACY_MAX_PRIORITY && !requested.contains(index)
                })
                .map(|(index, _)| *index)
                .collect();
            self.set_priorities(hash, &skip, 0).await?;
        }
        let widen: Vec<u32> = priorities
            .iter()
            .filter(|(index, priority)| requested.contains(index) && *priority != SELECTED_PRIORITY)
            .map(|(index, _)| *index)
            .collect();
        self.set_priorities(hash, &widen, SELECTED_PRIORITY).await?;
        self.sequential(hash).await?;
        self.start(hash).await
    }

    async fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        let hash = r.hash();
        self.require_ours(hash).await?;
        let priorities = self.priorities(hash).await?;
        let requested: BTreeSet<u32> = files.iter().map(|file| file.get()).collect();
        let ids: Vec<u32> = priorities
            .iter()
            .filter(|(index, priority)| requested.contains(index) && *priority != 0)
            .map(|(index, _)| *index)
            .collect();
        self.set_priorities(hash, &ids, 0).await
    }

    async fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        let hash = r.hash();
        let files = self
            .get_json(self.hash_query("api/v2/torrents/files", "hash", hash))
            .await?;
        let progress = files
            .as_array()
            .and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| {
                        entry.get("index").and_then(Value::as_u64) == Some(u64::from(f.idx.get()))
                    })
                    .or_else(|| entries.get(f.idx.get() as usize))
            })
            .and_then(|entry| entry.get("progress"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if progress >= 1.0 {
            return Ok(Availability::Complete);
        }
        let states = self
            .get_json(self.hash_query("api/v2/torrents/pieceStates", "hash", hash))
            .await?;
        piece_availability(&states, f)
    }

    async fn locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        let path = self
            .cache_dir
            .join(r.hash().to_string())
            .join(f.path.as_path());
        if tokio::fs::try_exists(&path).await.map_err(io)? {
            return Ok(Locator::LocalPath(path));
        }
        let mut incomplete = path.clone().into_os_string();
        incomplete.push(".!qB");
        let incomplete = PathBuf::from(incomplete);
        if tokio::fs::try_exists(&incomplete).await.map_err(io)? {
            return Ok(Locator::LocalPath(incomplete));
        }
        Ok(Locator::LocalPath(path))
    }

    async fn status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        let value = self
            .get_json(self.query(
                "api/v2/torrents/info",
                &[
                    ("category", self.category.as_str()),
                    ("includeFiles", "true"),
                ],
            ))
            .await?;
        let entries = value
            .as_array()
            .ok_or_else(|| BackendError::Unavailable("qBittorrent returned no list".into()))?;
        let mut statuses = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.get("category").and_then(Value::as_str) != Some(self.category.as_str()) {
                continue;
            }
            let hash: InfoHash = entry
                .get("hash")
                .and_then(Value::as_str)
                .ok_or_else(|| BackendError::Unavailable("torrent without a hash".into()))?
                .parse()
                .map_err(|_| BackendError::Unavailable("torrent with an invalid hash".into()))?;
            let files = entry
                .get("files")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            statuses.push(status_from_info(hash, entry, &files)?);
        }
        Ok(statuses)
    }

    async fn stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let hash = r.hash();
        self.require_ours(hash).await?;
        let version = self
            .get(self.endpoint("api/v2/app/version"))
            .await?
            .text()
            .await
            .map_err(network)?;
        let major = version
            .trim()
            .trim_start_matches('v')
            .split('.')
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(5);
        let path = if major >= 5 {
            "api/v2/torrents/stop"
        } else {
            "api/v2/torrents/pause"
        };
        let response = self
            .post_owned(
                hash,
                self.endpoint(path),
                vec![("hashes", hash.to_string())],
            )
            .await?;
        success(response).await?;
        self.wait_stopped(hash).await
    }

    async fn remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        let hash = r.hash();
        let (ownership, entry) = self.inspect(hash).await?;
        match ownership {
            Ownership::Foreign => return Err(BackendError::ForeignTorrent),
            Ownership::Absent => {
                if delete_data {
                    self.clean_cache_or_log(hash).await;
                }
                return Ok(());
            }
            Ownership::Ours => {}
        }
        let expected = self.cache_dir.join(hash.to_string());
        let saved_here = match entry
            .as_ref()
            .and_then(|entry| entry.get("save_path"))
            .and_then(Value::as_str)
        {
            Some(path) => same_path(Path::new(path), &expected).await,
            None => false,
        };
        let delete_files = delete_data && saved_here;
        let response = match self
            .post_owned(
                hash,
                self.endpoint("api/v2/torrents/delete"),
                vec![
                    ("hashes", hash.to_string()),
                    (
                        "deleteFiles",
                        if delete_files { "true" } else { "false" }.to_string(),
                    ),
                ],
            )
            .await
        {
            Ok(response) => response,
            Err(BackendError::NotFound) => {
                if delete_data {
                    self.clean_cache_or_log(hash).await;
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        match response.status() {
            status if status.is_success() => {}
            StatusCode::NOT_FOUND => {
                if delete_data {
                    self.clean_cache_or_log(hash).await;
                }
                return Ok(());
            }
            status => {
                return Err(BackendError::Unavailable(format!(
                    "qBittorrent could not remove the torrent: {status}"
                )));
            }
        }
        if delete_data {
            self.clean_cache_or_log(hash).await;
        }
        Ok(())
    }
}

fn network(error: reqwest::Error) -> BackendError {
    BackendError::Unavailable(error.without_url().to_string())
}

fn io(error: std::io::Error) -> BackendError {
    BackendError::Unavailable(error.to_string())
}

async fn json(response: Response) -> Result<Value, BackendError> {
    match response.status() {
        status if status.is_success() => response.json().await.map_err(network),
        StatusCode::NOT_FOUND => Err(BackendError::NotFound),
        status => Err(BackendError::Unavailable(format!(
            "qBittorrent answered {status}"
        ))),
    }
}

async fn success(response: Response) -> Result<Response, BackendError> {
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::NOT_FOUND => Err(BackendError::NotFound),
        status => Err(BackendError::Unavailable(format!(
            "qBittorrent answered {status}"
        ))),
    }
}

fn ownership_from(value: &Value, category: &str) -> Result<Ownership, BackendError> {
    let entries = value
        .as_array()
        .ok_or_else(|| BackendError::Unavailable("qBittorrent returned no list".into()))?;
    if entries.is_empty() {
        return Ok(Ownership::Absent);
    }
    let all_ours = entries
        .iter()
        .all(|entry| entry.get("category").and_then(Value::as_str) == Some(category));
    Ok(if all_ours {
        Ownership::Ours
    } else {
        Ownership::Foreign
    })
}

fn layout_from_files(files: &Value, piece_size: i64) -> Result<Metadata, BackendError> {
    let entries = files
        .as_array()
        .ok_or_else(|| BackendError::Unavailable("qBittorrent returned no file list".into()))?;
    if entries.is_empty() || piece_size <= 0 {
        return Ok(Metadata::Pending);
    }
    let mut parsed = Vec::with_capacity(entries.len());
    for entry in entries {
        let index = entry
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| BackendError::Unavailable("file without an index".into()))?;
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Unavailable("file without a name".into()))?;
        let size = entry
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| BackendError::Unavailable("file without a size".into()))?;
        parsed.push((index, name, size));
    }
    parsed.sort_by_key(|(index, _, _)| *index);
    for (position, (index, _, _)) in parsed.iter().enumerate() {
        if *index != position as u32 {
            return Err(BackendError::Unavailable(
                "qBittorrent returned a file index gap".into(),
            ));
        }
    }
    let files = parsed
        .into_iter()
        .map(|(_, name, size)| {
            RelPath::parse(name)
                .map(|path| (path, size))
                .map_err(|_| BackendError::UnsafePath)
        })
        .collect::<Result<Vec<_>, _>>()?;
    TorrentLayout::new(piece_size as u64, files)
        .map(Metadata::Ready)
        .map_err(|error| BackendError::Unavailable(error.to_string()))
}

fn state_of(entry: &Value) -> &str {
    entry.get("state").and_then(Value::as_str).unwrap_or("")
}

fn state_is_stopped(state: &str) -> bool {
    state.starts_with("stopped") || state.starts_with("paused")
}

fn state_is_checking(state: &str) -> bool {
    state.starts_with("checking") || state == "allocating" || state == "moving"
}

fn state_is_queued(state: &str) -> bool {
    state.starts_with("queued")
}

fn status_from_info(
    hash: InfoHash,
    info: &Value,
    files: &Value,
) -> Result<BackendTorrentStatus, BackendError> {
    let state = state_of(info);
    let peers = info.get("num_seeds").and_then(Value::as_u64).unwrap_or(0)
        + info.get("num_leechs").and_then(Value::as_u64).unwrap_or(0);
    let speed = info.get("dlspeed").and_then(Value::as_u64).unwrap_or(0);
    let has_metadata = info
        .get("has_metadata")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| info.get("piece_size").and_then(Value::as_i64).unwrap_or(0) > 0);
    let phase = if !has_metadata {
        TorrentPhase::Metadata
    } else if state_is_checking(state) {
        TorrentPhase::Verifying
    } else {
        TorrentPhase::Ready
    };
    Ok(BackendTorrentStatus {
        hash,
        peers: u32::try_from(peers).unwrap_or(u32::MAX),
        speed,
        stopped: state_is_stopped(state),
        phase,
        files: file_statuses(hash, files),
    })
}

fn file_statuses(hash: InfoHash, files: &Value) -> Vec<BackendFileStatus> {
    let Some(entries) = files.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .enumerate()
        .map(|(position, entry)| {
            let idx = entry
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(position as u32);
            let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
            let progress = entry.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
            let priority = entry.get("priority").and_then(Value::as_u64).unwrap_or(0);
            let done = progress >= 1.0;
            let downloaded = if done {
                size
            } else {
                (size as f64 * progress).round() as u64
            };
            BackendFileStatus {
                key: FileKey {
                    hash,
                    idx: FileIdx::new(idx),
                },
                done,
                selected: priority != 0,
                downloaded,
            }
        })
        .collect()
}

fn piece_availability(states: &Value, f: &ChosenFile) -> Result<Availability, BackendError> {
    let entries = states
        .as_array()
        .ok_or_else(|| BackendError::Unavailable("qBittorrent returned no piece states".into()))?;
    if entries.is_empty() {
        return Ok(Availability::Opaque { done: false });
    }
    let have = entries
        .iter()
        .map(|state| state.as_u64() == Some(2))
        .collect();
    PieceMap::new(f.pieces, have)
        .map(Availability::Pieces)
        .map_err(|error| BackendError::Unavailable(error.to_string()))
}

fn missing_peers(
    current_trackers: &Value,
    current_web_seeds: &Value,
    trackers: &[Tracker],
    web_seeds: &[WebSeed],
    private: bool,
) -> (Vec<String>, Vec<String>) {
    let mut known_trackers: Vec<String> = current_trackers
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| entry.get("tier").and_then(Value::as_i64).unwrap_or(0) >= 0)
                .filter_map(|entry| entry.get("url").and_then(Value::as_str))
                .filter(|url| !url.starts_with("**"))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    known_trackers.dedup();
    let mut known_seeds: Vec<String> = current_web_seeds
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("url").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    known_seeds.dedup();
    let trackers = if private {
        Vec::new()
    } else {
        trackers
            .iter()
            .map(|tracker| tracker.url().to_string())
            .filter(|url| !known_trackers.contains(url))
            .fold(Vec::new(), |mut unique, url| {
                if !unique.contains(&url) {
                    unique.push(url);
                }
                unique
            })
    };
    let seeds = web_seeds
        .iter()
        .map(|seed| seed.url().to_string())
        .filter(|url| !known_seeds.contains(url))
        .fold(Vec::new(), |mut unique, url| {
            if !unique.contains(&url) {
                unique.push(url);
            }
            unique
        });
    (trackers, seeds)
}

async fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (
        tokio::fs::canonicalize(a).await,
        tokio::fs::canonicalize(b).await,
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn form_body(form: &[(&str, String)]) -> String {
    form.iter()
        .map(|(key, value)| format!("{}={}", encode_component(key), encode_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn magnet(t: &TorrentRef) -> String {
    let mut uri = format!("magnet:?xt=urn:btih:{}", t.hash);
    for tracker in &t.trackers {
        uri.push_str("&tr=");
        uri.push_str(&encode_component(tracker.url().as_str()));
    }
    for seed in &t.web_seeds {
        uri.push_str("&ws=");
        uri.push_str(&encode_component(seed.url().as_str()));
    }
    if let Some(name) = &t.filename_hint {
        uri.push_str("&dn=");
        uri.push_str(&encode_component(name));
    }
    uri
}

impl AddForm {
    fn new(t: &TorrentRef, src: &TorrentSource, cache_dir: &Path, category: &str) -> Self {
        let magnet = matches!(src, TorrentSource::Magnet).then(|| magnet(t));
        let torrent = match src {
            TorrentSource::File(bytes) => Some(bytes.clone()),
            TorrentSource::Magnet => None,
        };
        let mut fields: Vec<(&'static str, String)> = vec![
            (
                "savepath",
                cache_dir.join(t.hash.to_string()).display().to_string(),
            ),
            ("category", category.to_string()),
            ("tags", category.to_string()),
            ("autoTMM", "false".into()),
            ("contentLayout", "Original".into()),
            ("sequentialDownload", "true".into()),
            ("firstLastPiecePrio", "true".into()),
            ("useDownloadPath", "false".into()),
            ("ratioLimit", "-1".into()),
            ("seedingTimeLimit", "-1".into()),
            ("inactiveSeedingTimeLimit", "-1".into()),
        ];
        if magnet.is_some() {
            fields.push(("stopped", "false".into()));
            fields.push(("stopCondition", "MetadataReceived".into()));
        } else {
            fields.push(("stopped", "true".into()));
        }
        Self {
            fields,
            magnet,
            torrent,
        }
    }

    #[cfg(test)]
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    fn request(&self, client: &Client, url: Url) -> RequestBuilder {
        let mut form = reqwest::multipart::Form::new();
        for (name, value) in &self.fields {
            form = form.text(name.to_string(), value.clone());
        }
        if let Some(magnet) = &self.magnet {
            form = form.text("urls", magnet.clone());
        }
        if let Some(bytes) = &self.torrent {
            form = form.part(
                "torrents",
                reqwest::multipart::Part::bytes(bytes.clone()).file_name("upload.torrent"),
            );
        }
        client.post(url).multipart(form)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::core::torrent::{FileChoice, parse_magnet};

    fn hash() -> InfoHash {
        "0123456789abcdef0123456789abcdef01234567".parse().unwrap()
    }

    fn layout(piece_len: u64, files: &[(&str, u64)]) -> TorrentLayout {
        TorrentLayout::new(
            piece_len,
            files
                .iter()
                .map(|(path, len)| (RelPath::parse(path).unwrap(), *len))
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn qbit_files_layout_table() {
        let files = json!([
            { "index": 1, "name": "Show/b.mkv", "size": 10 },
            { "index": 0, "name": "Show/a.mkv", "size": 6 },
            { "index": 2, "name": "Show/empty.txt", "size": 0 }
        ]);
        let Metadata::Ready(layout) = layout_from_files(&files, 4).unwrap() else {
            panic!("expected a layout");
        };
        assert_eq!(
            layout.file(FileIdx::new(0)).unwrap().path.as_path(),
            std::path::Path::new("Show/a.mkv")
        );
        assert_eq!(layout.file(FileIdx::new(1)).unwrap().offset, 6);
        assert_eq!(layout.file(FileIdx::new(2)).unwrap().len, 0);

        assert!(matches!(
            layout_from_files(&json!([]), -1).unwrap(),
            Metadata::Pending
        ));
        let gap = json!([
            { "index": 0, "name": "a", "size": 1 },
            { "index": 2, "name": "b", "size": 1 }
        ]);
        assert!(matches!(
            layout_from_files(&gap, 4),
            Err(BackendError::Unavailable(_))
        ));
        let unsafe_path = json!([{ "index": 0, "name": "../x.mp4", "size": 1 }]);
        assert!(matches!(
            layout_from_files(&unsafe_path, 4),
            Err(BackendError::UnsafePath)
        ));
    }

    #[test]
    fn qbit_info_status_table() {
        for (state, stopped, phase) in [
            ("stoppedDL", true, TorrentPhase::Ready),
            ("stoppedUP", true, TorrentPhase::Ready),
            ("pausedUP", true, TorrentPhase::Ready),
            ("stalledDL", false, TorrentPhase::Ready),
            ("uploading", false, TorrentPhase::Ready),
            ("checkingResumeData", false, TorrentPhase::Verifying),
        ] {
            let info = json!({
                "state": state,
                "num_seeds": 1,
                "num_leechs": 2,
                "dlspeed": 42,
                "has_metadata": true
            });
            let status = status_from_info(hash(), &info, &json!([])).unwrap();
            assert_eq!(status.stopped, stopped, "{state}");
            assert_eq!(status.phase, phase, "{state}");
            assert_eq!(status.peers, 3);
            assert_eq!(status.speed, 42);
        }
        let no_metadata = json!({ "state": "metaDL", "has_metadata": false });
        assert_eq!(
            status_from_info(hash(), &no_metadata, &json!([]))
                .unwrap()
                .phase,
            TorrentPhase::Metadata
        );
    }

    #[test]
    fn qbit_piece_states_table() {
        let tor = layout(4, &[("a.mkv", 8)]);
        let chosen = tor.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
        let Availability::Pieces(map) = piece_availability(&json!([2, 1, 0]), &chosen).unwrap()
        else {
            panic!("expected pieces");
        };
        assert_eq!(map.readable_from(0, 7), 4);
        assert!(matches!(
            piece_availability(&json!([]), &chosen).unwrap(),
            Availability::Opaque { done: false }
        ));
        assert!(matches!(
            piece_availability(&json!([2]), &chosen),
            Err(BackendError::Unavailable(_))
        ));
    }

    #[test]
    fn qbit_file_status_table() {
        let files = json!([
            { "index": 0, "size": 100, "progress": 1.0, "priority": 0 },
            { "index": 1, "size": 100, "progress": 0.5, "priority": 7 },
            { "index": 2, "size": 100, "progress": 0.0, "priority": 1 }
        ]);
        let statuses = file_statuses(hash(), &files);
        assert!(!statuses[0].selected);
        assert!(statuses[0].done);
        assert_eq!(statuses[0].downloaded, 100);
        assert!(statuses[1].selected);
        assert!(!statuses[1].done);
        assert_eq!(statuses[1].downloaded, 50);
        assert!(statuses[2].selected);
    }

    #[test]
    fn qbit_foreign_torrent_table() {
        let ours = |category: &str| json!([{ "category": category }]);
        assert_eq!(
            ownership_from(&json!([]), "stremio-debrief").unwrap(),
            Ownership::Absent
        );
        assert_eq!(
            ownership_from(&ours("stremio-debrief"), "stremio-debrief").unwrap(),
            Ownership::Ours
        );
        assert_eq!(
            ownership_from(&ours(""), "stremio-debrief").unwrap(),
            Ownership::Foreign
        );
        assert_eq!(
            ownership_from(&ours("arr"), "stremio-debrief").unwrap(),
            Ownership::Foreign
        );
        assert_eq!(
            ownership_from(&ours("stremio-debrief-x"), "stremio-debrief").unwrap(),
            Ownership::Foreign
        );
    }

    #[test]
    fn qbit_add_form_table() {
        let tracker = Tracker::parse("http://tracker.example/announce").unwrap();
        let seed = WebSeed::parse("http://127.0.0.1:9000/seed").unwrap();
        let reference = TorrentRef {
            hash: hash(),
            choice: FileChoice::Exact(FileIdx::new(0)),
            trackers: vec![tracker.clone()],
            web_seeds: vec![seed.clone()],
            private: false,
            filename_hint: Some("movie.mkv".into()),
        };
        let form = AddForm::new(
            &reference,
            &TorrentSource::Magnet,
            std::path::Path::new("/cache"),
            "stremio-debrief",
        );
        assert_eq!(form.field("stopped"), Some("false"));
        assert_eq!(form.field("stopCondition"), Some("MetadataReceived"));
        assert_eq!(
            form.field("savepath"),
            Some("/cache/0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(form.field("category"), Some("stremio-debrief"));
        assert_eq!(form.field("tags"), Some("stremio-debrief"));
        assert_eq!(form.field("autoTMM"), Some("false"));
        assert_eq!(form.field("contentLayout"), Some("Original"));
        assert_eq!(form.field("sequentialDownload"), Some("true"));
        assert_eq!(form.field("firstLastPiecePrio"), Some("true"));
        assert_eq!(form.field("useDownloadPath"), Some("false"));
        assert_eq!(form.field("ratioLimit"), Some("-1"));
        assert_eq!(form.field("seedingTimeLimit"), Some("-1"));
        assert_eq!(form.field("inactiveSeedingTimeLimit"), Some("-1"));
        let parsed = parse_magnet(form.magnet.as_deref().unwrap()).unwrap();
        assert_eq!(parsed.hash, reference.hash);
        assert_eq!(parsed.trackers, vec![tracker]);
        assert_eq!(parsed.web_seeds, vec![seed]);
        assert!(form.torrent.is_none());

        let form = AddForm::new(
            &reference,
            &TorrentSource::File(vec![1, 2, 3]),
            std::path::Path::new("/cache"),
            "stremio-debrief",
        );
        assert_eq!(form.field("stopped"), Some("true"));
        assert_eq!(form.field("stopCondition"), None);
        assert_eq!(form.torrent.as_deref(), Some(&[1u8, 2, 3][..]));
        assert!(form.magnet.is_none());
    }

    #[test]
    fn qbit_trackers_filter_table() {
        let trackers = json!([
            { "url": "** [DHT] **", "tier": -1 },
            { "url": "** [PeX] **", "tier": -1 },
            { "url": "http://tracker.example/announce", "tier": 0 }
        ]);
        let seeds = json!([{ "url": "http://127.0.0.1:9000/seed" }]);
        let tracker = Tracker::parse("http://tracker.example/announce").unwrap();
        let duplicate = Tracker::parse("http://other.example/announce").unwrap();
        let seed = WebSeed::parse("http://127.0.0.1:9000/seed").unwrap();
        let new_seed = WebSeed::parse("http://127.0.0.1:9000/other").unwrap();
        let (missing_trackers, missing_seeds) = missing_peers(
            &trackers,
            &seeds,
            &[tracker, duplicate],
            &[seed, new_seed],
            false,
        );
        assert_eq!(
            missing_trackers,
            vec!["http://other.example/announce".to_string()]
        );
        assert_eq!(
            missing_seeds,
            vec!["http://127.0.0.1:9000/other".to_string()]
        );
        let (private_trackers, _) = missing_peers(
            &trackers,
            &seeds,
            &[Tracker::parse("http://other.example/announce").unwrap()],
            &[],
            true,
        );
        assert!(private_trackers.is_empty());
    }

    #[tokio::test]
    async fn qbit_locate_table() {
        let dir = tempfile::tempdir().unwrap();
        let backend = QbitBackend::new(
            Url::parse("http://127.0.0.1:1").unwrap(),
            None,
            String::new(),
            None,
            dir.path().to_path_buf(),
        );
        let r = BackendRef::new(hash());
        let tor = layout(4, &[("file.mkv", 8)]);
        let chosen = tor.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
        let root = dir.path().join(hash().to_string());
        tokio::fs::create_dir_all(&root).await.unwrap();
        let complete = root.join("file.mkv");
        tokio::fs::write(&complete, b"x").await.unwrap();
        let Locator::LocalPath(path) = backend.locate(&r, &chosen).await.unwrap() else {
            panic!("expected a local path");
        };
        assert_eq!(path, complete);
        tokio::fs::remove_file(&complete).await.unwrap();
        let incomplete = root.join("file.mkv.!qB");
        tokio::fs::write(&incomplete, b"x").await.unwrap();
        let Locator::LocalPath(path) = backend.locate(&r, &chosen).await.unwrap() else {
            panic!("expected a local path");
        };
        assert_eq!(path, incomplete);
        tokio::fs::remove_file(&incomplete).await.unwrap();
        let Locator::LocalPath(path) = backend.locate(&r, &chosen).await.unwrap() else {
            panic!("expected a local path");
        };
        assert_eq!(path, complete);
    }

    #[tokio::test]
    async fn qbit_network_error_hides_url_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let backend = QbitBackend::new(
            Url::parse("http://127.0.0.1:1/?apikey=super-secret").unwrap(),
            None,
            String::new(),
            None,
            dir.path().to_path_buf(),
        );
        let error = backend.status().await.unwrap_err();
        let message = error.to_string();
        assert!(!message.contains("super-secret"), "{message}");
        assert!(!message.contains("apikey"), "{message}");
    }
}
