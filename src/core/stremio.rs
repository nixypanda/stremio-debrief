use std::fmt;
use std::str::FromStr;

use url::Url;

use crate::core::cache::Origin;
use crate::core::torrent::{ByteLen, FileChoice, FileIdx, InfoHash, TorrentRef, Tracker, WebSeed};

pub const CACHE_NAME: &str = "Local Cache";
pub const CACHED_LABEL: &str = "Cached";
pub const CACHED_MARK: &str = "✓";
pub const DOWNLOAD_MARK: &str = "↓";
pub const CACHE_BINGE_PREFIX: &str = "cache-local-";

pub fn encode_uri_component(raw: &str) -> String {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StremioType(String);

impl StremioType {
    pub fn parse(raw: &str) -> Option<Self> {
        todo!()
    }

    pub fn as_str(&self) -> &str {
        todo!()
    }

    pub fn is_episodic(&self) -> bool {
        todo!()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImdbId(String);

impl ImdbId {
    pub fn parse(raw: &str) -> Option<Self> {
        todo!()
    }

    pub fn as_str(&self) -> &str {
        todo!()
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

impl FromStr for ContentId {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        todo!()
    }
}

impl fmt::Display for ContentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!()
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ManifestUrl(Url);

impl ManifestUrl {
    pub fn parse(raw: &str) -> Result<Self, AddonUrlError> {
        todo!()
    }

    pub fn as_url(&self) -> &Url {
        todo!()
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
        todo!()
    }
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
    pub fn serves_streams(&self, c: &ContentRef) -> bool {
        todo!()
    }

    pub fn serves_meta(&self, kind: &StremioType, id: &str) -> bool {
        todo!()
    }
}

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub struct RawStreamFields {
    pub info_hash: Option<String>,
    pub file_idx: Option<i64>,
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

pub fn classify(raw: &RawStreamFields) -> StreamTarget {
    todo!()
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
}

pub fn present(
    content: &ContentRef,
    cached: &[CachedFileView],
    per_source: Vec<(SourceId, Vec<StreamCandidate>)>,
) -> Vec<Offer> {
    todo!()
}

#[derive(Clone, Debug)]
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

impl PlayDescriptor {
    pub fn encode(&self, key: &PlayKey) -> String {
        todo!()
    }

    pub fn decode(s: &str, key: &PlayKey) -> Result<Self, LinkError> {
        todo!()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("invalid signature")]
    BadSignature,
    #[error("invalid torrent")]
    BadTorrent,
    #[error("malformed link")]
    Malformed,
}

#[derive(Debug, thiserror::Error)]
pub enum AddonUrlError {
    #[error("invalid URL")]
    InvalidUrl,
    #[error("not an addon manifest URL")]
    NotManifest,
}
