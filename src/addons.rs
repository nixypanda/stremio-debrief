use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::core::prefetch::{Meta, MetaVideo};
use crate::core::stremio::{
    AddonManifest, ContentRef, ManifestUrl, RawFileIdx, RawStreamFields, ResourceScope, SourceId,
    StreamAddonUrl, StreamCandidate, StreamExtras, StreamTarget, StremioType, classify,
};
use crate::core::torrent::{FileChoice, MetaInfo, TorrentRef, parse_torrent_file};

const STREAM_TIMEOUT: Duration = Duration::from_secs(15);
const META_TIMEOUT: Duration = Duration::from_secs(15);
const TORRENT_TIMEOUT: Duration = Duration::from_secs(8);
const TORRENT_LIMIT: usize = 16 * 1024 * 1024;

pub struct Addons {
    client: reqwest::Client,
    state_dir: PathBuf,
    sources: Vec<StreamAddonUrl>,
    metadata_source: Option<ManifestUrl>,
}

impl Addons {
    pub fn new(
        client: reqwest::Client,
        state_dir: PathBuf,
        sources: Vec<StreamAddonUrl>,
        metadata_source: Option<ManifestUrl>,
    ) -> Self {
        Self {
            client,
            state_dir,
            sources,
            metadata_source,
        }
    }

    pub fn configured_manifests(&self) -> Vec<(SourceId, AddonManifest)> {
        let mut manifests: Vec<(SourceId, AddonManifest)> = Vec::new();
        for source in &self.sources {
            let id = source_id(source);
            if manifests.iter().any(|(seen, _)| *seen == id) {
                continue;
            }
            manifests.push((id, source.manifest.clone()));
        }
        manifests
    }

    pub async fn streams(&self, content: &ContentRef) -> Vec<(SourceId, Vec<StreamCandidate>)> {
        let mut tasks = Vec::new();
        for source in self
            .sources
            .iter()
            .filter(|source| source.manifest.serves_streams(content))
        {
            let id = source_id(source);
            let name = source.manifest.name.clone();
            let client = self.client.clone();
            let state_dir = self.state_dir.clone();
            let source = source.clone();
            let content = content.clone();
            tasks.push((
                id,
                name,
                tokio::spawn(
                    async move { fetch_streams(client, state_dir, source, content).await },
                ),
            ));
        }
        let mut listings = Vec::new();
        for (id, name, task) in tasks {
            match task.await {
                Ok(Ok(candidates)) => listings.push((id, candidates)),
                Ok(Err(error)) => {
                    tracing::warn!(source = %name, %error, "addon source unavailable")
                }
                Err(_) => tracing::warn!(source = %name, "addon source failed"),
            }
        }
        listings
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
        let value: Value = response.json().await.map_err(|_| AddonError::Invalid)?;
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
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop();
        segments.push(resource);
        segments.push(kind);
        segments.push(&format!("{id}.json"));
    }
    Some(url)
}

fn request_error(error: reqwest::Error) -> AddonError {
    AddonError::Failed(error.without_url().to_string())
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
    let value: Value = response.json().await.map_err(|_| AddonError::Invalid)?;
    let raw_streams = value
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let id = source_id(&source);
    let mut candidates = Vec::new();
    for raw in raw_streams {
        if let Some(candidate) =
            convert_stream(&client, &state_dir, &id, &source.manifest.name, raw).await
        {
            candidates.push(candidate);
        }
    }
    Ok(candidates)
}

async fn convert_stream(
    client: &reqwest::Client,
    state_dir: &Path,
    source: &SourceId,
    source_name: &str,
    raw: Value,
) -> Option<StreamCandidate> {
    let stream: RawStream = serde_json::from_value(raw).ok()?;
    let fields = stream.fields();
    let torrent = match classify(&fields) {
        StreamTarget::Torrent(torrent) => torrent,
        StreamTarget::TorrentFile { url, file, extra } => {
            let meta = match download_torrent(client, state_dir, &url, &extra.proxy_headers).await {
                Ok(meta) => meta,
                Err(error) => {
                    tracing::debug!(source = %source_name, %error, "stream torrent skipped");
                    return None;
                }
            };
            torrent_from_file(&meta, file, &extra)
        }
        StreamTarget::Unsupported => return None,
    };
    Some(StreamCandidate {
        source: source.clone(),
        torrent,
        label: fields
            .name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| source_name.to_string()),
        description: fields
            .description
            .or(fields.title)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| source_name.to_string()),
        binge_group: fields.binge_group,
        video_hash: fields.video_hash,
        video_size: fields.video_size,
        subtitles: fields.subtitles,
    })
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

async fn download_torrent(
    client: &reqwest::Client,
    state_dir: &Path,
    url: &Url,
    proxy_headers: &[(String, String)],
) -> Result<MetaInfo, AddonError> {
    let mut request = client.get(url.clone()).timeout(TORRENT_TIMEOUT);
    for (name, value) in proxy_headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let mut response = request.send().await.map_err(request_error)?;
    if !response.status().is_success() {
        return Err(AddonError::Failed(format!("HTTP {}", response.status())));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if bytes.len() + chunk.len() > TORRENT_LIMIT {
            return Err(AddonError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let meta = parse_torrent_file(&bytes).map_err(|_| AddonError::Invalid)?;
    store_torrent(state_dir, &meta, &bytes).await?;
    Ok(meta)
}

async fn store_torrent(state_dir: &Path, meta: &MetaInfo, bytes: &[u8]) -> Result<(), AddonError> {
    let path = state_dir
        .join("torrents")
        .join(format!("{}.torrent", meta.hash));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&path)
        .await
        .map_err(|_| AddonError::Failed("cannot store torrent".to_string()))?;
    file.write_all(bytes)
        .await
        .map_err(|_| AddonError::Failed("cannot store torrent".to_string()))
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

fn parse_video(value: &Value) -> Option<MetaVideo> {
    Some(MetaVideo {
        id: value.get("id")?.as_str()?.to_string(),
        season: value.get("season").and_then(Value::as_i64),
        episode: value.get("episode").and_then(Value::as_i64),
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
