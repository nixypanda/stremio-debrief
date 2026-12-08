use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;

use serde::Deserialize;
use url::Url;

use crate::core::cache::CacheLimits;
use crate::core::prefetch::PrefetchConfig;
use crate::core::stremio::{ManifestUrl, StreamAddonUrl};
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
    pub backend: Option<RawBackend>,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSource {
    pub name: Option<String>,
    pub manifest_url: String,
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

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: Listen,
    pub base_url: BaseUrl,
    pub token: Token,
    pub cache_dir: PathBuf,
    pub state_dir: PathBuf,
    pub limits: CacheLimits,
    pub prefetch: Option<PrefetchConfig>,
    pub metadata_source: Option<ManifestUrl>,
    pub sources: Vec<StreamAddonUrl>,
    pub default_trackers: Vec<Tracker>,
    pub metadata_timeout: std::time::Duration,
    pub idle_release: std::time::Duration,
    pub maintenance_interval: std::time::Duration,
    pub backend: BackendConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listen {
    pub host: IpAddr,
    pub port: u16,
}

#[derive(Clone, Debug)]
pub struct BaseUrl(Url);

#[derive(Clone, Debug)]
pub struct Token(String);

#[derive(Clone, Debug)]
pub enum BackendConfig {
    QBittorrent {
        url: Url,
        username: Option<String>,
        password_file: PathBuf,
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
}
