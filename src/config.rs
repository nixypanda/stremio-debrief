use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use subtle::ConstantTimeEq;
use url::Url;

use crate::core::cache::{CacheLimits, CacheLimitsError};
use crate::core::prefetch::PrefetchConfig;
use crate::core::stremio::{ManifestUrl, PlayKey, StreamAddonUrl};
use crate::core::torrent::Tracker;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawConfig {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub base_url: Option<String>,
    pub token: Option<String>,
    pub cache_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub max_cache_bytes: Option<u64>,
    pub min_free_bytes: Option<u64>,
    pub prefetch_episodes: Option<u8>,
    pub metadata_source: Option<String>,
    pub sources: Option<Vec<RawSource>>,
    pub default_trackers: Option<Vec<String>>,
    pub metadata_timeout_ms: Option<u64>,
    pub idle_release_ms: Option<u64>,
    pub maintenance_interval_ms: Option<u64>,
    pub addon_refresh_ms: Option<u64>,
    pub backend: Option<RawBackend>,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSource {
    pub name: Option<String>,
    pub manifest_url: String,
    pub manifest: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawBackend {
    pub kind: String,
    pub url: String,
    pub username: Option<String>,
    pub password_file: Option<PathBuf>,
    pub category: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

#[derive(Clone)]
pub struct Config {
    listen: Listen,
    base_url: BaseUrl,
    token: Token,
    play_key: PlayKey,
    cache_dir: PathBuf,
    state_dir: PathBuf,
    limits: CacheLimits,
    prefetch: Option<PrefetchConfig>,
    metadata_source: Option<ManifestUrl>,
    sources: Vec<StreamAddonUrl>,
    default_trackers: Vec<Tracker>,
    metadata_timeout: Duration,
    idle_release: Duration,
    maintenance_interval: Duration,
    addon_refresh: Duration,
    backend: BackendConfig,
}

impl Config {
    pub fn listen(&self) -> Listen {
        self.listen.clone()
    }

    pub fn base_url(&self) -> &BaseUrl {
        &self.base_url
    }

    pub fn token(&self) -> &Token {
        &self.token
    }

    pub fn play_key(&self) -> &PlayKey {
        &self.play_key
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn limits(&self) -> &CacheLimits {
        &self.limits
    }

    pub fn prefetch(&self) -> Option<PrefetchConfig> {
        self.prefetch
    }

    pub fn metadata_source(&self) -> Option<&ManifestUrl> {
        self.metadata_source.as_ref()
    }

    pub fn sources(&self) -> &[StreamAddonUrl] {
        &self.sources
    }

    pub fn default_trackers(&self) -> &[Tracker] {
        &self.default_trackers
    }

    pub fn metadata_timeout(&self) -> Duration {
        self.metadata_timeout
    }

    pub fn idle_release(&self) -> Duration {
        self.idle_release
    }

    pub fn maintenance_interval(&self) -> Duration {
        self.maintenance_interval
    }

    pub fn addon_refresh(&self) -> Duration {
        self.addon_refresh
    }

    pub fn backend(&self) -> &BackendConfig {
        &self.backend
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listen {
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Debug)]
pub struct BaseUrl(Url);

impl BaseUrl {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn matches(&self, candidate: &str) -> bool {
        let expected = self.0.as_bytes();
        let actual = candidate.as_bytes();
        expected.len() == actual.len() && bool::from(expected.ct_eq(actual))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("limits", &self.limits)
            .field("prefetch", &self.prefetch)
            .field("sources", &self.sources.len())
            .field("default_trackers", &self.default_trackers)
            .field("metadata_timeout", &self.metadata_timeout)
            .field("idle_release", &self.idle_release)
            .field("maintenance_interval", &self.maintenance_interval)
            .field("addon_refresh", &self.addon_refresh)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub enum BackendConfig {
    QBittorrent {
        url: Url,
        username: Option<String>,
        password_file: Option<PathBuf>,
        category: Option<String>,
    },
}

impl TryFrom<RawConfig> for Config {
    type Error = ConfigError;

    fn try_from(raw: RawConfig) -> Result<Self, Self::Error> {
        todo!()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("missing {0}")]
    Missing(&'static str),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Limits(#[from] CacheLimitsError),
}
