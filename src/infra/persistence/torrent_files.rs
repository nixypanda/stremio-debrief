use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::AsyncWriteExt;

use crate::domain::torrent::InfoHash;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn torrent_path(state_dir: &Path, hash: InfoHash) -> PathBuf {
    state_dir.join("torrents").join(format!("{hash}.torrent"))
}

pub(crate) async fn write_torrent_file(
    state_dir: &Path,
    hash: InfoHash,
    bytes: &[u8],
) -> io::Result<()> {
    let dir = state_dir.join("torrents");
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(&dir).await?;
    let final_path = torrent_path(state_dir, hash);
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
        return Err(error);
    }
    Ok(())
}

async fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    file.write_all(bytes).await?;
    file.sync_all().await
}

#[derive(Debug)]
pub(crate) enum CacheDirError {
    UnsafePath,
    Io(io::Error),
}

impl fmt::Display for CacheDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsafePath => f.write_str("unsafe path"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CacheDirError {}

pub(crate) async fn remove_cache_dir(
    cache_dir: &Path,
    hash: InfoHash,
) -> Result<(), CacheDirError> {
    let dir = cache_dir.join(hash.to_string());
    let metadata = match tokio::fs::symlink_metadata(&dir).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(CacheDirError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(CacheDirError::UnsafePath);
    }
    let cache = tokio::fs::canonicalize(cache_dir)
        .await
        .map_err(CacheDirError::Io)?;
    let resolved = tokio::fs::canonicalize(&dir)
        .await
        .map_err(CacheDirError::Io)?;
    if resolved != cache.join(hash.to_string()) {
        return Err(CacheDirError::UnsafePath);
    }
    match tokio::fs::remove_dir_all(&resolved).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CacheDirError::Io(error)),
    }
}
