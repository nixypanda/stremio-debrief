use std::path::PathBuf;

use url::Url;

use crate::core::prefetch::MetaVideo;
use crate::core::stremio::{
    AddonManifest, ContentRef, ManifestUrl, SourceId, StreamAddonUrl, StreamCandidate,
    StreamExtras, StremioType,
};
use crate::core::torrent::MetaInfo;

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
        todo!()
    }

    pub fn configured_manifests(&self) -> Vec<(SourceId, AddonManifest)> {
        todo!()
    }

    pub async fn streams(&self, content: &ContentRef) -> Vec<(SourceId, Vec<StreamCandidate>)> {
        todo!()
    }

    pub async fn meta(
        &self,
        source: &ManifestUrl,
        kind: &StremioType,
        id: &str,
    ) -> Result<Vec<MetaVideo>, AddonError> {
        todo!()
    }

    pub async fn meta_sources(&self, kind: &StremioType, id: &str) -> Vec<ManifestUrl> {
        todo!()
    }

    pub async fn torrent(&self, url: &Url, extra: &StreamExtras) -> Result<MetaInfo, AddonError> {
        todo!()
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
