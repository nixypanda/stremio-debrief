use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use subtle::ConstantTimeEq;
use url::Url;

use crate::core::cache::{ByteSize, CacheLimits, CacheLimitsError};
use crate::core::prefetch::{Ahead, PrefetchConfig};
use crate::core::stremio::{
    AddonFlavor, AddonManifest, ManifestUrl, PlayKey, ResourceScope, StreamAddonUrl, StremioType,
};
use crate::core::torrent::Tracker;

#[derive(Clone, Default, Deserialize)]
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
    #[serde(default, deserialize_with = "lenient_sources")]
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

impl fmt::Debug for RawConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| ".."))
            .field("cache_dir", &self.cache_dir)
            .field("state_dir", &self.state_dir)
            .field("max_cache_bytes", &self.max_cache_bytes)
            .field("min_free_bytes", &self.min_free_bytes)
            .field("prefetch_episodes", &self.prefetch_episodes)
            .field(
                "metadata_source",
                &self.metadata_source.as_ref().map(|_| ".."),
            )
            .field("sources", &self.sources.as_ref().map(Vec::len))
            .field(
                "default_trackers",
                &self.default_trackers.as_ref().map(Vec::len),
            )
            .field("metadata_timeout_ms", &self.metadata_timeout_ms)
            .field("idle_release_ms", &self.idle_release_ms)
            .field("maintenance_interval_ms", &self.maintenance_interval_ms)
            .field("addon_refresh_ms", &self.addon_refresh_ms)
            .field("backend", &self.backend)
            .finish_non_exhaustive()
    }
}

fn lenient_sources<'de, D>(deserializer: D) -> Result<Option<Vec<RawSource>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let entries = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?;
    Ok(entries.map(|entries| {
        entries
            .into_iter()
            .filter_map(|entry| serde_json::from_value(entry).ok())
            .collect()
    }))
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSource {
    pub name: Option<String>,
    pub manifest_url: String,
    pub manifest: Option<serde_json::Value>,
}

impl fmt::Debug for RawSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawSource")
            .field("name", &self.name)
            .field("manifest_url", &"..")
            .field("manifest", &self.manifest.as_ref().map(|_| ".."))
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawBackend {
    pub kind: String,
    pub url: Option<String>,
    pub username: Option<String>,
    pub password_file: Option<PathBuf>,
    pub category: Option<String>,
    pub listen_port: Option<u16>,
    pub dht: Option<bool>,
    pub upnp: Option<bool>,
    pub max_streams: Option<u32>,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

impl fmt::Debug for RawBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawBackend")
            .field("kind", &self.kind)
            .field("url", &self.url.as_ref().map(|_| ".."))
            .field("username", &self.username.as_ref().map(|_| ".."))
            .field("password_file", &self.password_file.as_ref().map(|_| ".."))
            .field("category", &self.category)
            .field("listen_port", &self.listen_port)
            .field("dht", &self.dht)
            .field("upnp", &self.upnp)
            .field("max_streams", &self.max_streams)
            .finish_non_exhaustive()
    }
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

    pub fn with_bound_port(mut self, port: u16) -> Self {
        if self.listen.port == 0
            && let Some(base) = BaseUrl::for_host(&self.listen.host, port)
        {
            self.base_url = base;
        }
        self
    }

    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let raw: RawConfig = serde_json::from_str(text).map_err(|error| {
            let line = error.line();
            let column = error.column();
            ConfigError::Json {
                line,
                column,
                key: json_key(&error, text).unwrap_or_else(|| "document".to_string()),
            }
        })?;
        Self::try_from(raw)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listen {
    pub host: String,
    pub port: u16,
}

#[derive(Clone)]
pub struct BaseUrl {
    url: Url,
    text: String,
}

impl BaseUrl {
    fn parse(raw: &str) -> Result<Self, ConfigError> {
        let url = Url::parse(raw).map_err(|_| ConfigError::Invalid("baseUrl".to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(ConfigError::Invalid("baseUrl".to_string()));
        }
        let text = url.as_str().trim_end_matches('/').to_string();
        Ok(Self { url, text })
    }

    fn for_host(host: &str, port: u16) -> Option<Self> {
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        Self::parse(&format!("http://{host}:{port}")).ok()
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

#[derive(Clone)]
pub struct Token(String);

impl Token {
    fn parse(raw: &str) -> Result<Self, ConfigError> {
        let allowed = raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if (24..=128).contains(&raw.len()) && allowed {
            Ok(Self(raw.to_string()))
        } else {
            Err(ConfigError::Invalid("token".to_string()))
        }
    }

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
            .field("default_trackers", &self.default_trackers.len())
            .field("metadata_timeout", &self.metadata_timeout)
            .field("idle_release", &self.idle_release)
            .field("maintenance_interval", &self.maintenance_interval)
            .field("addon_refresh", &self.addon_refresh)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub enum BackendConfig {
    QBittorrent {
        url: Url,
        username: Option<String>,
        password_file: Option<PathBuf>,
        category: Option<String>,
    },
    Native {
        listen_port: u16,
        dht: bool,
        upnp: bool,
        max_streams: NonZeroUsize,
    },
}

impl fmt::Debug for BackendConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QBittorrent {
                url,
                username,
                password_file,
                category,
            } => f
                .debug_struct("QBittorrent")
                .field("url", &url.origin().ascii_serialization())
                .field("username", &username.as_ref().map(|_| ".."))
                .field("password_file", &password_file.as_ref().map(|_| ".."))
                .field("category", category)
                .finish(),
            Self::Native {
                listen_port,
                dht,
                upnp,
                max_streams,
            } => f
                .debug_struct("Native")
                .field("listen_port", listen_port)
                .field("dht", dht)
                .field("upnp", upnp)
                .field("max_streams", max_streams)
                .finish(),
        }
    }
}

impl TryFrom<RawConfig> for Config {
    type Error = ConfigError;

    fn try_from(raw: RawConfig) -> Result<Self, Self::Error> {
        let RawConfig {
            host,
            port,
            base_url,
            token,
            cache_dir,
            state_dir,
            max_cache_bytes,
            min_free_bytes,
            prefetch_episodes,
            metadata_source,
            sources,
            default_trackers,
            metadata_timeout_ms,
            idle_release_ms,
            maintenance_interval_ms,
            addon_refresh_ms,
            backend,
            extra,
        } = raw;

        for key in extra.keys() {
            tracing::warn!(key = %key, "ignoring configuration key");
        }

        let listen = Listen {
            host: host.ok_or(ConfigError::Missing("host"))?,
            port: port.ok_or(ConfigError::Missing("port"))?,
        };
        let base_url = BaseUrl::parse(&base_url.ok_or(ConfigError::Missing("baseUrl"))?)?;
        let token = Token::parse(&token.ok_or(ConfigError::Missing("token"))?)?;
        let cache_dir = cache_dir.ok_or(ConfigError::Missing("cacheDir"))?;
        let state_dir = state_dir.ok_or(ConfigError::Missing("stateDir"))?;
        let limits = CacheLimits::new(
            ByteSize::new(max_cache_bytes.ok_or(ConfigError::Missing("maxCacheBytes"))?),
            ByteSize::new(min_free_bytes.ok_or(ConfigError::Missing("minFreeBytes"))?),
        )?;
        let prefetch = match prefetch_episodes {
            None => Some(PrefetchConfig {
                ahead: Ahead::new(1).expect("1 is a valid prefetch window"),
            }),
            Some(0) => None,
            Some(value) => Some(PrefetchConfig {
                ahead: Ahead::new(value)
                    .ok_or_else(|| ConfigError::Invalid("prefetchEpisodes".to_string()))?,
            }),
        };
        let metadata_source = match metadata_source {
            None => None,
            Some(raw) if raw.is_empty() => None,
            Some(raw) => {
                let url = ManifestUrl::parse(&raw)
                    .map_err(|_| ConfigError::Invalid("metadataSource".to_string()))?;
                (!is_self(url.as_url(), &token, &base_url)).then_some(url)
            }
        };
        let mut seen = HashSet::new();
        let sources = sources
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| addon_source(entry, &token, &base_url, &mut seen))
            .collect();
        let default_trackers = default_trackers
            .unwrap_or_default()
            .iter()
            .filter_map(|raw| Tracker::parse(raw))
            .collect();
        let RawBackend {
            kind,
            url,
            username,
            password_file,
            category,
            listen_port,
            dht,
            upnp,
            max_streams,
            extra,
        } = backend.ok_or(ConfigError::Missing("backend"))?;
        for key in extra.keys() {
            tracing::warn!(key = %key, "ignoring backend configuration key");
        }
        let warn_ignored = |ignored: &[(&str, bool)]| {
            for (key, present) in ignored {
                if *present {
                    tracing::warn!(key = %key, "ignoring backend configuration key");
                }
            }
        };
        let backend = match kind.as_str() {
            "qbittorrent" => {
                warn_ignored(&[
                    ("listenPort", listen_port.is_some()),
                    ("dht", dht.is_some()),
                    ("upnp", upnp.is_some()),
                    ("maxStreams", max_streams.is_some()),
                ]);
                let url = url.ok_or_else(|| ConfigError::Invalid("backend.url".to_string()))?;
                let backend_url = Url::parse(&url)
                    .map_err(|_| ConfigError::Invalid("backend.url".to_string()))?;
                if !matches!(backend_url.scheme(), "http" | "https") {
                    return Err(ConfigError::Invalid("backend.url".to_string()));
                }
                BackendConfig::QBittorrent {
                    url: backend_url,
                    username: username.filter(|value| !value.is_empty()),
                    password_file: password_file.filter(|path| !path.as_os_str().is_empty()),
                    category: category.filter(|value| !value.is_empty()),
                }
            }
            "native" => {
                warn_ignored(&[
                    ("url", url.is_some()),
                    ("username", username.is_some()),
                    ("passwordFile", password_file.is_some()),
                    ("category", category.is_some()),
                ]);
                if listen_port == Some(0) {
                    return Err(ConfigError::Invalid("backend.listenPort".to_string()));
                }
                let max_streams = match max_streams {
                    None => NonZeroUsize::new(64).expect("64 is a valid stream count"),
                    Some(value) => NonZeroUsize::new(value as usize)
                        .ok_or_else(|| ConfigError::Invalid("backend.maxStreams".to_string()))?,
                };
                BackendConfig::Native {
                    listen_port: listen_port.unwrap_or(4240),
                    dht: dht.unwrap_or(true),
                    upnp: upnp.unwrap_or(false),
                    max_streams,
                }
            }
            _ => return Err(ConfigError::Invalid("backend.kind".to_string())),
        };

        Ok(Self {
            listen,
            base_url,
            play_key: PlayKey::new(token.as_str().as_bytes()),
            token,
            cache_dir,
            state_dir,
            limits,
            prefetch,
            metadata_source,
            sources,
            default_trackers,
            metadata_timeout: millis(metadata_timeout_ms, 90_000),
            idle_release: millis(idle_release_ms, 60_000),
            maintenance_interval: millis(maintenance_interval_ms, 5_000),
            addon_refresh: millis(addon_refresh_ms, 60_000),
            backend,
        })
    }
}

fn millis(value: Option<u64>, fallback: u64) -> Duration {
    let millis = match value {
        None | Some(0) => fallback,
        Some(value) => value,
    };
    Duration::from_millis(millis.min(i32::MAX as u64))
}

fn is_self(url: &Url, token: &Token, base: &BaseUrl) -> bool {
    url.port() == base.url.port() && url.path().starts_with(&format!("/{}/", token.as_str()))
}

fn type_list(value: &serde_json::Value) -> Option<Vec<StremioType>> {
    value.as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str())
            .filter_map(StremioType::parse)
            .collect()
    })
}

fn prefix_list(value: &serde_json::Value) -> Option<Vec<String>> {
    value.as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str())
            .map(str::to_string)
            .collect()
    })
}

fn parse_manifest(value: &serde_json::Value) -> AddonManifest {
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let name = value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let types = value.get("types").and_then(type_list);
    let id_prefixes = value.get("idPrefixes").and_then(prefix_list);
    let mut stream = Vec::new();
    let mut meta = Vec::new();
    if let Some(resources) = value.get("resources").and_then(serde_json::Value::as_array) {
        for resource in resources {
            let (name, scope) = match resource {
                serde_json::Value::String(name) => (
                    name.as_str(),
                    ResourceScope {
                        types: types.clone(),
                        id_prefixes: id_prefixes.clone(),
                    },
                ),
                serde_json::Value::Object(object) => {
                    let Some(name) = object.get("name").and_then(serde_json::Value::as_str) else {
                        continue;
                    };
                    (
                        name,
                        ResourceScope {
                            types: object.get("types").and_then(type_list),
                            id_prefixes: object.get("idPrefixes").and_then(prefix_list),
                        },
                    )
                }
                _ => continue,
            };
            match name {
                "stream" => stream.push(scope),
                "meta" => meta.push(scope),
                _ => {}
            }
        }
    }
    AddonManifest {
        id,
        name,
        stream,
        meta,
        types: types.unwrap_or_default(),
        id_prefixes,
    }
}

fn addon_source(
    entry: RawSource,
    token: &Token,
    base: &BaseUrl,
    seen: &mut HashSet<String>,
) -> Option<StreamAddonUrl> {
    let entry_name = entry.name.as_deref().filter(|name| !name.is_empty());
    let manifest = match entry.manifest.as_ref() {
        Some(value) => parse_manifest(value),
        None => {
            let mut manifest = AddonManifest::default_stream();
            manifest.name = entry_name.unwrap_or_default().to_string();
            manifest
        }
    };
    if matches!(
        manifest.id.as_deref(),
        Some("local.stremio.cache" | "stremio.debrief")
    ) {
        return None;
    }
    if manifest.stream.is_empty() && manifest.meta.is_empty() {
        return None;
    }
    let mut source = StreamAddonUrl::parse(&entry.manifest_url).ok()?;
    if is_self(source.url.as_url(), token, base) {
        return None;
    }
    if !seen.insert(entry.manifest_url) {
        return None;
    }
    let name = if !manifest.name.is_empty() {
        manifest.name.clone()
    } else if let Some(name) = entry_name {
        name.to_string()
    } else if let Some(id) = &manifest.id {
        id.clone()
    } else {
        "Torrent".to_string()
    };
    source.manifest = AddonManifest { name, ..manifest };
    if let AddonFlavor::Torrentio { stripped } = &source.flavor
        && !stripped.is_empty()
    {
        tracing::warn!(
            source = %source.manifest.name,
            keys = ?stripped,
            "debrid options removed from Torrentio URL"
        );
    }
    Some(source)
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("missing {0}")]
    Missing(&'static str),
    #[error("{0}")]
    Invalid(String),
    #[error("invalid JSON at line {line} column {column}: {key}")]
    Json {
        line: usize,
        column: usize,
        key: String,
    },
    #[error(transparent)]
    Limits(#[from] CacheLimitsError),
}

fn json_key(error: &serde_json::Error, text: &str) -> Option<String> {
    let message = error.to_string();
    for marker in ["missing field `", "unknown field `", "duplicate field `"] {
        if let Some(rest) = message.split(marker).nth(1) {
            return Some(rest.split('`').next()?.to_string());
        }
    }
    let mut offset = 0;
    for (index, line_text) in text.split_inclusive('\n').enumerate() {
        if index + 1 == error.line() {
            offset += error.column().saturating_sub(1);
            break;
        }
        offset += line_text.len();
    }
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let quotes: Vec<usize> = before.match_indices('"').map(|(index, _)| index).collect();
    for pair in quotes.windows(2).rev() {
        let token = &before[pair[0] + 1..pair[1]];
        if before[pair[1] + 1..].trim_start().starts_with(':') {
            return Some(token.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::*;

    const T24: &str = "0123456789abcdefghijklmn";

    fn base() -> Value {
        json!({
            "host": "127.0.0.1",
            "port": 7810,
            "baseUrl": "http://127.0.0.1:7810",
            "token": T24,
            "cacheDir": "/tmp/cache",
            "stateDir": "/tmp/state",
            "maxCacheBytes": 1024,
            "minFreeBytes": 0,
            "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:8080" }
        })
    }

    fn merge(target: &mut Value, over: Value) {
        match (target, over) {
            (Value::Object(target), Value::Object(over)) => {
                for (key, value) in over {
                    match target.get_mut(&key) {
                        Some(slot) => merge(slot, value),
                        None => {
                            target.insert(key, value);
                        }
                    }
                }
            }
            (target, over) => *target = over,
        }
    }

    fn raw(over: Value) -> RawConfig {
        let mut value = base();
        merge(&mut value, over);
        serde_json::from_value(value).unwrap()
    }

    fn cfg(over: Value) -> Result<Config, ConfigError> {
        Config::try_from(raw(over))
    }

    fn cfg_backend(backend: Value) -> Result<Config, ConfigError> {
        let mut value = base();
        value["backend"] = backend;
        let raw: RawConfig = serde_json::from_value(value).unwrap();
        Config::try_from(raw)
    }

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn without(key: &str) -> RawConfig {
        let mut value = base();
        value.as_object_mut().unwrap().remove(key);
        serde_json::from_value(value).unwrap()
    }

    fn type_names(types: &[StremioType]) -> Vec<&str> {
        types.iter().map(StremioType::as_str).collect()
    }

    #[test]
    fn config_required_and_defaults_table() {
        let config = cfg(json!({})).unwrap();
        assert_eq!(config.prefetch().unwrap().ahead.get(), 1);
        assert_eq!(config.metadata_timeout(), Duration::from_secs(90));
        assert_eq!(config.idle_release(), Duration::from_secs(60));
        assert_eq!(config.maintenance_interval(), Duration::from_secs(5));
        assert_eq!(config.addon_refresh(), Duration::from_secs(60));
        assert!(config.sources().is_empty());
        assert!(config.default_trackers().is_empty());
        assert!(config.metadata_source().is_none());

        #[rustfmt::skip]
        let required = ["host", "port", "baseUrl", "token", "cacheDir", "stateDir", "maxCacheBytes", "minFreeBytes", "backend"];
        for key in required {
            match Config::try_from(without(key)) {
                Err(ConfigError::Missing(missing)) => assert_eq!(missing, key),
                other => panic!("{key}: expected Missing, got {other:?}"),
            }
        }

        assert!(matches!(
            cfg(json!({ "maxCacheBytes": 0 })),
            Err(ConfigError::Limits(CacheLimitsError::ZeroMaxCache))
        ));
        assert_eq!(cfg(json!({ "port": 0 })).unwrap().listen().port, 0);
    }

    #[test]
    fn config_token_table() {
        let long = "a".repeat(128);
        let mixed = "a-_b".repeat(6);
        #[rustfmt::skip]
        let rows: &[(&str, bool)] = &[
            (T24, true),
            (&long, true),
            (&mixed, true),
            ("0123456789abcdefghijklm", false),
            (&format!("{}a", "a".repeat(128)), false),
            ("bad token!", false),
            (&"ä".repeat(24), false),
            ("", false),
        ];
        for (token, valid) in rows {
            assert_eq!(cfg(json!({ "token": token })).is_ok(), *valid, "{token:?}");
        }
    }

    #[test]
    fn config_base_url_table() {
        #[rustfmt::skip]
        let rows: &[(&str, Option<&str>)] = &[
            ("http://127.0.0.1:7810/", Some("http://127.0.0.1:7810")),
            ("https://cache.example///", Some("https://cache.example")),
            ("http://x/path/", Some("http://x/path")),
            ("ftp://x", None),
            ("not a url", None),
            ("", None),
        ];
        for (input, expected) in rows {
            let result = cfg(json!({ "baseUrl": input }));
            match expected {
                Some(expected) => {
                    assert_eq!(result.unwrap().base_url().as_str(), *expected, "{input}")
                }
                None => assert!(result.is_err(), "{input}"),
            }
        }

        let fixed = cfg(json!({})).unwrap();
        assert_eq!(
            fixed.clone().with_bound_port(4321).base_url().as_str(),
            "http://127.0.0.1:7810"
        );
        let ephemeral = cfg(json!({ "port": 0 })).unwrap();
        assert_eq!(
            ephemeral.clone().with_bound_port(4321).base_url().as_str(),
            "http://127.0.0.1:4321"
        );
        assert_eq!(ephemeral.listen().port, 0);
    }

    #[test]
    fn config_timing_table() {
        assert_eq!(cfg(json!({})).unwrap().prefetch().unwrap().ahead.get(), 1);
        assert!(
            cfg(json!({ "prefetchEpisodes": 0 }))
                .unwrap()
                .prefetch()
                .is_none()
        );
        assert_eq!(
            cfg(json!({ "prefetchEpisodes": 3 }))
                .unwrap()
                .prefetch()
                .unwrap()
                .ahead
                .get(),
            3
        );
        assert!(cfg(json!({ "prefetchEpisodes": 4 })).is_err());

        #[rustfmt::skip]
        let rows: &[(&str, u64, Duration)] = &[
            ("metadataTimeoutMs", 0, Duration::from_secs(90)),
            ("metadataTimeoutMs", 1, Duration::from_millis(1)),
            ("idleReleaseMs", 0, Duration::from_secs(60)),
            ("maintenanceIntervalMs", 0, Duration::from_secs(5)),
            ("addonRefreshMs", 0, Duration::from_secs(60)),
            ("addonRefreshMs", 1500, Duration::from_millis(1500)),
            ("metadataTimeoutMs", u64::MAX, Duration::from_millis(i32::MAX as u64)),
        ];
        for (key, value, expected) in rows {
            let config = cfg(json!({ (*key): value })).unwrap();
            let actual = match *key {
                "metadataTimeoutMs" => config.metadata_timeout(),
                "idleReleaseMs" => config.idle_release(),
                "maintenanceIntervalMs" => config.maintenance_interval(),
                _ => config.addon_refresh(),
            };
            assert_eq!(actual, *expected, "{key}={value}");
        }
    }

    #[test]
    fn config_sources_table() {
        fn count(sources: Value) -> usize {
            cfg(json!({ "sources": sources })).unwrap().sources().len()
        }

        let self_url = format!("http://127.0.0.1:7810/{T24}/x/manifest.json");
        #[rustfmt::skip]
        let counts: &[(Value, usize)] = &[
            (json!([{ "manifestUrl": "http://addon.example/manifest.json" }]), 1),
            (json!([{ "manifestUrl": "http://addon.example/manifest.json" }, { "manifestUrl": "http://addon.example/manifest.json" }]), 1),
            (json!([{ "manifestUrl": "http://addon.example/manifest.json", "manifest": { "id": "local.stremio.cache", "resources": ["stream"] } }]), 0),
            (json!([{ "manifestUrl": self_url }]), 0),
            (json!([{ "manifestUrl": format!("http://127.0.0.1:7810/{T24}x/manifest.json") }]), 1),
            (json!([{ "manifestUrl": "http://127.0.0.1:7810/other/manifest.json" }]), 1),
            (json!([{ "manifestUrl": "http://127.0.0.1:7811/x/manifest.json" }]), 1),
            (json!([{ "manifestUrl": "http://addon.example/stremio/v1" }]), 0),
            (json!([{ "manifestUrl": "not a url" }]), 0),
            (json!([{}, { "manifestUrl": 5 }, { "manifestUrl": "http://addon.example/manifest.json" }]), 1),
            (json!([{ "manifestUrl": "http://addon.example/manifest.json", "manifest": { "resources": ["catalog"] } }]), 0),
            (json!([{ "manifestUrl": "http://addon.example/manifest.json", "manifest": { "resources": ["meta"] } }]), 1),
        ];
        for (sources, expected) in counts {
            assert_eq!(count(sources.clone()), *expected, "{sources}");
        }

        let scoped = cfg(json!({ "sources": [{
            "manifestUrl": "http://addon.example/manifest.json",
            "manifest": { "resources": ["stream"], "types": ["movie"], "idPrefixes": ["tt"] }
        }] }))
        .unwrap();
        let scope = &scoped.sources()[0].manifest.stream[0];
        assert_eq!(type_names(scope.types.as_ref().unwrap()), ["movie"]);
        assert_eq!(scope.id_prefixes.as_deref(), Some(&["tt".to_string()][..]));

        let loose = cfg(json!({ "sources": [{
            "manifestUrl": "http://addon.example/manifest.json",
            "manifest": { "resources": ["stream"], "types": "movie", "idPrefixes": 5 }
        }] }))
        .unwrap();
        let scope = &loose.sources()[0].manifest.stream[0];
        assert!(scope.types.is_none());
        assert!(scope.id_prefixes.is_none());

        let object = cfg(json!({ "sources": [{
            "manifestUrl": "http://addon.example/manifest.json",
            "manifest": { "resources": [{ "name": "stream", "types": ["series"] }], "types": ["movie"] }
        }] }))
        .unwrap();
        assert_eq!(
            type_names(
                object.sources()[0].manifest.stream[0]
                    .types
                    .as_ref()
                    .unwrap()
            ),
            ["series"]
        );

        let defaulted = cfg(json!({ "sources": [{ "manifestUrl": "http://addon.example/manifest.json", "name": "Mine" }] })).unwrap();
        let source = &defaulted.sources()[0];
        assert_eq!(source.manifest.name, "Mine");
        assert_eq!(
            type_names(&source.manifest.types),
            ["movie", "series", "anime", "other"]
        );

        #[rustfmt::skip]
        let names: &[(Value, &str)] = &[
            (json!({ "manifestUrl": "http://addon.example/manifest.json", "name": "Mine", "manifest": { "resources": ["stream"] } }), "Mine"),
            (json!({ "manifestUrl": "http://addon.example/manifest.json" }), "Torrent"),
            (json!({ "manifestUrl": "http://addon.example/manifest.json", "name": "" }), "Torrent"),
            (json!({ "manifestUrl": "http://addon.example/manifest.json", "name": "", "manifest": { "id": "com.example", "resources": ["stream"] } }), "com.example"),
            (json!({ "manifestUrl": "http://addon.example/manifest.json", "manifest": { "id": "com.example", "resources": ["stream"] } }), "com.example"),
        ];
        for (entry, expected) in names {
            let config = cfg(json!({ "sources": [entry.clone()] })).unwrap();
            assert_eq!(config.sources()[0].manifest.name, *expected);
        }

        let default_port = cfg(json!({
            "baseUrl": "http://127.0.0.1",
            "sources": [{ "manifestUrl": format!("https://127.0.0.1/{T24}/manifest.json") }]
        }))
        .unwrap();
        assert!(default_port.sources().is_empty());

        let metadata =
            cfg(json!({ "metadataSource": "http://meta.example/manifest.json" })).unwrap();
        assert_eq!(
            metadata.metadata_source().unwrap().as_url().as_str(),
            "http://meta.example/manifest.json"
        );
        assert!(metadata.sources().is_empty());
        assert!(
            cfg(json!({ "metadataSource": "" }))
                .unwrap()
                .metadata_source()
                .is_none()
        );
        assert!(
            cfg(json!({ "metadataSource": format!("http://127.0.0.1:7810/{T24}/manifest.json") }))
                .unwrap()
                .metadata_source()
                .is_none()
        );
    }

    #[test]
    fn config_ignored_keys_table() {
        let plain = cfg(json!({})).unwrap();
        let ignored = cfg(json!({
            "autoDiscoverAddons": true,
            "preventSleep": true,
            "language": "fr",
            "stremioProfileDir": "/x",
            "unknownKey": 1
        }))
        .unwrap();
        assert_eq!(plain.listen(), ignored.listen());
        assert_eq!(plain.base_url().as_str(), ignored.base_url().as_str());
        assert_eq!(plain.token().as_str(), ignored.token().as_str());
        assert_eq!(
            plain.limits().max_cache().get(),
            ignored.limits().max_cache().get()
        );
        assert_eq!(
            plain.limits().min_free().get(),
            ignored.limits().min_free().get()
        );
        assert_eq!(
            plain.prefetch().map(|p| p.ahead.get()),
            ignored.prefetch().map(|p| p.ahead.get())
        );
        assert_eq!(plain.sources().len(), ignored.sources().len());
        assert_eq!(
            plain.default_trackers().len(),
            ignored.default_trackers().len()
        );
        assert_eq!(plain.metadata_timeout(), ignored.metadata_timeout());
        assert_eq!(plain.idle_release(), ignored.idle_release());
        assert_eq!(plain.maintenance_interval(), ignored.maintenance_interval());
        assert_eq!(plain.addon_refresh(), ignored.addon_refresh());
    }

    #[test]
    fn config_backend_table() {
        let config = cfg(json!({ "backend": {
            "kind": "qbittorrent",
            "url": "http://127.0.0.1:8080",
            "username": "admin",
            "passwordFile": "/run/secret",
            "category": "debrief"
        } }))
        .unwrap();
        match config.backend() {
            BackendConfig::QBittorrent {
                url,
                username,
                password_file,
                category,
            } => {
                assert_eq!(url.as_str(), "http://127.0.0.1:8080/");
                assert_eq!(username.as_deref(), Some("admin"));
                assert_eq!(password_file.as_deref(), Some(Path::new("/run/secret")));
                assert_eq!(category.as_deref(), Some("debrief"));
            }
            BackendConfig::Native { .. } => panic!("expected qbittorrent backend"),
        }

        let bypass =
            cfg(json!({ "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:8080" } }))
                .unwrap();
        match bypass.backend() {
            BackendConfig::QBittorrent {
                username,
                password_file,
                ..
            } => {
                assert!(username.is_none());
                assert!(password_file.is_none());
            }
            BackendConfig::Native { .. } => panic!("expected qbittorrent backend"),
        }

        assert!(cfg(json!({ "backend": { "kind": "qbittorrent", "url": "http://127.0.0.1:8080", "passwordFile": "/nope/missing" } })).is_ok());
        assert!(matches!(
            cfg_backend(json!({ "kind": "transmission", "url": "http://127.0.0.1:8080" })),
            Err(ConfigError::Invalid(key)) if key == "backend.kind"
        ));
        assert!(cfg(json!({ "backend": { "kind": "qbittorrent", "url": "nope" } })).is_err());
        assert!(
            cfg(json!({ "backend": { "kind": "qbittorrent", "url": "ftp://127.0.0.1" } })).is_err()
        );
        let empty = cfg(json!({ "backend": {
            "kind": "qbittorrent",
            "url": "http://127.0.0.1:8080",
            "username": "",
            "passwordFile": "",
            "category": "",
            "unknownBackendKey": 1
        } }))
        .unwrap();
        match empty.backend() {
            BackendConfig::QBittorrent {
                username,
                password_file,
                category,
                ..
            } => {
                assert!(username.is_none());
                assert!(password_file.is_none());
                assert!(category.is_none());
            }
            BackendConfig::Native { .. } => panic!("expected qbittorrent backend"),
        }

        let native = cfg_backend(json!({ "kind": "native" })).unwrap();
        match native.backend() {
            BackendConfig::Native {
                listen_port,
                dht,
                upnp,
                max_streams,
            } => {
                assert_eq!(*listen_port, 4240);
                assert!(*dht);
                assert!(!*upnp);
                assert_eq!(max_streams.get(), 64);
            }
            BackendConfig::QBittorrent { .. } => panic!("expected native backend"),
        }

        let explicit = cfg_backend(json!({
            "kind": "native",
            "listenPort": 6881,
            "dht": false,
            "upnp": true,
            "maxStreams": 7
        }))
        .unwrap();
        match explicit.backend() {
            BackendConfig::Native {
                listen_port,
                dht,
                upnp,
                max_streams,
            } => {
                assert_eq!(*listen_port, 6881);
                assert!(!*dht);
                assert!(*upnp);
                assert_eq!(max_streams.get(), 7);
            }
            BackendConfig::QBittorrent { .. } => panic!("expected native backend"),
        }

        let buffer = Arc::new(Mutex::new(Vec::new()));
        let (native_ignores_qbit_keys, qbit_ignores_native_keys) = {
            let subscriber = tracing_subscriber::fmt()
                .with_writer(Capture(buffer.clone()))
                .with_max_level(tracing::Level::WARN)
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                (
                    cfg_backend(json!({
                        "kind": "native",
                        "url": "http://127.0.0.1:8080",
                        "username": "admin",
                        "passwordFile": "/run/secret",
                        "category": "debrief",
                        "listenPort": 9999
                    }))
                    .unwrap(),
                    cfg_backend(json!({
                        "kind": "qbittorrent",
                        "url": "http://127.0.0.1:8080",
                        "listenPort": 9999,
                        "dht": false,
                        "upnp": true,
                        "maxStreams": 3
                    }))
                    .unwrap(),
                )
            })
        };
        match native_ignores_qbit_keys.backend() {
            BackendConfig::Native { listen_port, .. } => assert_eq!(*listen_port, 9999),
            BackendConfig::QBittorrent { .. } => panic!("expected native backend"),
        }
        match qbit_ignores_native_keys.backend() {
            BackendConfig::QBittorrent { url, .. } => {
                assert_eq!(url.as_str(), "http://127.0.0.1:8080/")
            }
            BackendConfig::Native { .. } => panic!("expected qbittorrent backend"),
        }
        let log = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        for key in [
            "url",
            "username",
            "passwordFile",
            "category",
            "listenPort",
            "dht",
            "upnp",
            "maxStreams",
        ] {
            assert!(log.contains(key), "no warning mentions {key}: {log}");
        }
        assert!(
            !log.contains("/run/secret"),
            "ignored key value leaked: {log}"
        );

        assert!(matches!(
            cfg_backend(json!({ "kind": "qbittorrent" })),
            Err(ConfigError::Invalid(key)) if key == "backend.url"
        ));
        assert!(matches!(
            cfg_backend(json!({ "kind": "native", "maxStreams": 0 })),
            Err(ConfigError::Invalid(key)) if key == "backend.maxStreams"
        ));
        assert!(matches!(
            cfg_backend(json!({ "kind": "native", "listenPort": 0 })),
            Err(ConfigError::Invalid(key)) if key == "backend.listenPort"
        ));
        assert!(matches!(
            Config::try_from(without("backend")),
            Err(ConfigError::Missing("backend"))
        ));
    }

    #[test]
    fn config_debug_redacts_secrets_table() {
        let raw = raw(json!({
            "token": T24,
            "metadataSource": "http://meta.example/manifest.json",
            "defaultTrackers": ["https://tracker.example/announce?passkey=tracker-secret"],
            "sources": [{ "manifestUrl": "http://user:source-secret@127.0.0.1:1/manifest.json" }],
            "backend": {
                "kind": "qbittorrent",
                "url": "http://user:backend-secret@127.0.0.1:8080",
                "username": "backend-user",
                "passwordFile": "/run/secrets/password-file"
            }
        }));
        let config = Config::try_from(raw.clone()).unwrap();
        let source = raw.sources.as_ref().unwrap()[0].clone();
        let backend = raw.backend.as_ref().unwrap().clone();
        let outputs = [
            format!("{raw:?}"),
            format!("{source:?}"),
            format!("{backend:?}"),
            format!("{config:?}"),
            format!("{:?}", config.token()),
            format!("{:?}", config.backend()),
        ];
        for secret in [
            T24,
            "source-secret",
            "tracker-secret",
            "backend-secret",
            "backend-user",
            "password-file",
            "meta.example",
        ] {
            for output in &outputs {
                assert!(!output.contains(secret), "{secret} leaked in {output}");
            }
        }
    }

    #[test]
    fn config_from_json_reports_location_without_values() {
        let config = Config::from_json(&base().to_string()).unwrap();
        assert_eq!(config.token().as_str(), T24);

        let error =
            Config::from_json("{\n  \"port\": \"secret-value\",\n  \"token\": \"secret-token\"\n}")
                .unwrap_err()
                .to_string();
        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("column"), "{error}");
        assert!(error.contains("port"), "{error}");
        assert!(!error.contains("secret-value"), "{error}");
        assert!(!error.contains("secret-token"), "{error}");

        let missing = Config::from_json("{\"host\": \"127.0.0.1\"}")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("port"), "{missing}");
    }
}
