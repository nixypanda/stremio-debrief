use std::path::PathBuf;

use url::Url;

use crate::backend::{
    BackendError, BackendRef, BackendTorrentStatus, Capabilities, DownloadBackend, Locator,
    Metadata, TorrentSource,
};
use crate::core::torrent::{Availability, ChosenFile, FileIdx, TorrentRef};

pub struct QbitBackend {
    client: reqwest::Client,
    base_url: Url,
    username: Option<String>,
    password: String,
    category: String,
    cache_dir: PathBuf,
}

impl QbitBackend {
    pub fn new(
        url: Url,
        username: Option<String>,
        password: String,
        category: Option<String>,
        cache_dir: PathBuf,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: url,
            username,
            password,
            category: category.unwrap_or_else(|| String::from("stremio-debrief")),
            cache_dir,
        }
    }
}

impl DownloadBackend for QbitBackend {
    fn capabilities(&self) -> Capabilities {
        todo!()
    }

    async fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> Result<BackendRef, BackendError> {
        todo!()
    }

    async fn metadata(&self, r: &BackendRef) -> Result<Metadata, BackendError> {
        todo!()
    }

    async fn export(&self, r: &BackendRef) -> Result<Vec<u8>, BackendError> {
        todo!()
    }

    async fn select(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        todo!()
    }

    async fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> Result<(), BackendError> {
        todo!()
    }

    async fn availability(
        &self,
        r: &BackendRef,
        f: &ChosenFile,
    ) -> Result<Availability, BackendError> {
        todo!()
    }

    async fn locate(&self, r: &BackendRef, f: &ChosenFile) -> Result<Locator, BackendError> {
        todo!()
    }

    async fn status(&self) -> Result<Vec<BackendTorrentStatus>, BackendError> {
        todo!()
    }

    async fn stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        todo!()
    }

    async fn remove(&self, r: &BackendRef, delete_data: bool) -> Result<(), BackendError> {
        todo!()
    }
}
