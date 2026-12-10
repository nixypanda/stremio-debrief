use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use url::Url;

use crate::core::cache::Origin;
use crate::core::torrent::{ByteLen, FileChoice, FileIdx, InfoHash, TorrentRef, Tracker, WebSeed};

pub const CACHE_NAME: &str = "Stremio Debrief";
pub const CACHED_LABEL: &str = "Cached";
pub const CACHED_MARK: &str = "✓";
pub const DOWNLOAD_MARK: &str = "↓";
pub const CACHE_BINGE_PREFIX: &str = "debrief-";

const MAX_LINK_LEN: usize = 16384;
const DEFAULT_TYPES: [&str; 4] = ["movie", "series", "anime", "other"];
const DEBRID_KEYS: [&str; 9] = [
    "realdebrid",
    "alldebrid",
    "premiumize",
    "debridlink",
    "easydebrid",
    "offcloud",
    "putio",
    "torbox",
    "debridoptions",
];

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn uri_unescaped(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

pub fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if uri_unescaped(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX_UPPER[usize::from(byte >> 4)]));
            out.push(char::from(HEX_UPPER[usize::from(byte & 0x0f)]));
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StremioType(String);

impl StremioType {
    pub fn parse(raw: &str) -> Option<Self> {
        (!raw.is_empty() && !raw.chars().any(char::is_control)).then(|| Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_episodic(&self) -> bool {
        matches!(self.0.as_str(), "series" | "anime")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImdbId(String);

impl ImdbId {
    pub fn parse(raw: &str) -> Option<Self> {
        let digits = raw.strip_prefix("tt")?;
        (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Episode {
    pub series: ImdbId,
    pub season: u32,
    pub number: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ContentId {
    Movie(ImdbId),
    Episode(Episode),
    Other(String),
}

fn u32_segment(raw: &str) -> Option<u32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>()
        .ok()
        .filter(|value| value.to_string() == raw)
}

impl ContentId {
    fn from_raw(raw: &str) -> Self {
        let mut parts = raw.split(':');
        let Some(series) = ImdbId::parse(parts.next().unwrap_or_default()) else {
            return Self::Other(raw.to_string());
        };
        let rest: Vec<&str> = parts.collect();
        match rest.as_slice() {
            [] => Self::Movie(series),
            [season, number] => match (u32_segment(season), u32_segment(number)) {
                (Some(season), Some(number)) => Self::Episode(Episode {
                    series,
                    season,
                    number,
                }),
                _ => Self::Other(raw.to_string()),
            },
            _ => Self::Other(raw.to_string()),
        }
    }
}

impl FromStr for ContentId {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::from_raw(s))
    }
}

impl fmt::Display for ContentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Movie(id) => f.write_str(id.as_str()),
            Self::Episode(episode) => write!(
                f,
                "{}:{}:{}",
                episode.series.as_str(),
                episode.season,
                episode.number
            ),
            Self::Other(raw) => f.write_str(raw),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentRef {
    pub kind: StremioType,
    pub id: ContentId,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceId(String);

impl SourceId {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ManifestUrl(Url);

impl fmt::Debug for ManifestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManifestUrl")
            .field("scheme", &self.0.scheme())
            .field("host", &self.0.host_str())
            .finish()
    }
}

impl ManifestUrl {
    pub fn parse(raw: &str) -> Result<Self, AddonUrlError> {
        let url = Url::parse(raw).map_err(|_| AddonUrlError::InvalidUrl)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(AddonUrlError::InvalidUrl);
        }
        if !url.path().ends_with("/manifest.json") {
            return Err(AddonUrlError::NotManifest);
        }
        Ok(Self(url))
    }

    pub fn as_url(&self) -> &Url {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddonFlavor {
    Torrentio { stripped: Vec<String> },
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamAddonUrl {
    pub url: ManifestUrl,
    pub flavor: AddonFlavor,
    pub manifest: AddonManifest,
}

impl StreamAddonUrl {
    pub fn parse(raw: &str) -> Result<Self, AddonUrlError> {
        let mut url = ManifestUrl::parse(raw)?;
        let flavor = if url
            .0
            .host_str()
            .is_some_and(|host| host.trim_end_matches('.') == "torrentio.strem.fun")
        {
            AddonFlavor::Torrentio {
                stripped: strip_debrid(&mut url.0),
            }
        } else {
            AddonFlavor::Generic
        };
        Ok(Self {
            url,
            flavor,
            manifest: AddonManifest::default_stream(),
        })
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

fn percent_decode(mut raw: Vec<u8>) -> Vec<u8> {
    for _ in 0..8 {
        let mut out = Vec::with_capacity(raw.len());
        let mut index = 0;
        while let Some(&byte) = raw.get(index) {
            if byte == b'%'
                && let (Some(high), Some(low)) = (
                    raw.get(index + 1).copied().and_then(hex_value),
                    raw.get(index + 2).copied().and_then(hex_value),
                )
            {
                out.push(high << 4 | low);
                index += 3;
            } else {
                out.push(byte);
                index += 1;
            }
        }
        if out == raw {
            return out;
        }
        raw = out;
    }
    raw
}

fn strip_options(raw: &str, separator: u8) -> (String, Vec<String>) {
    let decoded = percent_decode(raw.as_bytes().to_vec());
    let mut kept: Vec<Vec<u8>> = Vec::new();
    let mut stripped = Vec::new();
    for option in decoded.split(|byte| *byte == separator) {
        if option.is_empty() {
            continue;
        }
        let key = option
            .split(|byte| *byte == b'=')
            .next()
            .unwrap_or_default();
        let key = String::from_utf8_lossy(key).to_ascii_lowercase();
        if option.contains(&b'=') && DEBRID_KEYS.contains(&key.as_str()) {
            stripped.push(key);
        } else {
            kept.push(option.to_vec());
        }
    }
    let joined = kept.join(&[separator][..]);
    (String::from_utf8_lossy(&joined).into_owned(), stripped)
}

fn strip_debrid(url: &mut Url) -> Vec<String> {
    let mut stripped = Vec::new();
    let segments: Vec<String> = url
        .path_segments()
        .map(|segments| segments.map(str::to_string).collect())
        .unwrap_or_default();
    if segments.len() >= 2 {
        let (kept, removed) = strip_options(&segments[0], b'|');
        if !removed.is_empty() {
            stripped.extend(removed);
            let tail = segments[1..].join("/");
            let path = if kept.is_empty() {
                format!("/{tail}")
            } else {
                format!("/{kept}/{tail}")
            };
            url.set_path(&path);
        }
    }
    let query = url.query().map(str::to_string);
    if let Some(query) = query {
        let (kept, removed) = strip_options(&query, b'&');
        if !removed.is_empty() {
            stripped.extend(removed);
            url.set_query((!kept.is_empty()).then_some(kept.as_str()));
        }
    }
    let fragment = url.fragment().map(str::to_string);
    if let Some(fragment) = fragment {
        let (kept, removed) = strip_options(&fragment, b'&');
        if !removed.is_empty() {
            stripped.extend(removed);
            url.set_fragment((!kept.is_empty()).then_some(kept.as_str()));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    stripped
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonManifest {
    pub id: Option<String>,
    pub name: String,
    pub stream: Vec<ResourceScope>,
    pub meta: Vec<ResourceScope>,
    pub types: Vec<StremioType>,
    pub id_prefixes: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceScope {
    pub types: Option<Vec<StremioType>>,
    pub id_prefixes: Option<Vec<String>>,
}

impl AddonManifest {
    pub fn default_stream() -> Self {
        let types: Vec<StremioType> = DEFAULT_TYPES
            .iter()
            .filter_map(|raw| StremioType::parse(raw))
            .collect();
        Self {
            id: None,
            name: "Torrent".to_string(),
            stream: vec![ResourceScope {
                types: Some(types.clone()),
                id_prefixes: None,
            }],
            meta: Vec::new(),
            types,
            id_prefixes: None,
        }
    }

    pub fn serves_streams(&self, c: &ContentRef) -> bool {
        serves(&self.stream, &c.kind, &c.id.to_string())
    }

    pub fn serves_meta(&self, kind: &StremioType, id: &str) -> bool {
        serves(&self.meta, kind, id)
    }
}

fn serves(scopes: &[ResourceScope], kind: &StremioType, id: &str) -> bool {
    scopes.iter().any(|scope| {
        scope
            .types
            .as_ref()
            .is_none_or(|types| types.contains(kind))
            && scope
                .id_prefixes
                .as_ref()
                .is_none_or(|prefixes| prefixes.iter().any(|prefix| id.starts_with(prefix)))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamTarget {
    Torrent(TorrentRef),
    TorrentFile {
        url: Url,
        file: FileChoice,
        extra: StreamExtras,
    },
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamExtras {
    pub proxy_headers: Vec<(String, String)>,
    pub filename_hint: Option<String>,
    pub trackers: Vec<Tracker>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RawFileIdx {
    #[default]
    Absent,
    Number(i64),
    Invalid,
}

#[derive(Clone, Debug, Default)]
pub struct RawStreamFields {
    pub info_hash: Option<String>,
    pub file_idx: RawFileIdx,
    pub url: Option<String>,
    pub torrent_url: Option<String>,
    pub sources: Vec<String>,
    pub filename: Option<String>,
    pub proxy_headers: Vec<(String, String)>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub title: Option<String>,
    pub subtitles: Option<serde_json::Value>,
    pub binge_group: Option<String>,
    pub video_hash: Option<String>,
    pub video_size: Option<u64>,
}

fn is_magnet(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("magnet:") || lower.starts_with("stream-magnet:")
}

fn source_trackers(sources: &[String]) -> Vec<Tracker> {
    let mut trackers = Vec::new();
    for source in sources {
        if let Some(raw) = source.strip_prefix("tracker:")
            && let Some(tracker) = Tracker::parse(raw)
            && !trackers.contains(&tracker)
        {
            trackers.push(tracker);
        }
    }
    trackers
}

pub fn classify(raw: &RawStreamFields) -> StreamTarget {
    let choice = match raw.file_idx {
        RawFileIdx::Invalid => return StreamTarget::Unsupported,
        RawFileIdx::Absent => FileChoice::LargestVideo,
        RawFileIdx::Number(idx) => match u32::try_from(idx) {
            Ok(idx) => FileChoice::Exact(FileIdx::new(idx)),
            Err(_) => return StreamTarget::Unsupported,
        },
    };
    let mut trackers = source_trackers(&raw.sources);
    if let Some(infohash) = raw.info_hash.as_deref()
        && let Ok(hash) = infohash.parse::<InfoHash>()
    {
        return StreamTarget::Torrent(TorrentRef {
            hash,
            choice,
            trackers,
            web_seeds: Vec::new(),
            private: false,
            filename_hint: raw.filename.clone().and_then(non_empty_owned),
        });
    }
    if let Some(link) = raw.url.as_deref()
        && is_magnet(link)
    {
        let Ok(parts) = crate::core::torrent::parse_magnet(link) else {
            return StreamTarget::Unsupported;
        };
        for tracker in parts.trackers {
            if !trackers.contains(&tracker) {
                trackers.push(tracker);
            }
        }
        return StreamTarget::Torrent(TorrentRef {
            hash: parts.hash,
            choice,
            trackers,
            web_seeds: parts.web_seeds,
            private: parts.private,
            filename_hint: raw
                .filename
                .clone()
                .and_then(non_empty_owned)
                .or_else(|| parts.filename_hint.and_then(non_empty_owned)),
        });
    }
    let chosen = raw
        .torrent_url
        .as_deref()
        .filter(|link| !link.is_empty())
        .map(|link| (link, true))
        .or_else(|| raw.url.as_deref().map(|link| (link, false)));
    let Some((link, explicit)) = chosen else {
        return StreamTarget::Unsupported;
    };
    let Ok(url) = Url::parse(link) else {
        return StreamTarget::Unsupported;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return StreamTarget::Unsupported;
    }
    if !explicit && !url.path().to_ascii_lowercase().ends_with(".torrent") {
        return StreamTarget::Unsupported;
    }
    StreamTarget::TorrentFile {
        url,
        file: choice,
        extra: StreamExtras {
            proxy_headers: raw.proxy_headers.clone(),
            filename_hint: raw.filename.clone().and_then(non_empty_owned),
            trackers,
        },
    }
}

#[derive(Clone, Debug)]
pub struct StreamCandidate {
    pub source: SourceId,
    pub torrent: TorrentRef,
    pub label: String,
    pub description: String,
    pub binge_group: Option<String>,
    pub video_hash: Option<String>,
    pub video_size: Option<u64>,
    pub subtitles: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    Cached,
    Downloadable,
}

#[derive(Clone, Debug)]
pub struct Offer {
    pub link: PlayDescriptor,
    pub freshness: Freshness,
    pub title: String,
    pub description: String,
    pub hints: OfferHints,
    pub subtitles: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Default)]
pub struct OfferHints {
    pub filename: Option<String>,
    pub binge_group: Option<String>,
    pub video_hash: Option<String>,
    pub video_size: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct CachedFileView {
    pub hash: InfoHash,
    pub idx: FileIdx,
    pub filename: String,
    pub len: ByteLen,
    pub source: SourceId,
    pub content: ContentRef,
    pub trackers: Vec<Tracker>,
    pub web_seeds: Vec<WebSeed>,
    pub private: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLabel {
    pub id: SourceId,
    pub name: String,
}

fn choice_key(choice: FileChoice) -> i64 {
    match choice {
        FileChoice::Exact(idx) => i64::from(idx.get()),
        FileChoice::LargestVideo => -1,
    }
}

fn non_empty(raw: &str) -> Option<&str> {
    (!raw.is_empty()).then_some(raw)
}

fn non_empty_owned(raw: String) -> Option<String> {
    (!raw.is_empty()).then_some(raw)
}

pub fn present(
    content: &ContentRef,
    cached: &[CachedFileView],
    per_source: Vec<(SourceLabel, Vec<StreamCandidate>)>,
) -> Vec<Offer> {
    let mut offers: Vec<Offer> = Vec::new();
    let mut seen: HashMap<(InfoHash, i64), usize> = HashMap::new();
    for file in cached.iter().filter(|file| file.content == *content) {
        seen.insert((file.hash, i64::from(file.idx.get())), offers.len());
        offers.push(Offer {
            link: PlayDescriptor {
                torrent: TorrentRef {
                    hash: file.hash,
                    choice: FileChoice::Exact(file.idx),
                    trackers: file.trackers.clone(),
                    web_seeds: file.web_seeds.clone(),
                    private: file.private,
                    filename_hint: Some(file.filename.clone()),
                },
                origin: Origin {
                    content: content.clone(),
                    source: file.source.clone(),
                },
            },
            freshness: Freshness::Cached,
            title: format!("{CACHE_NAME} {CACHED_MARK}\n{CACHED_LABEL}"),
            description: file.filename.clone(),
            hints: OfferHints {
                filename: Some(file.filename.clone()),
                binge_group: Some(format!("{CACHE_BINGE_PREFIX}stored")),
                video_hash: None,
                video_size: Some(file.len.get()),
            },
            subtitles: None,
        });
    }
    for (source, candidates) in per_source {
        for candidate in candidates {
            let key = (candidate.torrent.hash, choice_key(candidate.torrent.choice));
            if let Some(&index) = seen.get(&key) {
                offers[index].link.torrent.merge_peers(&candidate.torrent);
                continue;
            }
            let is_cached = cached.iter().any(|file| {
                file.hash == candidate.torrent.hash
                    && match candidate.torrent.choice {
                        FileChoice::Exact(idx) => file.idx == idx,
                        FileChoice::LargestVideo => true,
                    }
            });
            let mark = if is_cached {
                CACHED_MARK
            } else {
                DOWNLOAD_MARK
            };
            let binge_group = format!(
                "{CACHE_BINGE_PREFIX}{}",
                candidate
                    .binge_group
                    .as_deref()
                    .and_then(non_empty)
                    .unwrap_or(source.name.as_str())
            );
            let label = non_empty(&candidate.label).unwrap_or(source.name.as_str());
            let description = non_empty(&candidate.description)
                .unwrap_or(source.name.as_str())
                .to_string();
            let filename = candidate.torrent.filename_hint.clone();
            seen.insert(key, offers.len());
            offers.push(Offer {
                link: PlayDescriptor {
                    torrent: candidate.torrent,
                    origin: Origin {
                        content: content.clone(),
                        source: source.id.clone(),
                    },
                },
                freshness: if is_cached {
                    Freshness::Cached
                } else {
                    Freshness::Downloadable
                },
                title: format!("{CACHE_NAME} {mark}\n{label}"),
                description,
                hints: OfferHints {
                    filename,
                    binge_group: Some(binge_group),
                    video_hash: candidate.video_hash,
                    video_size: candidate.video_size,
                },
                subtitles: candidate.subtitles,
            });
        }
    }
    offers
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayDescriptor {
    pub torrent: TorrentRef,
    pub origin: Origin,
}

#[derive(Clone)]
pub struct PlayKey(Box<[u8]>);

impl PlayKey {
    pub fn new(bytes: impl Into<Box<[u8]>>) -> Self {
        Self(bytes.into())
    }

    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for PlayKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PlayKey(..)")
    }
}

fn sign(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

fn decode_base64_lenient(raw: &str) -> Result<Vec<u8>, LinkError> {
    let trimmed = raw.trim_end_matches('=');
    let normalized: Vec<u8> = trimmed
        .bytes()
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .collect();
    STANDARD_NO_PAD
        .decode(normalized)
        .map_err(|_| LinkError::Malformed)
}

#[derive(serde::Serialize)]
struct DescriptorJson<'a> {
    #[serde(rename = "infoHash")]
    info_hash: String,
    #[serde(rename = "fileIdx", skip_serializing_if = "Option::is_none")]
    file_idx: Option<u32>,
    sources: Vec<String>,
    #[serde(rename = "webSeeds", skip_serializing_if = "Option::is_none")]
    web_seeds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "is_false")]
    private: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<&'a str>,
    #[serde(rename = "type")]
    kind: &'a str,
    id: String,
    #[serde(rename = "sourceId")]
    source_id: &'a str,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl PlayDescriptor {
    pub fn encode(&self, key: &PlayKey) -> String {
        let torrent = &self.torrent;
        let json = DescriptorJson {
            info_hash: torrent.hash.to_string(),
            file_idx: match torrent.choice {
                FileChoice::Exact(idx) => Some(idx.get()),
                FileChoice::LargestVideo => None,
            },
            sources: torrent
                .trackers
                .iter()
                .map(|tracker| format!("tracker:{}", tracker.url()))
                .collect(),
            web_seeds: (!torrent.web_seeds.is_empty()).then(|| {
                torrent
                    .web_seeds
                    .iter()
                    .map(|seed| seed.url().to_string())
                    .collect()
            }),
            private: torrent.private,
            filename: torrent.filename_hint.as_deref(),
            kind: self.origin.content.kind.as_str(),
            id: self.origin.content.id.to_string(),
            source_id: self.origin.source.as_str(),
        };
        let payload =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json).expect("a descriptor serializes"));
        let signature = URL_SAFE_NO_PAD.encode(sign(key.bytes(), payload.as_bytes()));
        format!("{payload}.{signature}")
    }

    pub fn decode(s: &str, key: &PlayKey) -> Result<Self, LinkError> {
        if s.len() > MAX_LINK_LEN {
            return Err(LinkError::Malformed);
        }
        let Some((payload, rest)) = s.split_once('.') else {
            return Err(LinkError::BadSignature);
        };
        let signature = rest.split('.').next().unwrap_or_default();
        let expected = URL_SAFE_NO_PAD.encode(sign(key.bytes(), payload.as_bytes()));
        if expected.as_bytes().ct_eq(signature.as_bytes()).unwrap_u8() == 0 {
            return Err(LinkError::BadSignature);
        }
        let bytes = decode_base64_lenient(payload)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| LinkError::Malformed)?;
        let value: Value = serde_json::from_str(text).map_err(|_| LinkError::Malformed)?;
        if value.is_null() {
            return Err(LinkError::Malformed);
        }
        let raw_hash = value
            .get("infoHash")
            .and_then(Value::as_str)
            .ok_or(LinkError::BadTorrent)?;
        if raw_hash.len() != 40 || !raw_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(LinkError::BadTorrent);
        }
        let hash = raw_hash
            .parse::<InfoHash>()
            .map_err(|_| LinkError::BadTorrent)?;
        let choice = match value.get("fileIdx") {
            None | Some(Value::Null) => FileChoice::LargestVideo,
            Some(idx) => {
                let idx = idx.as_u64().ok_or(LinkError::BadTorrent)?;
                let idx = u32::try_from(idx).map_err(|_| LinkError::BadTorrent)?;
                FileChoice::Exact(FileIdx::new(idx))
            }
        };
        let mut trackers = Vec::new();
        if let Some(Value::Array(sources)) = value.get("sources") {
            for source in sources {
                if let Some(raw) = source.as_str().and_then(|s| s.strip_prefix("tracker:"))
                    && let Some(tracker) = Tracker::parse(raw)
                    && !trackers.contains(&tracker)
                {
                    trackers.push(tracker);
                }
            }
        }
        let mut web_seeds = Vec::new();
        if let Some(Value::Array(seeds)) = value.get("webSeeds") {
            for seed in seeds {
                if let Some(seed) = seed.as_str().and_then(WebSeed::parse)
                    && !web_seeds.contains(&seed)
                {
                    web_seeds.push(seed);
                }
            }
        }
        let private = value
            .get("private")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let filename_hint = value
            .get("filename")
            .and_then(Value::as_str)
            .filter(|filename| !filename.is_empty())
            .map(str::to_string);
        let source = value
            .get("sourceId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .and_then(StremioType::parse)
            .ok_or(LinkError::BadTorrent)?;
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or(LinkError::BadTorrent)?;
        Ok(Self {
            torrent: TorrentRef {
                hash,
                choice,
                trackers,
                web_seeds,
                private,
                filename_hint,
            },
            origin: Origin {
                content: ContentRef {
                    kind,
                    id: ContentId::from_raw(id),
                },
                source: SourceId::new(source),
            },
        })
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("invalid signature")]
    BadSignature,
    #[error("invalid torrent")]
    BadTorrent,
    #[error("malformed link")]
    Malformed,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddonUrlError {
    #[error("invalid URL")]
    InvalidUrl,
    #[error("not an addon manifest URL")]
    NotManifest,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const H: &str = "0123456789abcdef0123456789abcdef01234567";
    const HB: &str = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH";
    const F: &str = "ffffffffffffffffffffffffffffffffffffffff";
    const TOKEN: &str = "golden-token-0123456789abcdef";
    const GOLDEN: &str = include_str!("../../tests/it/fixtures/golden-link.txt");

    fn hash(raw: &str) -> InfoHash {
        raw.parse().unwrap()
    }

    fn repeated(raw: &str) -> InfoHash {
        hash(&raw.repeat(40))
    }

    fn tracker(raw: &str) -> Tracker {
        Tracker::parse(raw).unwrap()
    }

    fn kind(raw: &str) -> StremioType {
        StremioType::parse(raw).unwrap()
    }

    fn source(raw: &str) -> SourceId {
        SourceId::new(raw)
    }

    fn content(kind_raw: &str, id: &str) -> ContentRef {
        ContentRef {
            kind: kind(kind_raw),
            id: id.parse().unwrap(),
        }
    }

    fn torrent_ref(
        hash: InfoHash,
        choice: FileChoice,
        trackers: &[&str],
        seeds: &[&str],
        private: bool,
        filename: Option<&str>,
    ) -> TorrentRef {
        TorrentRef {
            hash,
            choice,
            trackers: trackers.iter().map(|raw| tracker(raw)).collect(),
            web_seeds: seeds
                .iter()
                .map(|raw| WebSeed::parse(raw).unwrap())
                .collect(),
            private,
            filename_hint: filename.map(str::to_string),
        }
    }

    fn key() -> PlayKey {
        PlayKey::new(TOKEN.as_bytes())
    }

    fn play_descriptor() -> PlayDescriptor {
        PlayDescriptor {
            torrent: torrent_ref(
                hash(H),
                FileChoice::Exact(FileIdx::new(3)),
                &[
                    "udp://tracker.example:6969/announce",
                    "https://tracker2.example/a",
                ],
                &["https://seed.example/file"],
                true,
                Some("Show S01E02 1080p.mkv"),
            ),
            origin: Origin {
                content: content("series", "tt1234567:1:2"),
                source: source("com.example.addon"),
            },
        }
    }

    fn payload_value(link: &str) -> Value {
        let payload = link.split('.').next().unwrap();
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
    }

    fn b64(bytes: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn sign_segment(payload: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(TOKEN.as_bytes()).unwrap();
        mac.update(payload.as_bytes());
        format!(
            "{payload}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }

    fn signed_json(value: Value) -> String {
        sign_segment(&b64(serde_json::to_vec(&value).unwrap().as_slice()))
    }

    fn signed_value(value: Value) -> String {
        let mut value = value;
        let object = value.as_object_mut().unwrap();
        object.entry("type".to_string()).or_insert(json!("series"));
        object.entry("id".to_string()).or_insert(json!("tt1:1:1"));
        object.entry("sourceId".to_string()).or_insert(json!("s"));
        signed_json(value)
    }

    #[test]
    fn s_content_id_table() {
        let cases: &[(&str, &str)] = &[
            ("tt123", "movie"),
            ("tt123:1:4", "episode"),
            ("tt123:0:0", "episode"),
            ("tt0:0:0", "episode"),
            ("tt123:1:4:5", "other"),
            ("tt123:1", "other"),
            ("kitsu:42:1", "other"),
            ("tt", "other"),
            ("tt123x", "other"),
            ("", "other"),
            ("TT123:1:4", "other"),
            ("tt123:-1:4", "other"),
            ("tt123:1.5:4", "other"),
            ("tt123: 1:4", "other"),
            ("tt123:01:04", "other"),
            ("tt123:4294967296:1", "other"),
            ("tt99999999999999999999:1:1", "episode"),
        ];
        for (raw, expected) in cases {
            let id: ContentId = raw.parse().unwrap();
            assert_eq!(id.to_string(), *raw, "{raw:?}");
            let actual = match &id {
                ContentId::Movie(_) => "movie",
                ContentId::Episode(_) => "episode",
                ContentId::Other(_) => "other",
            };
            assert_eq!(actual, *expected, "{raw:?}");
        }
    }

    #[test]
    fn s_type_table() {
        let cases: &[(&str, Option<&str>)] = &[
            ("", None),
            ("movie", Some("movie")),
            ("TV", Some("TV")),
            ("anime.series", Some("anime.series")),
            ("a b", Some("a b")),
            ("bad\nkind", None),
            ("bad\u{7f}", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                StremioType::parse(raw).map(|kind| kind.as_str().to_string()),
                expected.map(str::to_string),
                "{raw:?}"
            );
        }
        assert!(kind("anime").is_episodic());
        assert!(kind("series").is_episodic());
        assert!(!kind("movie").is_episodic());
        assert!(!kind("TV").is_episodic());
    }

    #[test]
    #[rustfmt::skip]
    fn s_addon_url_table() {
        type Expected = Result<(&'static str, Option<&'static str>, Option<&'static str>, &'static [&'static str]), AddonUrlError>;
        let cases: &[(&str, Expected)] = &[
            ("https://example.com/manifest.json", Ok(("/manifest.json", None, None, &[]))),
            ("https://example.com/manifest.json?x=1", Ok(("/manifest.json", Some("x=1"), None, &[]))),
            ("https://example.com/xmanifest.json", Err(AddonUrlError::NotManifest)),
            ("not a url", Err(AddonUrlError::InvalidUrl)),
            ("ftp://example.com/manifest.json", Err(AddonUrlError::InvalidUrl)),
            ("https://example.com/manifest.json/", Err(AddonUrlError::NotManifest)),
            ("https://example.com/stremio/v1", Err(AddonUrlError::NotManifest)),
            ("https://example.com/", Err(AddonUrlError::NotManifest)),
            ("https://torrentio.strem.fun/manifest.json", Ok(("/manifest.json", None, None, &[]))),
            ("https://torrentio.strem.fun./realdebrid=K/manifest.json", Ok(("/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid=ABC/manifest.json", Ok(("/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid=ABC|sort=qualitysize/manifest.json", Ok(("/sort=qualitysize/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/sort=qualitysize|realdebrid=ABC|language=english/manifest.json", Ok(("/sort=qualitysize|language=english/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/alldebrid=K|premiumize=K|debridlink=K|easydebrid=K|offcloud=K|putio=K|torbox=K|debridoptions=x|realdebrid=K/manifest.json", Ok(("/manifest.json", None, None, &["alldebrid", "premiumize", "debridlink", "easydebrid", "offcloud", "putio", "torbox", "debridoptions", "realdebrid"]))),
            ("https://torrentio.strem.fun/debridoptions=nosort|sort=qualitysize/manifest.json", Ok(("/sort=qualitysize/manifest.json", None, None, &["debridoptions"]))),
            ("https://torrentio.strem.fun/realdebridx=ABC/manifest.json", Ok(("/realdebridx=ABC/manifest.json", None, None, &[]))),
            ("https://torrentio.strem.fun/RealDebrid=ABC/manifest.json", Ok(("/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid/manifest.json", Ok(("/realdebrid/manifest.json", None, None, &[]))),
            ("https://example.com/realdebrid=ABC/manifest.json", Ok(("/realdebrid=ABC/manifest.json", None, None, &[]))),
            ("https://torrentio.strem.fun.evil.com/realdebrid=K/manifest.json", Ok(("/realdebrid=K/manifest.json", None, None, &[]))),
            ("https://eu.torrentio.strem.fun/realdebrid=K/manifest.json", Ok(("/realdebrid=K/manifest.json", None, None, &[]))),
            ("https://torrentio.strem.fun/realdebrid%3DK%7Csort%3Dqualitysize/manifest.json", Ok(("/sort=qualitysize/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid%253DK%257Csort%253Dx/manifest.json", Ok(("/sort=x/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid=K%FF|sort=x/manifest.json", Ok(("/sort=x/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid=K||sort=x/manifest.json", Ok(("/sort=x/manifest.json", None, None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/realdebrid=ABC|sort=qualitysize/manifest.json?x=1", Ok(("/sort=qualitysize/manifest.json", Some("x=1"), None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/sort=x/manifest.json?realdebrid=Q&y=2", Ok(("/sort=x/manifest.json", Some("y=2"), None, &["realdebrid"]))),
            ("https://torrentio.strem.fun/sort=x/manifest.json#realdebrid=Q&z=3", Ok(("/sort=x/manifest.json", None, Some("z=3"), &["realdebrid"]))),
            ("https://user:pass@torrentio.strem.fun/realdebrid=K/manifest.json", Ok(("/manifest.json", None, None, &["realdebrid"]))),
            ("http://torrentio.strem.fun/realdebrid=K/manifest.json", Ok(("/manifest.json", None, None, &["realdebrid"]))),
        ];
        for (raw, expected) in cases {
            match (StreamAddonUrl::parse(raw), expected) {
                (Ok(parsed), Ok((path, query, fragment, stripped))) => {
                    assert_eq!(parsed.url.as_url().path(), *path, "{raw}");
                    assert_eq!(parsed.url.as_url().query(), *query, "{raw}");
                    assert_eq!(parsed.url.as_url().fragment(), *fragment, "{raw}");
                    assert!(parsed.url.as_url().username().is_empty(), "{raw}");
                    assert!(parsed.url.as_url().password().is_none(), "{raw}");
                    let actual: Vec<&str> = match &parsed.flavor {
                        AddonFlavor::Torrentio { stripped } => stripped.iter().map(String::as_str).collect(),
                        AddonFlavor::Generic => Vec::new(),
                    };
                    assert_eq!(actual, *stripped, "{raw}");
                }
                (Err(error), Err(expected)) => assert_eq!(error, *expected, "{raw}"),
                (actual, expected) => panic!("{raw}: {actual:?} vs {expected:?}"),
            }
        }
        let default = StreamAddonUrl::parse("https://example.com/manifest.json").unwrap().manifest;
        assert_eq!((default.id, default.id_prefixes), (None, None), "AU-default");
        assert_eq!(default.name, "Torrent", "AU-default");
        let types = vec![kind("movie"), kind("series"), kind("anime"), kind("other")];
        assert_eq!(default.types, types, "AU-default");
        assert_eq!(default.stream, vec![ResourceScope { types: Some(types), id_prefixes: None }], "AU-default");
        assert!(default.meta.is_empty(), "AU-default");
    }

    #[test]
    fn s_manifest_url_debug() {
        let url = ManifestUrl::parse(
            "https://user:secret@example.com/addon-secret/manifest.json?token=TOPSECRET#FRAGSECRET",
        )
        .unwrap();
        let debug = format!("{url:?}");
        assert!(
            debug.contains("https") && debug.contains("example.com"),
            "{debug}"
        );
        for secret in ["user", "secret", "addon-secret", "TOPSECRET", "FRAGSECRET"] {
            assert!(!debug.contains(secret), "{debug}");
        }
        let addon = StreamAddonUrl::parse(
            "https://user:pass@torrentio.strem.fun/realdebrid=TOPSECRET|sort=x/manifest.json?realdebrid=TOPSECRET",
        )
        .unwrap();
        let debug = format!("{addon:?}");
        assert!(debug.contains("torrentio.strem.fun"), "{debug}");
        assert!(
            !debug.contains("TOPSECRET") && !debug.contains("pass"),
            "{debug}"
        );
    }

    fn scope(types: Option<&[&str]>, prefixes: Option<&[&str]>) -> ResourceScope {
        ResourceScope {
            types: types.map(|types| types.iter().map(|raw| kind(raw)).collect()),
            id_prefixes: prefixes
                .map(|prefixes| prefixes.iter().map(|raw| raw.to_string()).collect()),
        }
    }

    fn manifest(stream: Vec<ResourceScope>, meta: Vec<ResourceScope>) -> AddonManifest {
        AddonManifest {
            id: None,
            name: "x".to_string(),
            stream,
            meta,
            types: Vec::new(),
            id_prefixes: None,
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_serves_table() {
        let cases: Vec<(&str, AddonManifest, &str, &str, bool, bool)> = vec![
            ("SV1", manifest(vec![scope(Some(&["movie"]), None)], vec![]), "movie", "tt1", true, false),
            ("SV2", manifest(vec![scope(Some(&["movie"]), None)], vec![]), "series", "tt1", false, false),
            ("SV3", manifest(vec![scope(None, Some(&["tt"]))], vec![]), "series", "tt123:1:4", true, false),
            ("SV4", manifest(vec![scope(None, Some(&["tt"]))], vec![]), "series", "kitsu:1", false, false),
            ("SV5", manifest(vec![scope(Some(&[]), None)], vec![]), "movie", "tt1", false, false),
            ("SV6", manifest(vec![scope(None, Some(&[]))], vec![]), "movie", "tt1", false, false),
            ("SV7", manifest(vec![scope(Some(&["movie"]), None), scope(Some(&["anime"]), None)], vec![]), "anime", "x", true, false),
            ("SV8", manifest(vec![], vec![]), "movie", "tt1", false, false),
            ("SV9", manifest(vec![scope(None, Some(&[""]))], vec![]), "movie", "tt1", true, false),
            ("SV11", manifest(vec![], vec![scope(Some(&["series"]), None)]), "series", "tt1", false, true),
            ("SV12", manifest(vec![scope(Some(&["series"]), None)], vec![]), "series", "tt1", true, false),
        ];
        for (name, manifest, type_raw, id, streams, meta) in cases {
            let kind = kind(type_raw);
            let content = ContentRef { kind: kind.clone(), id: id.parse().unwrap() };
            assert_eq!(manifest.serves_streams(&content), streams, "{name}");
            assert_eq!(manifest.serves_meta(&kind, id), meta, "{name}");
        }
        let mut top_level = manifest(vec![scope(Some(&["series"]), Some(&["tt"]))], vec![]);
        top_level.types = vec![kind("movie")];
        assert!(top_level.serves_streams(&content("series", "tt1")), "SV10");
    }

    fn with(fields: impl FnOnce(&mut RawStreamFields)) -> RawStreamFields {
        let mut raw = RawStreamFields::default();
        fields(&mut raw);
        raw
    }

    fn pct(raw: &str) -> String {
        raw.replace('%', "%25")
            .replace(':', "%3A")
            .replace('/', "%2F")
    }

    fn magnet(hash: &str, trackers: &[&str], seeds: &[&str], dn: Option<&str>) -> String {
        let mut out = format!("magnet:?xt=urn:btih:{hash}");
        for tracker in trackers {
            out.push_str(&format!("&tr={}", pct(tracker)));
        }
        for seed in seeds {
            out.push_str(&format!("&ws={}", pct(seed)));
        }
        if let Some(dn) = dn {
            out.push_str(&format!("&dn={}", pct(dn)));
        }
        out
    }

    fn torrent(
        hash: InfoHash,
        choice: FileChoice,
        trackers: &[&str],
        seeds: &[&str],
        private: bool,
        filename: Option<&str>,
    ) -> StreamTarget {
        StreamTarget::Torrent(torrent_ref(
            hash, choice, trackers, seeds, private, filename,
        ))
    }

    fn file(
        url: &str,
        choice: FileChoice,
        trackers: &[&str],
        filename: Option<&str>,
        proxy: &[(&str, &str)],
    ) -> StreamTarget {
        StreamTarget::TorrentFile {
            url: Url::parse(url).unwrap(),
            file: choice,
            extra: StreamExtras {
                proxy_headers: proxy
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                filename_hint: filename.map(str::to_string),
                trackers: trackers.iter().map(|raw| tracker(raw)).collect(),
            },
        }
    }

    #[test]
    #[rustfmt::skip]
    fn s_classify_table() {
        let h = hash(H);
        let cases: Vec<(&str, RawStreamFields, StreamTarget)> = vec![
            ("CL1", with(|r| { r.file_idx = RawFileIdx::Number(-1); r.info_hash = Some(H.into()); }), StreamTarget::Unsupported),
            ("CL2", with(|r| { r.file_idx = RawFileIdx::Number(-1); r.url = Some(magnet(H, &[], &[], None)); }), StreamTarget::Unsupported),
            ("CL1b", with(|r| { r.file_idx = RawFileIdx::Invalid; r.info_hash = Some(H.into()); }), StreamTarget::Unsupported),
            ("CL2b", with(|r| { r.file_idx = RawFileIdx::Invalid; r.url = Some(magnet(H, &[], &[], None)); }), StreamTarget::Unsupported),
            ("CL3", with(|r| r.info_hash = Some(H.into())), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
            ("CL4", with(|r| { r.info_hash = Some(H.to_uppercase()); r.file_idx = RawFileIdx::Number(0); r.filename = Some("f.mkv".into()); }), torrent(h, FileChoice::Exact(FileIdx::new(0)), &[], &[], false, Some("f.mkv"))),
            ("CL5", with(|r| r.info_hash = Some(HB.into())), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
            ("CL6", with(|r| { r.info_hash = Some("g".repeat(40)); r.url = Some(magnet(H, &[], &[], None)); }), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
            ("CL7", with(|r| { r.info_hash = Some(H.into()); r.url = Some(magnet(F, &["http://x/a"], &[], None)); }), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
            ("CL8", with(|r| r.url = Some(magnet(H, &["http://a/1", "udp://b:80"], &["https://w/1"], None))), torrent(h, FileChoice::LargestVideo, &["http://a/1", "udp://b:80"], &["https://w/1"], false, None)),
            ("CL9", with(|r| r.url = Some(format!("stream-magnet:?xt=urn:btih:{H}"))), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
            ("CL10", with(|r| r.url = Some(format!("MAGNET:?xt=urn:btih:{H}"))), StreamTarget::Unsupported),
            ("CL11", with(|r| r.url = Some("magnet:?".into())), StreamTarget::Unsupported),
            ("CL12", with(|r| r.torrent_url = Some("https://x/download".into())), file("https://x/download", FileChoice::LargestVideo, &[], None, &[])),
            ("CL13", with(|r| r.url = Some("https://x/a.torrent".into())), file("https://x/a.torrent", FileChoice::LargestVideo, &[], None, &[])),
            ("CL14", with(|r| r.url = Some("https://x/a.TORRENT?x=1".into())), file("https://x/a.TORRENT?x=1", FileChoice::LargestVideo, &[], None, &[])),
            ("CL15", with(|r| r.url = Some("https://x/a.torrent/".into())), StreamTarget::Unsupported),
            ("CL16", with(|r| r.url = Some("https://x/a.mp4".into())), StreamTarget::Unsupported),
            ("CL17", with(|r| r.torrent_url = Some("ftp://x/a.torrent".into())), StreamTarget::Unsupported),
            ("CL18", with(|r| { r.torrent_url = Some("https://x/a.torrent".into()); r.url = Some("https://x/b.torrent".into()); }), file("https://x/a.torrent", FileChoice::LargestVideo, &[], None, &[])),
            ("CL19", RawStreamFields::default(), StreamTarget::Unsupported),
            ("CL20", with(|r| { r.file_idx = RawFileIdx::Number(2); r.info_hash = Some(H.into()); }), torrent(h, FileChoice::Exact(FileIdx::new(2)), &[], &[], false, None)),
            ("CL22", with(|r| { r.file_idx = RawFileIdx::Number(4294967296); r.info_hash = Some(H.into()); }), StreamTarget::Unsupported),
            ("CL23", with(|r| { r.info_hash = Some(H.into()); r.sources = vec!["dht:x".into(), "tracker:http://t/1".into()]; }), torrent(h, FileChoice::LargestVideo, &["http://t/1"], &[], false, None)),
            ("CL24", with(|r| { r.sources = vec!["tracker:http://t/1".into(), "tracker:http://t/1".into()]; r.url = Some(magnet(H, &[], &[], None)); }), torrent(h, FileChoice::LargestVideo, &["http://t/1"], &[], false, None)),
            ("CL25", with(|r| { r.sources = vec!["tracker:udp://t:80".into()]; r.url = Some(magnet(H, &["udp://t:80"], &[], None)); }), torrent(h, FileChoice::LargestVideo, &["udp://t:80"], &[], false, None)),
            ("CL26", with(|r| { r.url = Some("https://x/a.torrent".into()); r.proxy_headers = vec![("X-A".into(), "1".into())]; }), file("https://x/a.torrent", FileChoice::LargestVideo, &[], None, &[("X-A", "1")])),
            ("CL27", with(|r| r.url = Some("x/a.torrent".into())), StreamTarget::Unsupported),
            ("CL28", with(|r| r.url = Some("file:///a.torrent".into())), StreamTarget::Unsupported),
            ("CL29", with(|r| r.url = Some("//x/a.torrent".into())), StreamTarget::Unsupported),
            ("CL30", with(|r| { r.torrent_url = Some(String::new()); r.url = Some("https://x/b.torrent".into()); }), file("https://x/b.torrent", FileChoice::LargestVideo, &[], None, &[])),
            ("CL31", with(|r| { r.url = Some(magnet(H, &[], &[], Some("Show+E1"))); r.filename = Some("f.mkv".into()); }), torrent(h, FileChoice::LargestVideo, &[], &[], false, Some("f.mkv"))),
            ("CL32", with(|r| r.url = Some(magnet(H, &[], &[], Some("Show+E1")))), torrent(h, FileChoice::LargestVideo, &[], &[], false, Some("Show E1"))),
            ("CL34", with(|r| { r.url = Some(magnet(H, &[], &[], Some("Show+E1"))); r.filename = Some(String::new()); }), torrent(h, FileChoice::LargestVideo, &[], &[], false, Some("Show E1"))),
            ("CL35", with(|r| r.url = Some(magnet(H, &[], &[], Some("")))), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
            ("CL36", with(|r| { r.url = Some("https://x/a.torrent".into()); r.filename = Some(String::new()); }), file("https://x/a.torrent", FileChoice::LargestVideo, &[], None, &[])),
            ("CL37", with(|r| { r.info_hash = Some(H.into()); r.filename = Some(String::new()); }), torrent(h, FileChoice::LargestVideo, &[], &[], false, None)),
        ];
        for (name, fields, expected) in cases {
            assert_eq!(classify(&fields), expected, "{name}");
        }
    }

    fn cached_file(
        hash: InfoHash,
        idx: u32,
        filename: &str,
        len: u64,
        source: &SourceId,
    ) -> CachedFileView {
        cached_at(hash, idx, filename, len, source, "series", "tt9:1:1")
    }

    fn cached_at(
        hash: InfoHash,
        idx: u32,
        filename: &str,
        len: u64,
        source: &SourceId,
        kind_raw: &str,
        id: &str,
    ) -> CachedFileView {
        CachedFileView {
            hash,
            idx: FileIdx::new(idx),
            filename: filename.to_string(),
            len: ByteLen::new(len).unwrap(),
            source: source.clone(),
            content: content(kind_raw, id),
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            private: false,
        }
    }

    fn candidate(
        source: &SourceId,
        hash: InfoHash,
        choice: FileChoice,
        trackers: &[&str],
        label: &str,
    ) -> StreamCandidate {
        let filename = format!("{label}.mkv");
        StreamCandidate {
            source: source.clone(),
            torrent: torrent_ref(hash, choice, trackers, &[], false, Some(&filename)),
            label: label.to_string(),
            description: format!("d{label}"),
            binge_group: None,
            video_hash: None,
            video_size: None,
            subtitles: None,
        }
    }

    fn label(raw: &str) -> SourceLabel {
        SourceLabel {
            id: source(raw),
            name: format!("Addon {raw}"),
        }
    }

    type Fixture = (
        ContentRef,
        Vec<CachedFileView>,
        Vec<(SourceLabel, Vec<StreamCandidate>)>,
    );

    #[rustfmt::skip]
    fn fixture() -> Fixture {
        let (a, b) = (label("A"), label("B"));
        let (h1, h2, h3) = (repeated("1"), repeated("2"), repeated("3"));
        let mut s4 = candidate(&b.id, h3, FileChoice::LargestVideo, &["http://t4/a"], "S4");
        s4.torrent.private = true;
        (
            content("series", "tt9:1:1"),
            vec![cached_file(h1, 0, "e1.mkv", 100, &a.id), cached_file(h2, 5, "e2.mkv", 200, &b.id)],
            vec![
                (a.clone(), vec![candidate(&a.id, h1, FileChoice::Exact(FileIdx::new(0)), &["http://t1/a"], "S1"), candidate(&a.id, h3, FileChoice::LargestVideo, &["udp://t2:80"], "S2")]),
                (b.clone(), vec![candidate(&b.id, h2, FileChoice::Exact(FileIdx::new(5)), &["http://t3/a"], "S3"), s4]),
            ],
        )
    }

    fn render(
        cached: &[CachedFileView],
        per_source: Vec<(SourceLabel, Vec<StreamCandidate>)>,
    ) -> Vec<Offer> {
        present(&content("series", "tt9:1:1"), cached, per_source)
    }

    fn single(
        cached: &[CachedFileView],
        per_source: Vec<(SourceLabel, Vec<StreamCandidate>)>,
    ) -> Offer {
        let mut offers = render(cached, per_source);
        assert_eq!(offers.len(), 1);
        offers.pop().unwrap()
    }

    #[test]
    #[rustfmt::skip]
    fn s_present_table() {
        let (content_ref, cached, per_source) = fixture();
        let offers = present(&content_ref, &cached, per_source);
        let ids: Vec<(InfoHash, i64)> = offers.iter().map(|o| (o.link.torrent.hash, choice_key(o.link.torrent.choice))).collect();
        assert_eq!(ids, vec![(repeated("1"), 0), (repeated("2"), 5), (repeated("3"), -1)], "PR1");
        assert_eq!((offers[0].freshness, offers[0].title.as_str(), offers[0].description.as_str()), (Freshness::Cached, "Stremio Debrief ✓\nCached", "e1.mkv"), "PR2");
        assert_eq!((offers[0].hints.filename.as_deref(), offers[0].hints.video_size, offers[0].hints.binge_group.as_deref(), offers[0].link.torrent.trackers.clone()), (Some("e1.mkv"), Some(100), Some("debrief-stored"), vec![tracker("http://t1/a")]), "PR2");
        assert_eq!(offers[1].link.torrent.trackers, vec![tracker("http://t3/a")], "PR3");
        assert_eq!((offers[2].freshness, offers[2].title.as_str(), offers[2].link.torrent.trackers.clone(), offers[2].link.torrent.private), (Freshness::Downloadable, "Stremio Debrief ↓\nS2", vec![tracker("udp://t2:80"), tracker("http://t4/a")], true), "PR4");
        let (content_ref, cached, mut per_source) = fixture();
        per_source.reverse();
        let offers = present(&content_ref, &cached, per_source);
        assert_eq!((offers.len(), offers[0].link.torrent.hash), (3, repeated("1")), "PR5");
        assert_eq!((offers[2].title.as_str(), offers[2].link.torrent.trackers.clone()), ("Stremio Debrief ↓\nS4", vec![tracker("http://t4/a"), tracker("udp://t2:80")]), "PR5");
        assert!(present(&content("series", "tt9:1:1"), &[], vec![]).is_empty(), "PR6");
        let a = source("A");
        let h1 = repeated("1");
        let h2 = repeated("2");
        let cached = vec![cached_file(h1, 0, "e1.mkv", 100, &a)];
        let offers = render(&cached, vec![(label("A"), vec![candidate(&a, h1, FileChoice::LargestVideo, &[], "S")])]);
        assert_eq!((offers.len(), offers[1].freshness, offers[1].title.as_str()), (2, Freshness::Cached, "Stremio Debrief ✓\nS"), "PR8");
        let offers = render(&cached, vec![(label("A"), vec![candidate(&a, h1, FileChoice::Exact(FileIdx::new(1)), &[], "S")])]);
        assert_eq!((offers[1].freshness, offers[1].title.as_str()), (Freshness::Downloadable, "Stremio Debrief ↓\nS"), "PR9");
        let twice = vec![cached_file(h1, 0, "e1.mkv", 100, &a), cached_file(h1, 1, "e2.mkv", 200, &a)];
        let offers = render(&twice, vec![]);
        assert_eq!((offers.len(), offers[0].description.as_str(), offers[1].description.as_str()), (2, "e1.mkv", "e2.mkv"), "PR10");
        let mut stored = cached_file(h1, 0, "e1.mkv", 100, &a);
        stored.trackers = vec![tracker("http://s/1")];
        stored.web_seeds = vec![WebSeed::parse("https://s/w").unwrap()];
        stored.private = true;
        let offers = render(&[stored], vec![]);
        assert_eq!((offers[0].link.torrent.trackers.clone(), offers[0].link.torrent.web_seeds.clone(), offers[0].link.torrent.private), (vec![tracker("http://s/1")], vec![WebSeed::parse("https://s/w").unwrap()], true), "D5");
        let other = cached_at(h2, 5, "o.mkv", 50, &a, "movie", "tt7");
        let only = [other.clone()];
        let offers = render(&only, vec![(label("A"), vec![candidate(&a, h2, FileChoice::LargestVideo, &[], "S")])]);
        assert_eq!((offers.len(), offers[0].freshness, offers[0].title.as_str()), (1, Freshness::Cached, "Stremio Debrief ✓\nS"), "D6");
        let offers = render(&[other], vec![(label("A"), vec![candidate(&a, h2, FileChoice::Exact(FileIdx::new(5)), &[], "S")])]);
        assert_eq!(offers[0].freshness, Freshness::Cached, "D6");
        let mut binge = candidate(&a, h1, FileChoice::LargestVideo, &[], "S");
        binge.binge_group = Some("bg1".to_string());
        assert_eq!(single(&[], vec![(label("A"), vec![binge])]).hints.binge_group.as_deref(), Some("debrief-bg1"), "PR12");
        let mut blank = candidate(&a, h1, FileChoice::LargestVideo, &[], "S");
        blank.binge_group = Some(String::new());
        assert_eq!(single(&[], vec![(label("A"), vec![blank])]).hints.binge_group.as_deref(), Some("debrief-Addon A"), "D7");
        let plain = candidate(&a, h1, FileChoice::LargestVideo, &[], "S");
        assert_eq!(single(&[], vec![(label("A"), vec![plain])]).hints.binge_group.as_deref(), Some("debrief-Addon A"), "D8");
        let mut bare = candidate(&a, h1, FileChoice::LargestVideo, &[], "S");
        bare.label = String::new();
        bare.description = String::new();
        let offer = single(&[], vec![(label("A"), vec![bare])]);
        assert_eq!((offer.title.as_str(), offer.description.as_str()), ("Stremio Debrief ↓\nAddon A", "Addon A"), "D8");
        let mut rich = candidate(&a, h1, FileChoice::LargestVideo, &[], "S");
        rich.video_hash = Some("vh".to_string());
        rich.video_size = Some(7);
        rich.subtitles = Some(json!({ "en": "sub" }));
        let offer = single(&[], vec![(label("A"), vec![rich])]);
        assert_eq!((offer.hints.video_hash.as_deref(), offer.hints.video_size, offer.subtitles), (Some("vh"), Some(7), Some(json!({ "en": "sub" }))), "PR14");
    }

    #[test]
    #[rustfmt::skip]
    fn s_link_round_trip() {
        let descriptor = play_descriptor();
        let key = key();
        let link = descriptor.encode(&key);
        assert_eq!(PlayDescriptor::decode(&link, &key), Ok(descriptor.clone()), "LR1");
        assert_eq!(payload_value(&link), json!({
            "infoHash": H, "fileIdx": 3,
            "sources": ["tracker:udp://tracker.example:6969/announce", "tracker:https://tracker2.example/a"],
            "webSeeds": ["https://seed.example/file"], "private": true, "filename": "Show S01E02 1080p.mkv",
            "sourceId": "com.example.addon", "type": "series", "id": "tt1234567:1:2"
        }), "LR2");
        let minimal = PlayDescriptor {
            torrent: torrent_ref(hash(H), FileChoice::LargestVideo, &[], &[], false, None),
            origin: Origin { content: content("series", "tt1234567:1:2"), source: source("com.example.addon") },
        };
        assert_eq!(payload_value(&minimal.encode(&key)), json!({
            "infoHash": H, "sources": [], "sourceId": "com.example.addon", "type": "series", "id": "tt1234567:1:2"
        }), "LR3");
        let (payload, signature) = link.split_once('.').unwrap();
        let mut mac = Hmac::<Sha256>::new_from_slice(TOKEN.as_bytes()).unwrap();
        mac.update(payload.as_bytes());
        assert_eq!(signature, URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()), "LR4");
        assert_eq!(PlayDescriptor::decode(&format!("{link}.junk"), &key), Ok(descriptor), "LR5");
    }

    fn golden(prefix: &str) -> &'static str {
        GOLDEN
            .lines()
            .find_map(|line| line.strip_prefix(prefix))
            .unwrap()
    }

    #[test]
    fn s_link_decode_golden() {
        let token = golden("token=");
        let link = golden("link=");
        assert_eq!(token, TOKEN, "LG3");
        let key = PlayKey::new(token.as_bytes());
        assert_eq!(
            PlayDescriptor::decode(link, &key),
            Ok(play_descriptor()),
            "LG1"
        );
        assert_eq!(
            PlayDescriptor::decode(
                link,
                &PlayKey::new(b"another-token-0123456789abcdef".as_slice())
            ),
            Err(LinkError::BadSignature),
            "LG2"
        );
        let fixture: Value = serde_json::from_str(golden("descriptor=")).unwrap();
        assert_eq!(
            fixture,
            payload_value(&play_descriptor().encode(&key)),
            "LG3"
        );
    }

    #[test]
    #[rustfmt::skip]
    fn s_link_decode_errors() {
        enum Want {
            Err(LinkError),
            Ok { choice: FileChoice, trackers: &'static [&'static str] },
        }
        let h = H;
        let cases: Vec<(&str, String, Want)> = vec![
            ("LE1", "abc".to_string(), Want::Err(LinkError::BadSignature)),
            ("LE2", { let link = play_descriptor().encode(&key()); let mut bytes = link.into_bytes(); let last = bytes.len() - 1; bytes[last] = if bytes[last] == b'A' { b'B' } else { b'A' }; String::from_utf8(bytes).unwrap() }, Want::Err(LinkError::BadSignature)),
            ("LE3", "a".repeat(16385), Want::Err(LinkError::Malformed)),
            ("LE4", "a".repeat(16384), Want::Err(LinkError::BadSignature)),
            ("LE5", sign_segment("!!!not-base64"), Want::Err(LinkError::Malformed)),
            ("LE6", sign_segment(&b64(&[0xff, 0xfe])), Want::Err(LinkError::Malformed)),
            ("LE7", sign_segment(&b64(b"not json")), Want::Err(LinkError::Malformed)),
            ("LE8", sign_segment(&b64(b"null")), Want::Err(LinkError::Malformed)),
            ("LE9", signed_value(json!({})), Want::Err(LinkError::BadTorrent)),
            ("LE10", signed_value(json!({ "infoHash": "g".repeat(40) })), Want::Err(LinkError::BadTorrent)),
            ("LE11", signed_value(json!({ "infoHash": h, "fileIdx": 1.5 })), Want::Err(LinkError::BadTorrent)),
            ("LE12", signed_value(json!({ "infoHash": h, "fileIdx": -1 })), Want::Err(LinkError::BadTorrent)),
            ("LE13", signed_value(json!({ "infoHash": h, "fileIdx": "3" })), Want::Err(LinkError::BadTorrent)),
            ("LE14", signed_value(json!({ "infoHash": h.to_uppercase() })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &[] }),
            ("LE15", signed_value(json!({ "infoHash": h, "fileIdx": null })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &[] }),
            ("LE16", signed_value(json!({ "infoHash": h, "fileIdx": 0 })), Want::Ok { choice: FileChoice::Exact(FileIdx::new(0)), trackers: &[] }),
            ("LE17", signed_value(json!({ "infoHash": h, "prefetchParentId": "tt1:1:1", "extra": 1 })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &[] }),
            ("LE18", signed_value(json!({ "infoHash": h, "sources": [5, "tracker:http://t/1"] })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &["http://t/1"] }),
            ("LE19", signed_value(json!({ "infoHash": h, "sources": ["dht:x"] })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &[] }),
            ("LE20", signed_value(json!({ "infoHash": h, "type": "Series" })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &[] }),
            ("LE21", signed_json(json!({ "infoHash": h })), Want::Err(LinkError::BadTorrent)),
            ("LE26", signed_value(json!({ "infoHash": h, "type": "ser\nies" })), Want::Err(LinkError::BadTorrent)),
            ("LE22", { let value = json!({ "infoHash": h, "type": "series", "id": "tt1:1:1" }); let payload = format!("{}==", b64(serde_json::to_vec(&value).unwrap().as_slice())); sign_segment(&payload) }, Want::Ok { choice: FileChoice::LargestVideo, trackers: &[] }),
            ("LE23", signed_value(json!({ "infoHash": HB })), Want::Err(LinkError::BadTorrent)),
            ("LE24", signed_json(json!({ "infoHash": h, "type": "series" })), Want::Err(LinkError::BadTorrent)),
            ("LE25", signed_value(json!({ "infoHash": h, "sources": ["tracker:http://t/1", "tracker:http://t/1"] })), Want::Ok { choice: FileChoice::LargestVideo, trackers: &["http://t/1"] }),
            ("LE27", { let signature = golden("link=").split_once('.').unwrap().1; format!("!!!!.{signature}") }, Want::Err(LinkError::BadSignature)),
        ];        for (name, link, want) in cases {
            match (PlayDescriptor::decode(&link, &key()), want) {
                (Err(actual), Want::Err(expected)) => assert_eq!(actual, expected, "{name}"),
                (Ok(descriptor), Want::Ok { choice, trackers }) => {
                    assert_eq!((descriptor.torrent.choice, descriptor.torrent.hash), (choice, hash(H)), "{name}");
                    assert_eq!(descriptor.torrent.trackers, trackers.iter().map(|raw| tracker(raw)).collect::<Vec<_>>(), "{name}");
                }
                (actual, _) => panic!("{name}: {actual:?}"),
            }
        }
        let absent = PlayDescriptor::decode(&signed_json(json!({ "infoHash": h, "type": "series", "id": "tt1:1:1" })), &key()).unwrap();
        assert!(!absent.torrent.private, "LE-private");
        assert_eq!(absent.origin.source.as_str(), "", "LE-sourceId");
        let explicit = PlayDescriptor::decode(&signed_value(json!({ "infoHash": h, "private": true })), &key()).unwrap();
        assert!(explicit.torrent.private, "LE-private");
        let seeds = PlayDescriptor::decode(&signed_value(json!({ "infoHash": h, "webSeeds": ["https://w/1", "https://w/1"] })), &key()).unwrap();
        assert_eq!(seeds.torrent.web_seeds, vec![WebSeed::parse("https://w/1").unwrap()], "LE-webSeeds");
    }

    #[test]
    fn s_encode_uri_component_table() {
        let cases: &[(&str, &str)] = &[
            ("video", "video"),
            ("a b", "a%20b"),
            ("é", "%C3%A9"),
            ("😀", "%F0%9F%98%80"),
            ("a/b\\c", "a%2Fb%5Cc"),
            ("!'()*-._~", "!'()*-._~"),
            (":", "%3A"),
            ("+", "%2B"),
            ("%", "%25"),
            ("\0", "%00"),
            ("电影.mkv", "%E7%94%B5%E5%BD%B1.mkv"),
        ];
        for (raw, expected) in cases {
            assert_eq!(encode_uri_component(raw), *expected, "{raw:?}");
        }
    }
}
