use std::path::Path;

use sqlx::SqlitePool;

use crate::core::cache::TorrentEntry;
use crate::core::prefetch::PlaybackCursor;
use crate::core::torrent::InfoHash;

pub struct Store {
    pool: SqlitePool,
}

impl Store {
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        todo!()
    }

    pub async fn load_torrents(&self) -> Result<Vec<TorrentEntry>, StoreError> {
        todo!()
    }

    pub async fn load_cursor(&self) -> Result<Option<PlaybackCursor>, StoreError> {
        todo!()
    }

    pub async fn save_torrent(&self, entry: &TorrentEntry) -> Result<(), StoreError> {
        todo!()
    }

    pub async fn delete_torrent(&self, hash: InfoHash) -> Result<(), StoreError> {
        todo!()
    }

    pub async fn save_cursor(&self, cursor: Option<&PlaybackCursor>) -> Result<(), StoreError> {
        todo!()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("corrupt row: {0}")]
    Corrupt(String),
}
