use std::num::NonZeroU8;

use crate::core::Timestamp;
use crate::core::cache::{Action, TorrentEntry};
use crate::core::stremio::{
    ContentId, Episode, ManifestUrl, PlayDescriptor, SourceId, StremioType,
};
use crate::core::torrent::{ByteLen, InfoHash, RangeRequest};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ahead(NonZeroU8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefetchConfig {
    pub ahead: Ahead,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackCursor {
    pub kind: StremioType,
    pub episode: Episode,
    pub hash: InfoHash,
    pub source: SourceId,
    pub metadata_source: Option<ManifestUrl>,
}

pub fn meaningful(range: &RangeRequest, len: ByteLen) -> bool {
    todo!()
}

#[derive(Clone, Debug)]
pub enum CursorChange {
    Unchanged,
    Cleared,
    Moved(PlaybackCursor),
}

pub fn on_play(cursor: Option<&PlaybackCursor>, played: &PlayDescriptor) -> CursorChange {
    todo!()
}

pub fn obsolete_prefetches(
    entries: &[TorrentEntry],
    cursor: Option<&PlaybackCursor>,
) -> Vec<Action> {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaVideo {
    pub id: String,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

pub fn following_episodes(videos: &[MetaVideo], current: &Episode, n: Ahead) -> Vec<ContentId> {
    todo!()
}

#[derive(Clone, Debug)]
pub enum PrefetchStep {
    Idle,
    RetryAt(Timestamp),
    NeedMeta { sources: Vec<ManifestUrl> },
    NeedStreams { episode: ContentId },
    Try { candidate: PlayDescriptor },
    Done { retry_at: Timestamp },
}

#[derive(Clone, Debug)]
pub struct PrefetchState {
    cursor: Option<PlaybackCursor>,
    window: Vec<ContentId>,
    meta: Vec<MetaVideo>,
    candidates: Vec<PlayDescriptor>,
    generation: u64,
}

pub fn step(state: &PrefetchState, entries: &[TorrentEntry], now: Timestamp) -> PrefetchStep {
    todo!()
}

pub fn rank_candidates(c: Vec<PlayDescriptor>, cursor: &PlaybackCursor) -> Vec<PlayDescriptor> {
    todo!()
}
