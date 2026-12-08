use std::collections::VecDeque;
use std::num::NonZeroU8;

use crate::backend::BackendFileStatus;
use crate::core::Timestamp;
use crate::core::cache::{Action, TorrentEntry};
use crate::core::stremio::{
    ContentId, Episode, ManifestUrl, PlayDescriptor, SourceId, StremioType,
};
use crate::core::torrent::{ByteLen, InfoHash, RangeRequest, TorrentLayout};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ahead(NonZeroU8);

impl Ahead {
    pub fn new(value: u8) -> Option<Self> {
        NonZeroU8::new(value).filter(|v| v.get() <= 3).map(Self)
    }

    pub fn get(self) -> u8 {
        self.0.get()
    }
}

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

pub fn on_play(
    cursor: Option<&PlaybackCursor>,
    played: &PlayDescriptor,
    config: Option<PrefetchConfig>,
) -> CursorChange {
    todo!()
}

pub fn obsolete_prefetches(
    entries: &[TorrentEntry],
    cursor: Option<&PlaybackCursor>,
    backend: &[BackendFileStatus],
) -> Vec<Action> {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaVideo {
    pub id: String,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub id: Option<String>,
    pub videos: Vec<MetaVideo>,
}

pub fn following_episodes(videos: &[MetaVideo], current: &Episode, n: Ahead) -> Vec<ContentId> {
    todo!()
}

#[derive(Clone, Debug)]
pub enum PrefetchStep {
    RetryAt(Timestamp),
    NeedMeta { source: ManifestUrl },
    NeedStreams { episode: ContentId },
    NeedLayout { candidate: PlayDescriptor },
    Try { candidate: PlayDescriptor },
}

#[derive(Clone, Debug)]
pub struct Prefetch {
    cursor: PlaybackCursor,
    ahead: Ahead,
    window: Vec<ContentId>,
    retry_at: Option<Timestamp>,
    wake_pending: bool,
    run: Run,
}

#[derive(Clone, Debug)]
enum Run {
    Ready,
    Meta {
        pending: VecDeque<ManifestUrl>,
    },
    Episodes {
        queue: VecDeque<ContentId>,
    },
    Candidates {
        queue: VecDeque<ContentId>,
        pending: VecDeque<PlayDescriptor>,
        layout_needed: bool,
    },
}

impl Prefetch {
    pub fn new(cursor: PlaybackCursor, ahead: Ahead) -> Self {
        todo!()
    }

    pub fn cursor(&self) -> &PlaybackCursor {
        todo!()
    }

    pub fn window(&self) -> &[ContentId] {
        todo!()
    }

    pub fn step(
        &mut self,
        entries: &[TorrentEntry],
        meta_sources: &[ManifestUrl],
        now: Timestamp,
    ) -> PrefetchStep {
        todo!()
    }

    pub fn on_meta(&mut self, meta: Option<&Meta>) {
        todo!()
    }

    pub fn on_streams(&mut self, found: Option<Vec<PlayDescriptor>>) {
        todo!()
    }

    pub fn on_layout(&mut self, layout: Option<&TorrentLayout>) {
        todo!()
    }

    pub fn on_selected(&mut self, ok: bool) {
        todo!()
    }

    pub fn wake(&mut self) {
        todo!()
    }
}

fn rank_candidates(c: Vec<PlayDescriptor>, cursor: &PlaybackCursor) -> Vec<PlayDescriptor> {
    todo!()
}
