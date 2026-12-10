use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use sea_query::{Expr, ExprTrait, Iden, OnConflict, Order, Query, SqliteQueryBuilder};
use sea_query_sqlx::SqlxValues;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteRow, SqliteSynchronous};
use sqlx::{AssertSqlSafe, Row, Sqlite, SqlitePool};

use crate::core::cache::{
    CachedFile, FileFailure, FileProgress, Intent, Origin, PeerHints, RunState, TorrentEntry,
};
use crate::core::prefetch::PlaybackCursor;
use crate::core::stremio::{ContentId, ContentRef, ManifestUrl, SourceId, StremioType};
use crate::core::torrent::{FileIdx, InfoHash, MediaType, Tracker, WebSeed};
use crate::stdx::measure::{ByteLen, ByteSize};
use crate::stdx::path::RelPath;
use crate::stdx::time::Timestamp;

pub struct Store {
    pool: SqlitePool,
}

impl Store {
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn load_torrents(&self) -> Result<Vec<TorrentEntry>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let torrent_rows = sqlx::query("SELECT hash, run, peers_json FROM torrents ORDER BY rowid")
            .fetch_all(&mut *tx)
            .await?;

        let (sql, values) = Query::select()
            .columns([
                Files::Hash,
                Files::Idx,
                Files::Path,
                Files::Len,
                Files::Kind,
                Files::ContentId,
                Files::SourceId,
                Files::Intent,
                Files::PrefetchParent,
                Files::LastAccess,
                Files::AddedAt,
                Files::Progress,
                Files::Failure,
                Files::PausedDownloaded,
            ])
            .from(Files::Table)
            .order_by(Files::AddedAt, Order::Asc)
            .order_by(Files::Hash, Order::Asc)
            .order_by(Files::Idx, Order::Asc)
            .build(SqliteQueryBuilder);
        let file_rows = sqlx::query_with(AssertSqlSafe(sql), SqlxValues(values))
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;

        let mut headers: HashMap<InfoHash, TorrentHeader> = HashMap::new();
        for row in torrent_rows {
            let hash = parse_hash(&col::<String>(&row, Torrents::Hash)?)?;
            let run = parse_run(&col::<String>(&row, Torrents::Run)?)?;
            let peers = parse_peers(&col::<String>(&row, Torrents::PeersJson)?)?;
            headers.insert(hash, TorrentHeader { run, peers });
        }

        let mut grouped: Vec<(InfoHash, Vec<CachedFile>)> = Vec::new();
        let mut position: HashMap<InfoHash, usize> = HashMap::new();
        for row in file_rows {
            let hash = parse_hash(&col::<String>(&row, Files::Hash)?)?;
            if !headers.contains_key(&hash) {
                return Err(StoreError::Corrupt("files.hash".into()));
            }
            let file = cached_file(&row)?;
            let at = *position.entry(hash).or_insert_with(|| {
                grouped.push((hash, Vec::new()));
                grouped.len() - 1
            });
            grouped[at].1.push(file);
        }

        let mut entries = Vec::with_capacity(grouped.len());
        for (hash, files) in grouped {
            let Some(header) = headers.remove(&hash) else {
                return Err(StoreError::Corrupt("files.hash".into()));
            };
            let entry = TorrentEntry::restore(hash, header.peers, header.run, files)
                .ok_or_else(|| StoreError::Corrupt("files".into()))?;
            entries.push(entry);
        }
        if !headers.is_empty() {
            return Err(StoreError::Corrupt("torrents.files".into()));
        }
        Ok(entries)
    }

    pub async fn load_cursor(&self) -> Result<Option<PlaybackCursor>, StoreError> {
        let row = sqlx::query(
            "SELECT kind, content_id, hash, source_id, metadata_source FROM playback_cursor WHERE singleton = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let kind = StremioType::parse(&col::<String>(&row, Cursor::Kind)?)
            .ok_or_else(|| StoreError::Corrupt("playback_cursor.kind".into()))?;
        if !kind.is_episodic() {
            return Err(StoreError::Corrupt("playback_cursor.kind".into()));
        }
        let ContentId::Episode(episode) = content_id(&col::<String>(&row, Cursor::ContentId)?)
        else {
            return Err(StoreError::Corrupt("playback_cursor.content_id".into()));
        };
        let hash = parse_hash(&col::<String>(&row, Cursor::Hash)?)?;
        let source = SourceId::new(col::<String>(&row, Cursor::SourceId)?);
        let metadata_source = col::<Option<String>>(&row, Cursor::MetadataSource)?
            .map(|raw| ManifestUrl::parse(&raw))
            .transpose()
            .map_err(|_| StoreError::Corrupt("playback_cursor.metadata_source".into()))?;
        Ok(Some(PlaybackCursor {
            kind,
            episode,
            hash,
            source,
            metadata_source,
        }))
    }

    pub async fn save_torrent(&self, entry: &TorrentEntry) -> Result<(), StoreError> {
        let hash = entry.hash().to_string();
        let run = run_text(entry.run());
        let peers = peers_text(entry.peers());
        let mut files = Vec::new();
        for file in entry.files() {
            files.push(FileRow::encode(&hash, file)?);
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let (sql, values) = Query::insert()
            .into_table(Torrents::Table)
            .columns([Torrents::Hash, Torrents::Run, Torrents::PeersJson])
            .values_panic([Expr::val(hash.clone()), Expr::val(run), Expr::val(peers)])
            .on_conflict(
                OnConflict::column(Torrents::Hash)
                    .update_columns([Torrents::Run, Torrents::PeersJson])
                    .to_owned(),
            )
            .build(SqliteQueryBuilder);
        sqlx::query_with(AssertSqlSafe(sql), SqlxValues(values))
            .execute(&mut *tx)
            .await?;

        for row in &files {
            let (sql, values) = row.upsert();
            sqlx::query_with(AssertSqlSafe(sql), values)
                .execute(&mut *tx)
                .await?;
        }

        let keep: Vec<i64> = files.iter().map(|row| row.idx).collect();
        let (sql, values) = Query::delete()
            .from_table(Files::Table)
            .and_where(Expr::col(Files::Hash).eq(hash))
            .and_where(Expr::col(Files::Idx).is_not_in(keep))
            .build(SqliteQueryBuilder);
        sqlx::query_with(AssertSqlSafe(sql), SqlxValues(values))
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_torrent(&self, hash: InfoHash) -> Result<(), StoreError> {
        let (sql, values) = Query::delete()
            .from_table(Torrents::Table)
            .and_where(Expr::col(Torrents::Hash).eq(hash.to_string()))
            .build(SqliteQueryBuilder);
        sqlx::query_with(AssertSqlSafe(sql), SqlxValues(values))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn save_cursor(&self, cursor: Option<&PlaybackCursor>) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        match cursor {
            None => {
                let (sql, values) = Query::delete()
                    .from_table(Cursor::Table)
                    .build(SqliteQueryBuilder);
                sqlx::query_with(AssertSqlSafe(sql), SqlxValues(values))
                    .execute(&mut *tx)
                    .await?;
            }
            Some(cursor) => {
                let content_id = ContentId::Episode(cursor.episode.clone()).to_string();
                let metadata_source = cursor
                    .metadata_source
                    .as_ref()
                    .map(|url| url.as_url().to_string());
                let (sql, values) = Query::insert()
                    .into_table(Cursor::Table)
                    .columns([
                        Cursor::Singleton,
                        Cursor::Kind,
                        Cursor::ContentId,
                        Cursor::Hash,
                        Cursor::SourceId,
                        Cursor::MetadataSource,
                    ])
                    .values_panic([
                        Expr::val(1_i64),
                        Expr::val(cursor.kind.as_str()),
                        Expr::val(content_id),
                        Expr::val(cursor.hash.to_string()),
                        Expr::val(cursor.source.as_str()),
                        Expr::val(metadata_source),
                    ])
                    .on_conflict(
                        OnConflict::column(Cursor::Singleton)
                            .update_columns([
                                Cursor::Kind,
                                Cursor::ContentId,
                                Cursor::Hash,
                                Cursor::SourceId,
                                Cursor::MetadataSource,
                            ])
                            .to_owned(),
                    )
                    .build(SqliteQueryBuilder);
                sqlx::query_with(AssertSqlSafe(sql), SqlxValues(values))
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("corrupt row: {0}")]
    Corrupt(String),
    #[error("{0} does not fit in an SQLite INTEGER")]
    TooLarge(&'static str),
}

struct TorrentHeader {
    run: RunState,
    peers: PeerHints,
}

struct FileRow {
    hash: String,
    idx: i64,
    path: String,
    len: i64,
    kind: String,
    content_id: String,
    source_id: String,
    intent: &'static str,
    prefetch_parent: Option<String>,
    last_access: i64,
    added_at: i64,
    progress: &'static str,
    failure: Option<String>,
    paused_downloaded: i64,
}

impl FileRow {
    fn encode(hash: &str, file: &CachedFile) -> Result<Self, StoreError> {
        let (intent, prefetch_parent) = intent_parts(&file.intent);
        let (progress, failure) = progress_parts(&file.progress);
        Ok(Self {
            hash: hash.to_string(),
            idx: i64::from(file.idx.get()),
            path: file
                .path
                .as_path()
                .to_str()
                .ok_or_else(|| StoreError::Corrupt("files.path".into()))?
                .to_string(),
            len: i64::try_from(file.len.get()).map_err(|_| StoreError::TooLarge("files.len"))?,
            kind: file.origin.content.kind.as_str().to_string(),
            content_id: file.origin.content.id.to_string(),
            source_id: file.origin.source.as_str().to_string(),
            intent,
            prefetch_parent,
            last_access: i64::from(file.last_access),
            added_at: i64::from(file.added_at),
            progress,
            failure,
            paused_downloaded: i64::try_from(file.paused_downloaded.get())
                .map_err(|_| StoreError::TooLarge("files.paused_downloaded"))?,
        })
    }

    fn upsert(&self) -> (String, SqlxValues) {
        let (sql, values) = Query::insert()
            .into_table(Files::Table)
            .columns([
                Files::Hash,
                Files::Idx,
                Files::Path,
                Files::Len,
                Files::Kind,
                Files::ContentId,
                Files::SourceId,
                Files::Intent,
                Files::PrefetchParent,
                Files::LastAccess,
                Files::AddedAt,
                Files::Progress,
                Files::Failure,
                Files::PausedDownloaded,
            ])
            .values_panic([
                Expr::val(self.hash.clone()),
                Expr::val(self.idx),
                Expr::val(self.path.clone()),
                Expr::val(self.len),
                Expr::val(self.kind.clone()),
                Expr::val(self.content_id.clone()),
                Expr::val(self.source_id.clone()),
                Expr::val(self.intent),
                Expr::val(self.prefetch_parent.clone()),
                Expr::val(self.last_access),
                Expr::val(self.added_at),
                Expr::val(self.progress),
                Expr::val(self.failure.clone()),
                Expr::val(self.paused_downloaded),
            ])
            .on_conflict(
                OnConflict::columns([Files::Hash, Files::Idx])
                    .update_columns([
                        Files::Path,
                        Files::Len,
                        Files::Kind,
                        Files::ContentId,
                        Files::SourceId,
                        Files::Intent,
                        Files::PrefetchParent,
                        Files::LastAccess,
                        Files::AddedAt,
                        Files::Progress,
                        Files::Failure,
                        Files::PausedDownloaded,
                    ])
                    .to_owned(),
            )
            .build(SqliteQueryBuilder);
        (sql, SqlxValues(values))
    }
}

fn cached_file(row: &SqliteRow) -> Result<CachedFile, StoreError> {
    let idx = u32::try_from(col::<i64>(row, Files::Idx)?)
        .map_err(|_| StoreError::Corrupt("files.idx".into()))?;
    let path = RelPath::parse(&col::<String>(row, Files::Path)?)
        .map_err(|_| StoreError::Corrupt("files.path".into()))?;
    let len = u64::try_from(col::<i64>(row, Files::Len)?)
        .ok()
        .and_then(ByteLen::new)
        .ok_or_else(|| StoreError::Corrupt("files.len".into()))?;
    let kind = StremioType::parse(&col::<String>(row, Files::Kind)?)
        .ok_or_else(|| StoreError::Corrupt("files.kind".into()))?;
    let content = content_id(&col::<String>(row, Files::ContentId)?);
    let origin = Origin {
        content: ContentRef { kind, id: content },
        source: SourceId::new(col::<String>(row, Files::SourceId)?),
    };
    let intent = parse_intent(
        &col::<String>(row, Files::Intent)?,
        col::<Option<String>>(row, Files::PrefetchParent)?.as_deref(),
    )?;
    let progress = parse_progress(
        &col::<String>(row, Files::Progress)?,
        col::<Option<String>>(row, Files::Failure)?.as_deref(),
    )?;
    let paused_downloaded = u64::try_from(col::<i64>(row, Files::PausedDownloaded)?)
        .map(ByteSize::new)
        .map_err(|_| StoreError::Corrupt("files.paused_downloaded".into()))?;
    Ok(CachedFile {
        idx: FileIdx::new(idx),
        media: MediaType::from_path(path.as_path()),
        path,
        len,
        origin,
        intent,
        last_access: Timestamp::from(col::<i64>(row, Files::LastAccess)?),
        added_at: Timestamp::from(col::<i64>(row, Files::AddedAt)?),
        progress,
        paused_downloaded,
    })
}

fn col<'r, T>(row: &'r SqliteRow, name: impl Iden) -> Result<T, StoreError>
where
    T: sqlx::Decode<'r, Sqlite> + sqlx::Type<Sqlite>,
{
    let name = name.to_string();
    row.try_get(name.as_str())
        .map_err(|_| StoreError::Corrupt(name))
}

fn parse_hash(raw: &str) -> Result<InfoHash, StoreError> {
    let canonical = raw.len() == 40
        && raw
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !canonical {
        return Err(StoreError::Corrupt("info hash".into()));
    }
    raw.parse()
        .map_err(|_| StoreError::Corrupt("info hash".into()))
}

fn run_text(run: RunState) -> &'static str {
    match run {
        RunState::Active => "active",
        RunState::Paused => "paused",
    }
}

fn parse_run(raw: &str) -> Result<RunState, StoreError> {
    match raw {
        "active" => Ok(RunState::Active),
        "paused" => Ok(RunState::Paused),
        _ => Err(StoreError::Corrupt("torrents.run".into())),
    }
}

fn peers_text(peers: &PeerHints) -> String {
    serde_json::json!({
        "trackers": peers.trackers.iter().map(|tracker| tracker.url().as_str()).collect::<Vec<_>>(),
        "webSeeds": peers.web_seeds.iter().map(|seed| seed.url().as_str()).collect::<Vec<_>>(),
        "private": peers.private,
    })
    .to_string()
}

fn parse_peers(raw: &str) -> Result<PeerHints, StoreError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| StoreError::Corrupt("torrents.peers_json".into()))?;
    let list = |key: &str| -> Result<&Vec<serde_json::Value>, StoreError> {
        value
            .get(key)
            .and_then(|item| item.as_array())
            .ok_or_else(|| StoreError::Corrupt("torrents.peers_json".into()))
    };
    let trackers = list("trackers")?
        .iter()
        .map(|item| {
            item.as_str()
                .and_then(Tracker::parse)
                .ok_or_else(|| StoreError::Corrupt("peers.trackers".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let web_seeds = list("webSeeds")?
        .iter()
        .map(|item| {
            item.as_str()
                .and_then(WebSeed::parse)
                .ok_or_else(|| StoreError::Corrupt("peers.web_seeds".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let private = value
        .get("private")
        .and_then(|item| item.as_bool())
        .ok_or_else(|| StoreError::Corrupt("torrents.peers_json".into()))?;
    Ok(PeerHints {
        trackers,
        web_seeds,
        private,
    })
}

fn content_id(raw: &str) -> ContentId {
    match raw.parse() {
        Ok(id) => id,
        Err(never) => match never {},
    }
}

fn intent_parts(intent: &Intent) -> (&'static str, Option<String>) {
    match intent {
        Intent::Playback => ("playback", None),
        Intent::Prefetch { parent } => (
            "prefetch",
            Some(ContentId::Episode(parent.clone()).to_string()),
        ),
    }
}

fn parse_intent(intent: &str, parent: Option<&str>) -> Result<Intent, StoreError> {
    match (intent, parent) {
        ("playback", None) => Ok(Intent::Playback),
        ("prefetch", Some(raw)) => match content_id(raw) {
            ContentId::Episode(parent) => Ok(Intent::Prefetch { parent }),
            _ => Err(StoreError::Corrupt("files.prefetch_parent".into())),
        },
        _ => Err(StoreError::Corrupt("files.intent".into())),
    }
}

fn progress_parts(progress: &FileProgress) -> (&'static str, Option<String>) {
    match progress {
        FileProgress::Downloading => ("downloading", None),
        FileProgress::Complete => ("complete", None),
        FileProgress::Failed(failure) => ("failed", Some(failure_text(failure))),
    }
}

fn failure_text(failure: &FileFailure) -> String {
    match failure {
        FileFailure::MetadataTimeout => "metadata_timeout".to_string(),
        FileFailure::NoDisk => "no_disk".to_string(),
        FileFailure::Backend(message) => format!("backend:{message}"),
    }
}

fn parse_progress(progress: &str, failure: Option<&str>) -> Result<FileProgress, StoreError> {
    match (progress, failure) {
        ("downloading", None) => Ok(FileProgress::Downloading),
        ("complete", None) => Ok(FileProgress::Complete),
        ("failed", Some(raw)) => Ok(FileProgress::Failed(parse_failure(raw)?)),
        _ => Err(StoreError::Corrupt("files.progress".into())),
    }
}

fn parse_failure(raw: &str) -> Result<FileFailure, StoreError> {
    match raw {
        "metadata_timeout" => Ok(FileFailure::MetadataTimeout),
        "no_disk" => Ok(FileFailure::NoDisk),
        _ => raw
            .strip_prefix("backend:")
            .map(|message| FileFailure::Backend(message.to_string()))
            .ok_or_else(|| StoreError::Corrupt("files.failure".into())),
    }
}

#[derive(Iden)]
enum Torrents {
    Table,
    Hash,
    Run,
    PeersJson,
}

#[derive(Iden)]
enum Files {
    Table,
    Hash,
    Idx,
    Path,
    Len,
    Kind,
    ContentId,
    SourceId,
    Intent,
    PrefetchParent,
    LastAccess,
    AddedAt,
    Progress,
    Failure,
    PausedDownloaded,
}

#[derive(Iden)]
#[iden(rename = "playback_cursor")]
enum Cursor {
    Table,
    Singleton,
    Kind,
    ContentId,
    Hash,
    SourceId,
    MetadataSource,
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use sqlx::Connection;
    use sqlx::sqlite::SqliteConnection;
    use tempfile::TempDir;

    use super::*;
    use crate::core::cache::Origin;
    use crate::core::stremio::{ContentRef, Episode, ImdbId};
    use crate::core::torrent::{FileIdx, MediaType};

    const A: u8 = b'A';
    const B: u8 = b'B';

    fn ts(ms: i64) -> Timestamp {
        Timestamp::from_millis(ms)
    }

    fn hash(code: u8) -> InfoHash {
        format!("{code:02x}").repeat(20).parse().expect("hash")
    }

    fn episode(season: u32, number: u32) -> Episode {
        Episode {
            series: ImdbId::parse("tt1").expect("series"),
            season,
            number,
        }
    }

    fn origin(kind: &str, id: &str, source: &str) -> Origin {
        Origin {
            content: ContentRef {
                kind: StremioType::parse(kind).expect("kind"),
                id: id.parse().expect("content id"),
            },
            source: SourceId::new(source),
        }
    }

    fn peers() -> PeerHints {
        PeerHints {
            trackers: vec![
                Tracker::parse("udp://tracker.example:1337/announce").expect("tracker"),
                Tracker::parse("https://tracker.example/announce?key=k").expect("tracker"),
            ],
            web_seeds: vec![WebSeed::parse("https://seed.example/file").expect("web seed")],
            private: true,
        }
    }

    fn file(idx: u32, path: &str, added_at: i64) -> CachedFile {
        CachedFile {
            idx: FileIdx::new(idx),
            path: RelPath::parse(path).expect("path"),
            len: ByteLen::new(1000 + u64::from(idx)).expect("len"),
            media: MediaType::from_path(Path::new(path)),
            origin: origin("series", "tt1:1:1", "addon"),
            intent: Intent::Playback,
            last_access: ts(5),
            added_at: ts(added_at),
            progress: FileProgress::Complete,
            paused_downloaded: ByteSize::new(0),
        }
    }

    fn entry(code: u8, run: RunState, files: Vec<CachedFile>) -> TorrentEntry {
        TorrentEntry::restore(hash(code), peers(), run, files).expect("non-empty unique files")
    }

    fn assert_same(expected: &TorrentEntry, actual: &TorrentEntry) {
        assert_eq!(expected.hash(), actual.hash());
        assert_eq!(expected.run(), actual.run());
        assert_eq!(expected.peers().private, actual.peers().private);
        assert_eq!(expected.peers().trackers, actual.peers().trackers);
        assert_eq!(expected.peers().web_seeds, actual.peers().web_seeds);
        let expected_files: Vec<&CachedFile> = expected.files().collect();
        let actual_files: Vec<&CachedFile> = actual.files().collect();
        assert_eq!(expected_files.len(), actual_files.len());
        for (expected, actual) in expected_files.into_iter().zip(actual_files) {
            assert_eq!(expected.idx, actual.idx);
            assert_eq!(expected.path, actual.path);
            assert_eq!(expected.len, actual.len);
            assert_eq!(expected.media, actual.media);
            assert_eq!(expected.origin, actual.origin);
            assert_eq!(expected.intent, actual.intent);
            assert_eq!(expected.last_access, actual.last_access);
            assert_eq!(expected.added_at, actual.added_at);
            assert_eq!(expected.progress, actual.progress);
            assert_eq!(expected.paused_downloaded, actual.paused_downloaded);
        }
    }

    async fn count(table: &str, pool: &SqlitePool) -> i64 {
        let sql = format!("SELECT count(*) FROM {table}");
        sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .expect("count")
    }

    #[tokio::test]
    async fn store_round_trip_table() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("state.sqlite3");
        let a = entry(
            A,
            RunState::Active,
            vec![
                CachedFile {
                    idx: FileIdx::new(0),
                    path: RelPath::parse("Show/a.mkv").expect("path"),
                    len: ByteLen::new(1234).expect("len"),
                    media: MediaType::from_path(Path::new("Show/a.mkv")),
                    origin: origin("series", "tt1:2:3", "torrentio"),
                    intent: Intent::Playback,
                    last_access: ts(11),
                    added_at: ts(1),
                    progress: FileProgress::Complete,
                    paused_downloaded: ByteSize::new(7),
                },
                CachedFile {
                    idx: FileIdx::new(1),
                    path: RelPath::parse("Show/b.srt").expect("path"),
                    len: ByteLen::new(99).expect("len"),
                    media: MediaType::from_path(Path::new("Show/b.srt")),
                    origin: origin("series", "tt1:2:3", "torrentio"),
                    intent: Intent::Prefetch {
                        parent: episode(2, 3),
                    },
                    last_access: ts(12),
                    added_at: ts(2),
                    progress: FileProgress::Failed(FileFailure::Backend("boom".into())),
                    paused_downloaded: ByteSize::new(0),
                },
            ],
        );
        let b = entry(
            B,
            RunState::Paused,
            vec![
                CachedFile {
                    progress: FileProgress::Downloading,
                    ..file(0, "Other/c.mp4", 3)
                },
                CachedFile {
                    idx: FileIdx::new(1),
                    progress: FileProgress::Failed(FileFailure::MetadataTimeout),
                    ..file(1, "Other/d.mp4", 4)
                },
                CachedFile {
                    idx: FileIdx::new(2),
                    progress: FileProgress::Failed(FileFailure::NoDisk),
                    paused_downloaded: ByteSize::new(42),
                    ..file(2, "Other/e.mp4", 5)
                },
            ],
        );
        {
            let store = Store::open(&path).await.expect("open");
            store.save_torrent(&a).await.expect("save a");
            store.save_torrent(&b).await.expect("save b");
        }
        let store = Store::open(&path).await.expect("reopen");
        let loaded = store.load_torrents().await.expect("load");
        assert_eq!(loaded.len(), 2);
        for expected in [&a, &b] {
            let actual = loaded
                .iter()
                .find(|entry| entry.hash() == expected.hash())
                .expect("entry");
            assert_same(expected, actual);
        }
    }

    #[tokio::test]
    async fn store_save_replaces_files() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(&dir.path().join("state.sqlite3"))
            .await
            .expect("open");
        store
            .save_torrent(&entry(
                A,
                RunState::Active,
                vec![
                    file(0, "a.mp4", 1),
                    CachedFile {
                        progress: FileProgress::Downloading,
                        ..file(1, "b.mp4", 2)
                    },
                ],
            ))
            .await
            .expect("save two");
        store
            .save_torrent(&entry(A, RunState::Active, vec![file(0, "a.mp4", 1)]))
            .await
            .expect("save one");
        let loaded = store.load_torrents().await.expect("load");
        assert_eq!(loaded.len(), 1);
        let files: Vec<&CachedFile> = loaded[0].files().collect();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].idx, FileIdx::new(0));
        assert_eq!(files[0].progress, FileProgress::Complete);
        assert_eq!(count("files", &store.pool).await, 1);
    }

    #[tokio::test]
    async fn store_upsert_updates_file() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(&dir.path().join("state.sqlite3"))
            .await
            .expect("open");
        let before = CachedFile {
            len: ByteLen::new(100).expect("len"),
            progress: FileProgress::Downloading,
            ..file(0, "a.mp4", 1)
        };
        store
            .save_torrent(&entry(A, RunState::Active, vec![before]))
            .await
            .expect("save");
        let after = CachedFile {
            len: ByteLen::new(200).expect("len"),
            progress: FileProgress::Complete,
            ..file(0, "a.mp4", 1)
        };
        store
            .save_torrent(&entry(A, RunState::Active, vec![after]))
            .await
            .expect("save");
        let loaded = store.load_torrents().await.expect("load");
        let saved: Vec<&CachedFile> = loaded[0].files().collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].len, ByteLen::new(200).expect("len"));
        assert_eq!(saved[0].progress, FileProgress::Complete);
    }

    #[tokio::test]
    async fn store_load_is_snapshot_consistent() {
        let dir = TempDir::new().expect("tempdir");
        let store = Arc::new(
            Store::open(&dir.path().join("state.sqlite3"))
                .await
                .expect("open"),
        );
        let seeded = entry(A, RunState::Active, vec![file(0, "a.mp4", 1)]);
        store.save_torrent(&seeded).await.expect("seed");
        let writer = {
            let store = Arc::clone(&store);
            let seeded = seeded.clone();
            tokio::spawn(async move {
                loop {
                    store.save_torrent(&seeded).await.expect("save");
                    store.delete_torrent(hash(A)).await.expect("delete");
                    tokio::task::yield_now().await;
                }
            })
        };
        for _ in 0..300 {
            let loaded = store.load_torrents().await.expect("consistent load");
            assert!(loaded.len() <= 1);
        }
        writer.abort();
    }

    #[tokio::test]
    async fn store_order_follows_added_at() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(&dir.path().join("state.sqlite3"))
            .await
            .expect("open");
        let a = entry(A, RunState::Active, vec![file(0, "a.mp4", 20)]);
        let b = entry(B, RunState::Active, vec![file(0, "b.mp4", 10)]);
        store.save_torrent(&a).await.expect("save a");
        store.save_torrent(&b).await.expect("save b");
        let order = |entries: Vec<TorrentEntry>| -> Vec<InfoHash> {
            entries.iter().map(TorrentEntry::hash).collect()
        };
        assert_eq!(
            order(store.load_torrents().await.expect("load")),
            vec![hash(B), hash(A)]
        );
        store.save_torrent(&a).await.expect("save a again");
        assert_eq!(
            order(store.load_torrents().await.expect("load")),
            vec![hash(B), hash(A)]
        );
    }

    #[tokio::test]
    async fn store_delete_cascades() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(&dir.path().join("state.sqlite3"))
            .await
            .expect("open");
        store
            .save_torrent(&entry(A, RunState::Active, vec![file(0, "a.mp4", 1)]))
            .await
            .expect("save");
        store.delete_torrent(hash(A)).await.expect("delete");
        assert!(store.load_torrents().await.expect("load").is_empty());
        assert_eq!(count("files", &store.pool).await, 0);
    }

    #[tokio::test]
    async fn store_cursor_table() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("state.sqlite3");
        let cursor = PlaybackCursor {
            kind: StremioType::parse("anime").expect("kind"),
            episode: episode(2, 5),
            hash: hash(A),
            source: SourceId::new("torrentio"),
            metadata_source: Some(
                ManifestUrl::parse("http://127.0.0.1:9/manifest.json").expect("manifest"),
            ),
        };
        {
            let store = Store::open(&path).await.expect("open");
            assert_eq!(store.load_cursor().await.expect("load"), None);
            store.save_cursor(Some(&cursor)).await.expect("save");
        }
        let store = Store::open(&path).await.expect("reopen");
        assert_eq!(
            store.load_cursor().await.expect("load"),
            Some(cursor.clone())
        );
        store.save_cursor(None).await.expect("clear");
        assert_eq!(store.load_cursor().await.expect("load"), None);
        store.save_cursor(Some(&cursor)).await.expect("save");
        sqlx::query("UPDATE playback_cursor SET content_id = 'tt1'")
            .execute(&store.pool)
            .await
            .expect("plant movie id");
        assert!(matches!(
            store.load_cursor().await,
            Err(StoreError::Corrupt(_))
        ));
        sqlx::query("UPDATE playback_cursor SET content_id = 'tt1:1:1', metadata_source = 'nope'")
            .execute(&store.pool)
            .await
            .expect("plant manifest");
        assert!(matches!(
            store.load_cursor().await,
            Err(StoreError::Corrupt(_))
        ));
        store.save_cursor(Some(&cursor)).await.expect("save");
        sqlx::query("UPDATE playback_cursor SET kind = 'movie'")
            .execute(&store.pool)
            .await
            .expect("plant kind");
        assert!(matches!(
            store.load_cursor().await,
            Err(StoreError::Corrupt(_))
        ));
    }

    #[tokio::test]
    async fn store_corrupt_row_table() {
        let cases: &[(&str, &str)] = &[
            ("run", "UPDATE torrents SET run = 'busy'"),
            ("peers", "UPDATE torrents SET peers_json = 'not json'"),
            (
                "tracker",
                r#"UPDATE torrents SET peers_json = '{"trackers":["nope"],"webSeeds":[],"private":false}'"#,
            ),
            ("hash", "UPDATE torrents SET hash = 'abcd'"),
            ("hash case", "UPDATE torrents SET hash = upper(hash)"),
            ("path", "UPDATE files SET path = '../x.mp4'"),
            ("len", "UPDATE files SET len = 0"),
            ("len negative", "UPDATE files SET len = -1"),
            ("paused negative", "UPDATE files SET paused_downloaded = -1"),
            ("idx overflow", "UPDATE files SET idx = 4294967297"),
            ("last_access type", "UPDATE files SET last_access = 'x'"),
            ("progress", "UPDATE files SET progress = 'weird'"),
            (
                "failure",
                "UPDATE files SET progress = 'failed', failure = 'weird'",
            ),
            (
                "parent",
                "UPDATE files SET intent = 'prefetch', prefetch_parent = 'tt1'",
            ),
            ("kind", "UPDATE files SET kind = ''"),
            ("no files", "DELETE FROM files"),
        ];
        for (name, sql) in cases {
            let dir = TempDir::new().expect("tempdir");
            let path = dir.path().join("state.sqlite3");
            let store = Store::open(&path).await.expect("open");
            store
                .save_torrent(&entry(0xab, RunState::Active, vec![file(0, "a.mp4", 1)]))
                .await
                .expect("save");
            plant(&path, sql).await;
            assert!(
                matches!(store.load_torrents().await, Err(StoreError::Corrupt(_))),
                "{name}"
            );
        }
    }

    async fn plant(path: &Path, sql: &'static str) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(false);
        let mut conn = SqliteConnection::connect_with(&options)
            .await
            .expect("plant connection");
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut conn)
            .await
            .expect("ignore checks");
        sqlx::query(sql).execute(&mut conn).await.expect("plant");
    }

    #[tokio::test]
    async fn store_pragmas_table() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(&dir.path().join("state.sqlite3"))
            .await
            .expect("open");
        let mut first = store.pool.acquire().await.expect("first");
        let mut second = store.pool.acquire().await.expect("second");
        for conn in [&mut *first, &mut *second] {
            let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut *conn)
                .await
                .expect("journal");
            let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut *conn)
                .await
                .expect("foreign keys");
            let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(&mut *conn)
                .await
                .expect("busy timeout");
            let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
                .fetch_one(&mut *conn)
                .await
                .expect("synchronous");
            assert_eq!(journal, "wal");
            assert_eq!(foreign_keys, 1);
            assert_eq!(busy_timeout, 5000);
            assert_eq!(synchronous, 1);
        }
    }
}
