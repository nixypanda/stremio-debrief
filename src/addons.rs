use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

use crate::core::prefetch::{Meta, MetaVideo};
use crate::core::stremio::{
    AddonManifest, ContentRef, ManifestUrl, RawFileIdx, RawStreamFields, ResourceScope, SourceId,
    SourceLabel, StreamAddonUrl, StreamCandidate, StreamExtras, StreamTarget, StremioType,
    classify,
};
use crate::core::torrent::{FileChoice, MetaInfo, TorrentRef, parse_torrent_file};
use crate::stdx::encoding::encode_uri_component;

const STREAM_TIMEOUT: Duration = Duration::from_secs(15);
const META_TIMEOUT: Duration = Duration::from_secs(15);
const TORRENT_TIMEOUT: Duration = Duration::from_secs(8);
const TORRENT_LIMIT: usize = 16 * 1024 * 1024;
const STREAM_LIMIT: usize = 8 * 1024 * 1024;
const META_LIMIT: usize = 4 * 1024 * 1024;
const TORRENT_CONCURRENCY: usize = 8;
const TORRENT_PER_SOURCE: usize = 64;
const TORRENT_DEADLINE: Duration = Duration::from_secs(30);
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct Addons {
    client: reqwest::Client,
    state_dir: PathBuf,
    sources: Vec<StreamAddonUrl>,
    metadata_source: Option<ManifestUrl>,
}

impl Addons {
    pub fn new(
        state_dir: PathBuf,
        sources: Vec<StreamAddonUrl>,
        metadata_source: Option<ManifestUrl>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .referer(false)
            .build()
            .expect("a default HTTP client builds");
        Self {
            client,
            state_dir,
            sources,
            metadata_source,
        }
    }

    pub fn configured_manifests(&self) -> Vec<(Option<SourceId>, AddonManifest)> {
        self.sources
            .iter()
            .map(|source| {
                (
                    source
                        .manifest
                        .id
                        .as_ref()
                        .map(|id| SourceId::new(id.clone())),
                    source.manifest.clone(),
                )
            })
            .collect()
    }

    pub async fn streams(&self, content: &ContentRef) -> Vec<(SourceLabel, Vec<StreamCandidate>)> {
        let mut tasks = JoinSet::new();
        let mut listings: Vec<Option<(SourceLabel, Vec<StreamCandidate>)>> = Vec::new();
        for source in self
            .sources
            .iter()
            .filter(|source| source.manifest.serves_streams(content))
        {
            let index = listings.len();
            let label = SourceLabel {
                id: source_id(source),
                name: source.manifest.name.clone(),
            };
            listings.push(None);
            let client = self.client.clone();
            let state_dir = self.state_dir.clone();
            let source = source.clone();
            let content = content.clone();
            tasks.spawn(async move {
                let result = fetch_streams(client, state_dir, source, content).await;
                (index, label, result)
            });
        }
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, label, Ok(candidates))) => listings[index] = Some((label, candidates)),
                Ok((_, label, Err(error))) => {
                    tracing::warn!(source = %label.name, %error, "addon source unavailable")
                }
                Err(error) => tracing::warn!(%error, "addon source failed"),
            }
        }
        listings.into_iter().flatten().collect()
    }

    pub async fn meta(
        &self,
        source: &ManifestUrl,
        kind: &StremioType,
        id: &str,
    ) -> Result<Meta, AddonError> {
        let url = endpoint(source, "meta", kind.as_str(), id).ok_or(AddonError::Invalid)?;
        let response = self
            .client
            .get(url)
            .timeout(META_TIMEOUT)
            .send()
            .await
            .map_err(request_error)?;
        if !response.status().is_success() {
            return Err(AddonError::Failed(format!("HTTP {}", response.status())));
        }
        let body = read_limited(response, META_LIMIT).await?;
        let value: Value = serde_json::from_slice(&body).map_err(|_| AddonError::Invalid)?;
        if !value.is_object() {
            return Err(AddonError::Invalid);
        }
        Ok(parse_meta(&value))
    }

    pub async fn meta_sources(&self, kind: &StremioType, id: &str) -> Vec<ManifestUrl> {
        let mut sources = Vec::new();
        if let Some(source) = &self.metadata_source
            && metadata_manifest().serves_meta(kind, id)
        {
            sources.push(source.clone());
        }
        for source in &self.sources {
            if source.manifest.serves_meta(kind, id) {
                sources.push(source.url.clone());
            }
        }
        sources
    }

    pub async fn torrent(&self, url: &Url, extra: &StreamExtras) -> Result<MetaInfo, AddonError> {
        download_torrent(&self.client, &self.state_dir, url, &extra.proxy_headers).await
    }
}

fn source_id(source: &StreamAddonUrl) -> SourceId {
    match &source.manifest.id {
        Some(id) => SourceId::new(id.clone()),
        None => SourceId::new(source.manifest.name.clone()),
    }
}

fn metadata_manifest() -> AddonManifest {
    let types: Vec<StremioType> = ["series", "anime"]
        .iter()
        .filter_map(|raw| StremioType::parse(raw))
        .collect();
    AddonManifest {
        id: None,
        name: "Metadata".to_string(),
        stream: Vec::new(),
        meta: vec![ResourceScope {
            types: Some(types.clone()),
            id_prefixes: None,
        }],
        types,
        id_prefixes: None,
    }
}

fn endpoint(manifest: &ManifestUrl, resource: &str, kind: &str, id: &str) -> Option<Url> {
    let mut url = manifest.as_url().clone();
    let parent = url.path().strip_suffix("/manifest.json")?.to_string();
    url.set_path(&format!(
        "{parent}/{resource}/{}/{}.json",
        encode_uri_component(kind),
        encode_uri_component(id)
    ));
    Some(url)
}

fn request_error(error: reqwest::Error) -> AddonError {
    AddonError::Failed(error.without_url().to_string())
}

async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, AddonError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if bytes.len() + chunk.len() > limit {
            return Err(AddonError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn fetch_streams(
    client: reqwest::Client,
    state_dir: PathBuf,
    source: StreamAddonUrl,
    content: ContentRef,
) -> Result<Vec<StreamCandidate>, AddonError> {
    let url = endpoint(
        &source.url,
        "stream",
        content.kind.as_str(),
        &content.id.to_string(),
    )
    .ok_or(AddonError::Invalid)?;
    let response = client
        .get(url)
        .timeout(STREAM_TIMEOUT)
        .send()
        .await
        .map_err(request_error)?;
    if !response.status().is_success() {
        return Err(AddonError::Failed(format!("HTTP {}", response.status())));
    }
    let body = read_limited(response, STREAM_LIMIT).await?;
    let mut value: Value = serde_json::from_slice(&body).map_err(|_| AddonError::Invalid)?;
    if !value.is_object() {
        return Err(AddonError::Invalid);
    }
    let raw_streams = match value.get_mut("streams").map(Value::take) {
        Some(Value::Array(streams)) => streams,
        _ => Vec::new(),
    };
    let id = source_id(&source);
    let source_name = source.manifest.name.clone();
    let mut entries = Vec::new();
    for raw in raw_streams {
        let Some(stream) = RawStream::from_value(raw) else {
            continue;
        };
        let fields = stream.fields();
        match classify(&fields) {
            StreamTarget::Torrent(torrent) => {
                entries.push(Entry::Ready(candidate(
                    &id,
                    torrent,
                    CandidateText::new(&source_name, &fields),
                )));
            }
            StreamTarget::TorrentFile { url, file, extra } => entries.push(Entry::File {
                url,
                file,
                extra,
                text: CandidateText::new(&source_name, &fields),
            }),
            StreamTarget::Unsupported => {}
        }
    }

    let mut jobs = Vec::new();
    let mut slot_of_url: HashMap<Url, usize> = HashMap::new();
    for entry in &entries {
        let Entry::File { url, extra, .. } = entry else {
            continue;
        };
        if slot_of_url.contains_key(url) || jobs.len() >= TORRENT_PER_SOURCE {
            continue;
        }
        slot_of_url.insert(url.clone(), jobs.len());
        jobs.push(TorrentJob {
            url: url.clone(),
            proxy_headers: extra.proxy_headers.clone(),
        });
    }
    let fetched = fetch_torrents(client, state_dir, jobs).await;

    let mut candidates = Vec::new();
    for entry in entries {
        match entry {
            Entry::Ready(candidate) => candidates.push(candidate),
            Entry::File {
                url,
                file,
                extra,
                text,
            } => {
                if let Some(slot) = slot_of_url.get(&url)
                    && let Some(meta) = fetched.get(slot)
                {
                    candidates.push(candidate(&id, torrent_from_file(meta, file, &extra), text));
                }
            }
        }
    }
    Ok(candidates)
}

enum Entry {
    Ready(StreamCandidate),
    File {
        url: Url,
        file: FileChoice,
        extra: StreamExtras,
        text: CandidateText,
    },
}

struct CandidateText {
    label: String,
    description: String,
    binge_group: Option<String>,
    video_hash: Option<String>,
    video_size: Option<u64>,
    subtitles: Option<Value>,
}

impl CandidateText {
    fn new(source_name: &str, fields: &RawStreamFields) -> Self {
        let label = fields
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| source_name.to_string());
        let description = [fields.description.clone(), fields.title.clone()]
            .into_iter()
            .flatten()
            .find(|text| !text.is_empty())
            .unwrap_or_else(|| source_name.to_string());
        Self {
            label,
            description,
            binge_group: fields.binge_group.clone(),
            video_hash: fields.video_hash.clone(),
            video_size: fields.video_size,
            subtitles: fields.subtitles.clone(),
        }
    }
}

fn candidate(source: &SourceId, torrent: TorrentRef, text: CandidateText) -> StreamCandidate {
    StreamCandidate {
        source: source.clone(),
        torrent,
        label: text.label,
        description: text.description,
        binge_group: text.binge_group,
        video_hash: text.video_hash,
        video_size: text.video_size,
        subtitles: text.subtitles,
    }
}

struct TorrentJob {
    url: Url,
    proxy_headers: Vec<(String, String)>,
}

async fn fetch_torrents(
    client: reqwest::Client,
    state_dir: PathBuf,
    jobs: Vec<TorrentJob>,
) -> HashMap<usize, MetaInfo> {
    let mut fetched = HashMap::new();
    if jobs.is_empty() {
        return fetched;
    }
    let semaphore = Arc::new(Semaphore::new(TORRENT_CONCURRENCY));
    let mut tasks = JoinSet::new();
    for (slot, job) in jobs.into_iter().enumerate() {
        let client = client.clone();
        let state_dir = state_dir.clone();
        let semaphore = semaphore.clone();
        tasks.spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return (slot, None);
            };
            let result = download_torrent(&client, &state_dir, &job.url, &job.proxy_headers).await;
            (slot, result.ok())
        });
    }
    let deadline = tokio::time::Instant::now() + TORRENT_DEADLINE;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, tasks.join_next()).await {
            Ok(Some(Ok((slot, Some(meta))))) => {
                fetched.insert(slot, meta);
            }
            Ok(Some(Ok(_))) | Ok(Some(Err(_))) => {}
            Ok(None) | Err(_) => break,
        }
    }
    fetched
}

fn torrent_from_file(meta: &MetaInfo, choice: FileChoice, extra: &StreamExtras) -> TorrentRef {
    let mut trackers = extra.trackers.clone();
    for tracker in &meta.trackers {
        if !trackers.contains(tracker) {
            trackers.push(tracker.clone());
        }
    }
    TorrentRef {
        hash: meta.hash,
        choice,
        trackers,
        web_seeds: meta.web_seeds.clone(),
        private: meta.private,
        filename_hint: extra
            .filename_hint
            .clone()
            .filter(|name| !name.is_empty())
            .or_else(|| (!meta.name.is_empty()).then(|| meta.name.clone())),
    }
}

fn forwardable(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !matches!(
        name.as_str(),
        "host"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | "expect"
            | "te"
            | "trailer"
            | "upgrade"
            | "keep-alive"
    ) && !name.starts_with("proxy-")
}

async fn download_torrent(
    client: &reqwest::Client,
    state_dir: &Path,
    url: &Url,
    proxy_headers: &[(String, String)],
) -> Result<MetaInfo, AddonError> {
    let mut request = client.get(url.clone()).timeout(TORRENT_TIMEOUT);
    for (name, value) in proxy_headers {
        if forwardable(name) {
            request = request.header(name.as_str(), value.as_str());
        }
    }
    let response = request.send().await.map_err(request_error)?;
    if !response.status().is_success() {
        return Err(AddonError::Failed(format!("HTTP {}", response.status())));
    }
    let bytes = read_limited(response, TORRENT_LIMIT).await?;
    let meta = parse_torrent_file(&bytes).map_err(|_| AddonError::Invalid)?;
    store_torrent(state_dir, &meta, &bytes).await?;
    Ok(meta)
}

fn store_error(error: std::io::Error) -> AddonError {
    AddonError::Failed(format!("cannot store torrent: {error}"))
}

async fn store_torrent(state_dir: &Path, meta: &MetaInfo, bytes: &[u8]) -> Result<(), AddonError> {
    let dir = state_dir.join("torrents");
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(&dir).await.map_err(store_error)?;
    let final_path = dir.join(format!("{}.torrent", meta.hash));
    let temp_path = dir.join(format!(
        ".{}.{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(error) = write_temp(&temp_path, bytes).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::rename(&temp_path, &final_path).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(store_error(error));
    }
    Ok(())
}

async fn write_temp(path: &Path, bytes: &[u8]) -> Result<(), AddonError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await.map_err(store_error)?;
    file.write_all(bytes).await.map_err(store_error)?;
    file.sync_all().await.map_err(store_error)
}

fn parse_meta(value: &Value) -> Meta {
    let meta = value.get("meta");
    let id = meta
        .and_then(|meta| meta.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let videos = meta
        .and_then(|meta| meta.get("videos"))
        .and_then(Value::as_array)
        .map(|videos| videos.iter().filter_map(parse_video).collect())
        .unwrap_or_default();
    Meta { id, videos }
}

fn safe_integer(value: Option<i64>) -> Option<i64> {
    value.filter(|number| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(number))
}

fn parse_video(value: &Value) -> Option<MetaVideo> {
    Some(MetaVideo {
        id: value.get("id")?.as_str()?.to_string(),
        season: safe_integer(value.get("season").and_then(Value::as_i64)),
        episode: safe_integer(value.get("episode").and_then(Value::as_i64)),
    })
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct RawStream {
    #[serde(rename = "infoHash")]
    info_hash: Option<Value>,
    #[serde(rename = "fileIdx")]
    file_idx: Option<Value>,
    url: Option<Value>,
    #[serde(rename = "torrentUrl")]
    torrent_url: Option<Value>,
    sources: Option<Value>,
    name: Option<Value>,
    description: Option<Value>,
    title: Option<Value>,
    subtitles: Option<Value>,
    #[serde(rename = "behaviorHints")]
    behavior_hints: Option<Value>,
}

impl RawStream {
    fn from_value(value: Value) -> Option<Self> {
        if value.is_object() {
            serde_json::from_value(value).ok()
        } else {
            None
        }
    }

    fn fields(&self) -> RawStreamFields {
        let hints = self.behavior_hints.as_ref();
        RawStreamFields {
            info_hash: text(&self.info_hash),
            file_idx: file_idx(self.file_idx.as_ref()),
            url: text(&self.url),
            torrent_url: text(&self.torrent_url),
            sources: string_list(&self.sources),
            filename: hint(hints, "filename"),
            proxy_headers: proxy_headers(hints),
            name: text(&self.name),
            description: text(&self.description),
            title: text(&self.title),
            subtitles: self.subtitles.clone(),
            binge_group: hint(hints, "bingeGroup"),
            video_hash: hint(hints, "videoHash"),
            video_size: hints
                .and_then(|hints| hints.get("videoSize"))
                .and_then(Value::as_u64),
        }
    }
}

fn text(value: &Option<Value>) -> Option<String> {
    value.as_ref().and_then(Value::as_str).map(str::to_string)
}

fn string_list(value: &Option<Value>) -> Vec<String> {
    value
        .as_ref()
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn hint(hints: Option<&Value>, key: &str) -> Option<String> {
    hints
        .and_then(|hints| hints.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn proxy_headers(hints: Option<&Value>) -> Vec<(String, String)> {
    hints
        .and_then(|hints| hints.get("proxyHeaders"))
        .and_then(|headers| headers.get("request"))
        .and_then(Value::as_object)
        .map(|headers| {
            headers
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .as_str()
                        .map(|value| (name.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn json_integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let float = value.as_f64()?;
        (float.fract() == 0.0 && float >= i64::MIN as f64 && float < i64::MAX as f64)
            .then_some(float as i64)
    })
}

fn file_idx(value: Option<&Value>) -> RawFileIdx {
    match value {
        None | Some(Value::Null) => RawFileIdx::Absent,
        Some(value) => match json_integer(value) {
            Some(number) => RawFileIdx::Number(number),
            None => RawFileIdx::Invalid,
        },
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AddonError {
    #[error("{0}")]
    Failed(String),
    #[error("addon response too large")]
    TooLarge,
    #[error("invalid addon response")]
    Invalid,
}
