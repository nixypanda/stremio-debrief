use std::collections::{HashSet, VecDeque};
use std::num::NonZeroU8;

use crate::domain::FileSnapshot;
use crate::domain::PREFETCH_RETRY;
use crate::domain::cache::{
    Action, CachedFile, FileProgress, Intent, Protected, RunState, TorrentEntry,
};
use crate::domain::stremio::{
    ContentId, ContentRef, Episode, ManifestUrl, PlayDescriptor, SourceId, StremioType,
};
use crate::domain::torrent::{FileChoice, FileKey, InfoHash, TorrentLayout};
use crate::stdx::measure::{ByteLen, RangeRequest};
use crate::stdx::time::Timestamp;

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

impl Protected {
    pub fn from_cursor(cursor: &PlaybackCursor, window: &[ContentId]) -> Self {
        let mut ids: HashSet<ContentId> = window.iter().cloned().collect();
        ids.insert(ContentId::Episode(cursor.episode.clone()));
        Self {
            kind: cursor.kind.clone(),
            ids,
        }
    }
}

pub fn meaningful(range: &RangeRequest, len: ByteLen) -> bool {
    let range = match range {
        RangeRequest::Whole(range) | RangeRequest::Partial(range) => range,
    };
    range.end() - range.start() + 1 >= len.get().min(64 * 1024)
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    if config.is_none() {
        return CursorChange::Unchanged;
    }
    let content = &played.origin.content;
    let ContentId::Episode(episode) = &content.id else {
        return clear_or_unchanged(cursor);
    };
    if !content.kind.is_episodic() {
        return clear_or_unchanged(cursor);
    }
    if cursor.is_some_and(|c| c.kind == content.kind && c.episode == *episode) {
        return CursorChange::Unchanged;
    }
    let metadata_source = cursor
        .filter(|c| c.kind == content.kind && c.episode.series == episode.series)
        .and_then(|c| c.metadata_source.clone());
    CursorChange::Moved(PlaybackCursor {
        kind: content.kind.clone(),
        episode: episode.clone(),
        hash: played.torrent.hash,
        source: played.origin.source.clone(),
        metadata_source,
    })
}

fn clear_or_unchanged(cursor: Option<&PlaybackCursor>) -> CursorChange {
    if cursor.is_some() {
        CursorChange::Cleared
    } else {
        CursorChange::Unchanged
    }
}

fn same_content(content: &ContentRef, kind: &StremioType, id: &ContentId) -> bool {
    content.kind == *kind && content.id == *id
}

pub fn obsolete_prefetches(
    entries: &[TorrentEntry],
    cursor: Option<&PlaybackCursor>,
    backend: &[FileSnapshot],
) -> Vec<Action> {
    let mut actions = Vec::new();
    for entry in entries {
        if entry.run() == RunState::Paused {
            continue;
        }
        for file in entry.files() {
            if !matches!(file.intent, Intent::Prefetch { .. })
                || file.progress == FileProgress::Complete
            {
                continue;
            }
            if cursor.is_some_and(|cursor| {
                same_content(
                    &file.origin.content,
                    &cursor.kind,
                    &ContentId::Episode(cursor.episode.clone()),
                )
            }) {
                continue;
            }
            let key = FileKey {
                hash: entry.hash(),
                idx: file.idx,
            };
            let done = backend
                .iter()
                .find(|status| status.key == key)
                .is_some_and(|status| status.done);
            actions.push(if done {
                Action::MarkComplete(key)
            } else {
                Action::DropFile(key)
            });
        }
    }
    actions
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
    let mut numbered: Vec<&MetaVideo> = videos
        .iter()
        .filter(|video| {
            video.season.is_some_and(|season| season > 0)
                && video.episode.is_some_and(|episode| episode > 0)
        })
        .collect();
    let mut ids = HashSet::new();
    let mut positions = HashSet::new();
    for video in &numbered {
        if !ids.insert(video.id.as_str()) || !positions.insert((video.season, video.episode)) {
            return Vec::new();
        }
    }
    numbered.sort_by_key(|video| (video.season, video.episode));
    let current_id = ContentId::Episode(current.clone()).to_string();
    let Some(index) = numbered.iter().position(|video| video.id == current_id) else {
        return Vec::new();
    };
    numbered[index + 1..]
        .iter()
        .take(usize::from(n.get()))
        .map(|video| video.id.parse().expect("ContentId parsing is infallible"))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrefetchStep {
    RetryAt(Timestamp),
    NeedMeta {
        source: ManifestUrl,
    },
    NeedStreams {
        episode: ContentId,
    },
    NeedLayout {
        candidate: PlayDescriptor,
    },
    Try {
        candidate: PlayDescriptor,
        parent: Episode,
    },
}

#[derive(Clone, Debug)]
pub struct Prefetch {
    cursor: PlaybackCursor,
    ahead: Ahead,
    window: Vec<ContentId>,
    retry_at: Option<Timestamp>,
    wake_pending: bool,
    cursor_update: bool,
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
        selected: bool,
    },
}

fn current_complete(entries: &[TorrentEntry], cursor: &PlaybackCursor) -> bool {
    let id = ContentId::Episode(cursor.episode.clone());
    entries.iter().any(|entry| {
        entry.files().any(|file| {
            same_content(&file.origin.content, &cursor.kind, &id)
                && file.progress == FileProgress::Complete
        })
    })
}

fn existing<'a>(
    entries: &'a [TorrentEntry],
    cursor: &PlaybackCursor,
    id: &ContentId,
) -> Option<(&'a TorrentEntry, &'a CachedFile)> {
    entries.iter().find_map(|entry| {
        entry
            .files()
            .find(|file| {
                same_content(&file.origin.content, &cursor.kind, id)
                    && !matches!(file.progress, FileProgress::Failed(_))
            })
            .map(|file| (entry, file))
    })
}

impl Prefetch {
    pub fn new(cursor: PlaybackCursor, ahead: Ahead) -> Self {
        Self {
            cursor,
            ahead,
            window: Vec::new(),
            retry_at: None,
            wake_pending: false,
            cursor_update: false,
            run: Run::Ready,
        }
    }

    pub fn cursor(&self) -> &PlaybackCursor {
        &self.cursor
    }

    pub fn take_cursor_update(&mut self) -> Option<PlaybackCursor> {
        if !self.cursor_update {
            return None;
        }
        self.cursor_update = false;
        Some(self.cursor.clone())
    }

    pub fn window(&self) -> &[ContentId] {
        &self.window
    }

    pub fn step(
        &mut self,
        entries: &[TorrentEntry],
        meta_sources: &[ManifestUrl],
        now: Timestamp,
    ) -> PrefetchStep {
        loop {
            match self.run_once(entries, meta_sources, now) {
                PrefetchStep::RetryAt(_) if self.wake_pending => {
                    self.wake_pending = false;
                    self.retry_at = None;
                }
                step => return step,
            }
        }
    }

    fn run_once(
        &mut self,
        entries: &[TorrentEntry],
        meta_sources: &[ManifestUrl],
        now: Timestamp,
    ) -> PrefetchStep {
        loop {
            if let Some(at) = self.retry_at
                && now < at
            {
                return PrefetchStep::RetryAt(at);
            }
            match self.run.clone() {
                Run::Ready => {
                    self.retry_at = None;
                    if !current_complete(entries, &self.cursor) {
                        return self.retry(now);
                    }
                    let pending = self.meta_sources(meta_sources);
                    self.run = Run::Meta { pending };
                }
                Run::Meta { pending } => {
                    let Some(source) = pending.front() else {
                        return self.retry(now);
                    };
                    let source = source.clone();
                    self.run = Run::Meta { pending };
                    return PrefetchStep::NeedMeta { source };
                }
                Run::Episodes { queue } => {
                    let Some(head) = queue.front().cloned() else {
                        return self.retry(now);
                    };
                    match existing(entries, &self.cursor, &head) {
                        Some((entry, _)) if entry.run() == RunState::Paused => {
                            return self.retry(now);
                        }
                        Some((_, file)) if file.progress == FileProgress::Complete => {
                            let mut queue = queue;
                            queue.pop_front();
                            self.run = Run::Episodes { queue };
                        }
                        Some((_, file)) if file.progress == FileProgress::Downloading => {
                            return self.retry(now);
                        }
                        _ => {
                            self.run = Run::Candidates {
                                queue,
                                pending: VecDeque::new(),
                                layout_needed: false,
                                selected: false,
                            };
                        }
                    }
                }
                Run::Candidates {
                    mut queue,
                    pending,
                    layout_needed,
                    selected,
                } => {
                    let Some(head) = queue.front().cloned() else {
                        return self.retry(now);
                    };
                    let found = existing(entries, &self.cursor, &head);
                    if selected {
                        let complete =
                            found.is_some_and(|(_, file)| file.progress == FileProgress::Complete);
                        if !complete {
                            return self.retry(now);
                        }
                        queue.pop_front();
                        self.run = Run::Episodes { queue };
                        continue;
                    }
                    if let Some((entry, file)) = found {
                        if entry.run() == RunState::Paused {
                            return self.retry(now);
                        }
                        if file.progress == FileProgress::Complete {
                            queue.pop_front();
                            self.run = Run::Episodes { queue };
                            continue;
                        }
                        if file.progress == FileProgress::Downloading {
                            return self.retry(now);
                        }
                    }
                    let Some(candidate) = pending.front().cloned() else {
                        self.run = Run::Candidates {
                            queue,
                            pending,
                            layout_needed: false,
                            selected,
                        };
                        return PrefetchStep::NeedStreams { episode: head };
                    };
                    let need_layout =
                        layout_needed || candidate.torrent.choice == FileChoice::LargestVideo;
                    self.run = Run::Candidates {
                        queue,
                        pending,
                        layout_needed: need_layout,
                        selected,
                    };
                    if need_layout {
                        return PrefetchStep::NeedLayout { candidate };
                    }
                    return PrefetchStep::Try {
                        candidate,
                        parent: self.cursor.episode.clone(),
                    };
                }
            }
        }
    }

    fn meta_sources(&self, meta_sources: &[ManifestUrl]) -> VecDeque<ManifestUrl> {
        meta_sources
            .iter()
            .filter(|source| {
                self.cursor
                    .metadata_source
                    .as_ref()
                    .is_none_or(|remembered| *remembered == **source)
            })
            .cloned()
            .collect()
    }

    fn retry(&mut self, now: Timestamp) -> PrefetchStep {
        let at = now.plus(PREFETCH_RETRY);
        self.retry_at = Some(at);
        self.run = Run::Ready;
        PrefetchStep::RetryAt(at)
    }

    pub fn on_meta(&mut self, source: &ManifestUrl, meta: Option<&Meta>) {
        let Run::Meta { pending } = &mut self.run else {
            return;
        };
        if pending.front() != Some(source) {
            return;
        }
        pending.pop_front();
        let Some(meta) = meta else {
            return;
        };
        if meta
            .id
            .as_deref()
            .is_some_and(|id| id != self.cursor.episode.series.as_str())
        {
            return;
        }
        let current = ContentId::Episode(self.cursor.episode.clone()).to_string();
        if !meta.videos.iter().any(|video| video.id == current) {
            return;
        }
        if self.cursor.metadata_source.is_none() {
            self.cursor.metadata_source = Some(source.clone());
            self.cursor_update = true;
        }
        self.window = following_episodes(&meta.videos, &self.cursor.episode, self.ahead);
        self.run = Run::Episodes {
            queue: self.window.iter().cloned().collect(),
        };
    }

    pub fn on_streams(&mut self, episode: &ContentId, found: Option<Vec<PlayDescriptor>>) {
        let Run::Candidates {
            queue,
            pending,
            layout_needed,
            selected,
        } = &mut self.run
        else {
            return;
        };
        if *selected || *layout_needed || !pending.is_empty() || queue.front() != Some(episode) {
            return;
        }
        match found {
            Some(candidates) if !candidates.is_empty() => {
                *pending = rank_candidates(candidates, &self.cursor).into();
            }
            _ => queue.clear(),
        }
    }

    pub fn on_layout(&mut self, candidate: &PlayDescriptor, layout: Option<&TorrentLayout>) {
        let Run::Candidates {
            queue,
            pending,
            layout_needed,
            ..
        } = &mut self.run
        else {
            return;
        };
        if !*layout_needed || pending.front() != Some(candidate) {
            return;
        }
        *layout_needed = false;
        let Some(queued) = pending.front_mut() else {
            return;
        };
        match layout.and_then(|layout| layout.single_video()) {
            Some(span) => queued.torrent.choice = FileChoice::Exact(span.idx),
            None => {
                pending.pop_front();
                if pending.is_empty() {
                    queue.clear();
                }
            }
        }
    }

    pub fn on_selected(&mut self, candidate: &PlayDescriptor, ok: bool) {
        let Run::Candidates {
            queue,
            pending,
            layout_needed,
            selected,
        } = &mut self.run
        else {
            return;
        };
        if *selected || *layout_needed || pending.front() != Some(candidate) {
            return;
        }
        if !matches!(candidate.torrent.choice, FileChoice::Exact(_)) {
            return;
        }
        if ok {
            *selected = true;
            pending.clear();
        } else {
            pending.pop_front();
            if pending.is_empty() {
                queue.clear();
            }
        }
    }

    pub fn wake(&mut self) {
        self.retry_at = None;
        if !matches!(self.run, Run::Ready) {
            self.wake_pending = true;
        }
    }
}

fn rank_candidates(
    candidates: Vec<PlayDescriptor>,
    cursor: &PlaybackCursor,
) -> Vec<PlayDescriptor> {
    let mut candidates = candidates;
    candidates.sort_by_key(|candidate| {
        (
            candidate.torrent.hash != cursor.hash,
            candidate.origin.source != cursor.source,
        )
    });
    candidates
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::domain::cache::{FileFailure, PeerHints};
    use crate::domain::stremio::{ContentRef, ImdbId, Origin};
    use crate::domain::torrent::{FileIdx, MediaType, TorrentRef};
    use crate::stdx::measure::ByteSize;
    use crate::stdx::path::RelPath;

    const NOW_MS: i64 = 1_000_000;
    const RETRY_MS: i64 = NOW_MS + 60_000;
    const D: FileProgress = FileProgress::Downloading;
    const C: FileProgress = FileProgress::Complete;

    #[rustfmt::skip]
    mod short {
        use super::*;

        pub fn ts(ms: i64) -> Timestamp { Timestamp::from_millis(ms) }
        pub fn retry() -> PrefetchStep { PrefetchStep::RetryAt(ts(RETRY_MS)) }
        pub fn need_meta(port: u16) -> PrefetchStep { PrefetchStep::NeedMeta { source: manifest(port) } }
        pub fn need_streams(raw: &str) -> PrefetchStep { PrefetchStep::NeedStreams { episode: content(raw) } }
        pub fn need_layout(candidate: PlayDescriptor) -> PrefetchStep { PrefetchStep::NeedLayout { candidate } }
        pub fn trying(candidate: PlayDescriptor) -> PrefetchStep { PrefetchStep::Try { candidate, parent: ep("tt1:1:1") } }
        pub fn hash(code: u8) -> InfoHash { format!("{code:02x}").repeat(20).parse().expect("hex hash") }
        pub fn key(code: u8, idx: u32) -> FileKey { FileKey { hash: hash(code), idx: FileIdx::new(idx) } }
        pub fn source(raw: &str) -> SourceId { SourceId::new(raw) }
        pub fn manifest(port: u16) -> ManifestUrl { ManifestUrl::parse(&format!("http://127.0.0.1:{port}/manifest.json")).expect("manifest url") }
        pub fn kind(raw: &str) -> StremioType { StremioType::parse(raw).expect("kind") }
        pub fn content(raw: &str) -> ContentId { raw.parse().expect("content id") }
        pub fn ahead(n: u8) -> Ahead { Ahead::new(n).expect("ahead 1..=3") }
        pub fn exact(idx: u32) -> FileChoice { FileChoice::Exact(FileIdx::new(idx)) }
        pub fn video(id: &str, season: Option<i64>, episode: Option<i64>) -> MetaVideo { MetaVideo { id: id.to_string(), season, episode } }
        pub fn meta(id: Option<&str>, videos: Vec<MetaVideo>) -> Meta { Meta { id: id.map(str::to_string), videos } }

        pub fn ep(raw: &str) -> Episode {
            let mut parts = raw.split(':');
            Episode { series: ImdbId::parse(parts.next().expect("series")).expect("imdb id"), season: parts.next().expect("season").parse().expect("season"), number: parts.next().expect("number").parse().expect("number") }
        }

        pub fn range(header: Option<&str>, len: u64) -> (RangeRequest, ByteLen) {
            let len = ByteLen::new(len).expect("non-zero length");
            (RangeRequest::parse(header, len).expect("satisfiable range"), len)
        }

        pub fn torrent_ref(hash_code: u8, choice: FileChoice) -> TorrentRef {
            TorrentRef { hash: hash(hash_code), choice, trackers: Vec::new(), web_seeds: Vec::new(), private: false, filename_hint: None }
        }

        pub fn origin(kind_raw: &str, id: &str, source_raw: &str) -> Origin {
            Origin { content: ContentRef { kind: kind(kind_raw), id: content(id) }, source: source(source_raw) }
        }

        pub fn played(kind_raw: &str, id: &str, hash_code: u8, source_raw: &str) -> PlayDescriptor {
            PlayDescriptor { torrent: torrent_ref(hash_code, FileChoice::LargestVideo), origin: origin(kind_raw, id, source_raw) }
        }

        pub fn desc(hash_code: u8, source_raw: &str, id: &str, choice: FileChoice) -> PlayDescriptor {
            PlayDescriptor { torrent: torrent_ref(hash_code, choice), origin: origin("series", id, source_raw) }
        }

        pub fn cursor_of(kind_raw: &str, id: &str, hash_code: u8, source_raw: &str) -> PlaybackCursor {
            PlaybackCursor { kind: kind(kind_raw), episode: ep(id), hash: hash(hash_code), source: source(source_raw), metadata_source: None }
        }

        pub fn cursor(id: &str) -> PlaybackCursor { cursor_of("series", id, 1, "S1") }

        pub fn remembering(mut cursor: PlaybackCursor, port: u16) -> PlaybackCursor {
            cursor.metadata_source = Some(manifest(port));
            cursor
        }

        pub fn moved(kind_raw: &str, id: &str, hash_code: u8, source_raw: &str, ms: Option<u16>) -> CursorChange {
            let mut cursor = cursor_of(kind_raw, id, hash_code, source_raw);
            cursor.metadata_source = ms.map(manifest);
            CursorChange::Moved(cursor)
        }

        pub fn entry(hash_code: u8, run: RunState, files: Vec<CachedFile>) -> TorrentEntry {
            TorrentEntry::restore(hash(hash_code), PeerHints { trackers: Vec::new(), web_seeds: Vec::new(), private: false }, run, files).expect("non-empty unique files")
        }

        pub fn status(hash_code: u8, idx: u32, done: bool) -> FileSnapshot {
            FileSnapshot { key: key(hash_code, idx), done, selected: true, downloaded: 0 }
        }

        pub fn chapter_meta(id: Option<&str>, ids: &[&str]) -> Meta {
            meta(id, ids.iter().map(|raw| { let episode = ep(raw); video(raw, Some(i64::from(episode.season)), Some(i64::from(episode.number))) }).collect())
        }

        pub fn layout(files: &[(&str, u64)]) -> TorrentLayout {
            TorrentLayout::new(16, files.iter().map(|(path, len)| (RelPath::parse(path).expect("path"), *len)).collect()).expect("layout")
        }
    }

    use short::*;

    struct F(CachedFile);

    #[rustfmt::skip]
    fn f(idx: u32, id: &str) -> F {
        F(CachedFile { idx: FileIdx::new(idx), path: RelPath::parse(&format!("file{idx}.mp4")).expect("path"), len: ByteLen::new(1024).expect("non-zero length"), media: MediaType::from_path(Path::new("file.mp4")), origin: origin("series", id, "S1"), intent: Intent::Prefetch { parent: ep("tt1:1:1") }, last_access: ts(0), added_at: ts(0), progress: D, paused_downloaded: ByteSize::new(0) })
    }

    impl F {
        fn kind(mut self, raw: &str) -> Self {
            self.0.origin.content.kind = kind(raw);
            self
        }

        fn progress(mut self, progress: FileProgress) -> Self {
            self.0.progress = progress;
            self
        }

        fn intent(mut self, intent: Intent) -> Self {
            self.0.intent = intent;
            self
        }

        fn build(self) -> CachedFile {
            self.0
        }
    }

    #[test]
    fn s_meaningful_table() {
        #[rustfmt::skip]
        let rows: &[(&str, u64, Option<&str>, bool)] = &[
            ("full short file",  1_000,   None,                       true),
            ("exactly the cap",  100_000, Some("bytes=0-65535"),      true),
            ("one byte less",    100_000, Some("bytes=0-65534"),      false),
            ("middle window",    100_000, Some("bytes=10000-75535"),  true),
            ("one-byte file",    1,       None,                       true),
        ];
        for &(name, len, header, expected) in rows {
            let (request, len) = range(header, len);
            assert_eq!(meaningful(&request, len), expected, "{name}");
        }
    }

    type CursorRow = (
        &'static str,
        Option<PlaybackCursor>,
        PlayDescriptor,
        Option<PrefetchConfig>,
        CursorChange,
    );

    #[test]
    fn s_cursor_table() {
        let enabled = Some(PrefetchConfig { ahead: ahead(1) });
        #[rustfmt::skip]
        let rows: &[CursorRow] = &[
            ("first episode", None, played("series", "tt1:1:2", 1, "S1"), enabled, moved("series", "tt1:1:2", 1, "S1", None)),
            ("next episode same series", Some(remembering(cursor("tt1:1:1"), 5)), played("series", "tt1:1:2", 2, "S2"), enabled, moved("series", "tt1:1:2", 2, "S2", Some(5))),
            ("across a season", Some(remembering(cursor("tt1:1:3"), 5)), played("series", "tt1:2:1", 2, "S2"), enabled, moved("series", "tt1:2:1", 2, "S2", Some(5))),
            ("different series", Some(remembering(cursor("tt1:1:1"), 5)), played("series", "tt2:1:1", 2, "S2"), enabled, moved("series", "tt2:1:1", 2, "S2", None)),
            ("same series different kind", Some(remembering(cursor("tt1:1:1"), 5)), played("anime", "tt1:1:2", 2, "S2"), enabled, moved("anime", "tt1:1:2", 2, "S2", None)),
            ("replay same episode", Some(cursor_of("series", "tt1:1:2", 1, "S1")), played("series", "tt1:1:2", 2, "S2"), enabled, CursorChange::Unchanged),
            ("normal play with cursor", Some(cursor("tt1:1:2")), played("movie", "tt9", 2, "S2"), enabled, CursorChange::Cleared),
            ("normal play no cursor", None, played("movie", "tt9", 2, "S2"), enabled, CursorChange::Unchanged),
            ("episodic kind non-episode id", Some(cursor("tt1:1:2")), played("series", "tt123", 2, "S2"), enabled, CursorChange::Cleared),
            ("episode id non-episodic kind", Some(cursor("tt1:1:2")), played("movie", "tt1:1:2", 2, "S2"), enabled, CursorChange::Cleared),
            ("earlier episode", Some(cursor("tt1:1:4")), played("series", "tt1:1:3", 1, "S1"), enabled, moved("series", "tt1:1:3", 1, "S1", None)),
            ("disabled", Some(cursor("tt1:1:2")), played("series", "tt1:1:3", 1, "S1"), None, CursorChange::Unchanged),
        ];
        for (name, cursor, played, config, expected) in rows {
            assert_eq!(
                &on_play(cursor.as_ref(), played, *config),
                expected,
                "{name}"
            );
        }
    }

    type ObsoleteRow = (
        &'static str,
        Vec<TorrentEntry>,
        Option<PlaybackCursor>,
        Vec<FileSnapshot>,
        Vec<Action>,
    );

    #[test]
    fn s_obsolete_table() {
        let current = cursor("tt1:1:1");
        #[rustfmt::skip]
        let rows: &[ObsoleteRow] = &[
            ("incomplete obsolete", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").build()])], Some(current.clone()), vec![], vec![Action::DropFile(key(1, 0))]),
            ("backend finished obsolete", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").build()])], Some(current.clone()), vec![status(1, 0, true)], vec![Action::MarkComplete(key(1, 0))]),
            ("paused", vec![entry(1, RunState::Paused, vec![f(0, "tt1:1:2").build()])], Some(current.clone()), vec![], vec![]),
            ("already complete", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()])], Some(current.clone()), vec![], vec![]),
            ("current content", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:1").build()])], Some(current.clone()), vec![], vec![]),
            ("same id other kind", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:1").kind("anime").build()])], Some(current.clone()), vec![], vec![Action::DropFile(key(1, 0))]),
            ("non-prefetch", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").intent(Intent::Playback).build()])], Some(current.clone()), vec![], vec![]),
            ("clear cursor", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").build()])], None, vec![], vec![Action::DropFile(key(1, 0))]),
            ("failed is obsolete", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:9").progress(FileProgress::Failed(FileFailure::Backend("x".into()))).build()])], Some(current.clone()), vec![], vec![Action::DropFile(key(1, 0))]),
            ("torrent not live", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").build()])], Some(current.clone()), vec![status(9, 0, true)], vec![Action::DropFile(key(1, 0))]),
            ("order", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").build()]), entry(2, RunState::Active, vec![f(0, "tt1:1:2").build()]), entry(3, RunState::Active, vec![f(0, "tt1:1:2").build()])], Some(current.clone()), vec![status(2, 0, true)], vec![Action::DropFile(key(1, 0)), Action::MarkComplete(key(2, 0)), Action::DropFile(key(3, 0))]),
            ("two files same torrent", vec![entry(1, RunState::Active, vec![f(0, "tt1:1:2").build(), f(1, "tt1:1:2").build()])], Some(current), vec![], vec![Action::DropFile(key(1, 0)), Action::DropFile(key(1, 1))]),
        ];
        for (name, entries, cursor, backend, expected) in rows {
            assert_eq!(
                &obsolete_prefetches(entries, cursor.as_ref(), backend),
                expected,
                "{name}"
            );
        }
    }

    type OrderRow = (&'static str, Vec<MetaVideo>, Episode, u8, Vec<ContentId>);

    #[test]
    fn s_order_table() {
        fn base() -> Vec<MetaVideo> {
            vec![
                video("tt1:0:1", Some(0), Some(1)),
                video("tt1:2:1", Some(2), Some(1)),
                video("tt1:1:2", Some(1), Some(2)),
                video("tt1:1:4", Some(1), Some(4)),
            ]
        }
        fn extra(mut videos: Vec<MetaVideo>, more: &[MetaVideo]) -> Vec<MetaVideo> {
            videos.extend_from_slice(more);
            videos
        }
        let expected = vec![content("tt1:1:4"), content("tt1:2:1")];
        #[rustfmt::skip]
        let rows: &[OrderRow] = &[
            ("node shape", base(), ep("tt1:1:2"), 3, expected.clone()),
            ("current at end", base(), ep("tt1:2:1"), 3, vec![]),
            ("specials excluded", base(), ep("tt1:0:1"), 3, vec![]),
            ("episode 0 excluded", extra(base(), &[video("tt1:1:0", Some(1), Some(0))]), ep("tt1:1:2"), 3, expected.clone()),
            ("duplicate id", extra(base(), &[video("tt1:1:4", Some(1), Some(5))]), ep("tt1:1:2"), 3, vec![]),
            ("duplicate position", extra(base(), &[video("tt1:1:9", Some(1), Some(4))]), ep("tt1:1:2"), 3, vec![]),
            ("duplicate special", extra(base(), &[video("tt1:0:1", Some(0), Some(1))]), ep("tt1:1:2"), 3, expected.clone()),
            ("current missing", base(), ep("tt1:1:3"), 3, vec![]),
            ("fewer than n", base(), ep("tt1:1:4"), 3, vec![content("tt1:2:1")]),
            ("n = 1", base(), ep("tt1:1:2"), 1, vec![content("tt1:1:4")]),
            ("unnumbered ignored", extra(base(), &[video("tt1:1:5", None, Some(5)), video("tt1:1:6", Some(1), None)]), ep("tt1:1:2"), 3, expected.clone()),
            ("negative/zero", extra(base(), &[video("tt1:1:6", Some(1), Some(-1)), video("tt1:1:7", Some(-1), Some(2))]), ep("tt1:1:2"), 3, expected.clone()),
            ("duplicate current", extra(base(), &[video("tt1:1:2", Some(1), Some(2))]), ep("tt1:1:2"), 3, vec![]),
            ("empty", vec![], ep("tt1:1:2"), 1, vec![]),
        ];
        for (name, videos, current, n, expected) in rows {
            assert_eq!(
                &following_episodes(videos, current, ahead(*n)),
                expected,
                "{name}"
            );
        }
    }

    type RankRow = (&'static str, Vec<PlayDescriptor>, Vec<PlayDescriptor>);

    #[test]
    fn s_rank_table() {
        let cursor = cursor("tt1:1:1");
        fn c(hash_code: u8, source_raw: &str) -> PlayDescriptor {
            desc(hash_code, source_raw, "tt1:1:2", FileChoice::LargestVideo)
        }
        #[rustfmt::skip]
        let rows: &[RankRow] = &[
            ("all four groups", vec![c(2, "S2"), c(2, "S1"), c(1, "S2"), c(1, "S1")], vec![c(1, "S1"), c(1, "S2"), c(2, "S1"), c(2, "S2")]),
            ("same hash stable", vec![c(1, "S2"), c(1, "S3")], vec![c(1, "S2"), c(1, "S3")]),
            ("same source stable", vec![c(2, "S1"), c(3, "S1")], vec![c(2, "S1"), c(3, "S1")]),
            ("no matches", vec![c(4, "S4"), c(5, "S5")], vec![c(4, "S4"), c(5, "S5")]),
            ("hash beats source", vec![c(1, "S9"), c(2, "S1")], vec![c(1, "S9"), c(2, "S1")]),
        ];
        for (name, input, expected) in rows {
            assert_eq!(&rank_candidates(input.clone(), &cursor), expected, "{name}");
        }
    }

    struct Fixture {
        prefetch: Prefetch,
        entries: Vec<TorrentEntry>,
        sources: Vec<ManifestUrl>,
    }

    fn fixture() -> Fixture {
        Fixture {
            prefetch: Prefetch::new(cursor("tt1:1:1"), ahead(1)),
            entries: vec![entry(
                1,
                RunState::Active,
                vec![f(0, "tt1:1:1").progress(C).build()],
            )],
            sources: vec![manifest(1), manifest(2)],
        }
    }

    impl Fixture {
        fn step(&mut self) -> PrefetchStep {
            self.prefetch.step(&self.entries, &self.sources, ts(NOW_MS))
        }

        fn expect(&mut self, name: &str, expected: PrefetchStep) {
            assert_eq!(self.step(), expected, "{name}");
        }

        fn meta(&mut self, port: u16, ids: &[&str]) {
            self.prefetch
                .on_meta(&manifest(port), Some(&chapter_meta(Some("tt1"), ids)));
        }

        fn resolve(&mut self, name: &str, ids: &[&str]) {
            self.expect(name, need_meta(1));
            self.meta(1, ids);
        }

        fn at_streams(&mut self, name: &str, next: &str) {
            self.resolve(name, &["tt1:1:1", next]);
            self.expect(name, need_streams(next));
        }

        fn try_first(&mut self, name: &str, candidates: Vec<PlayDescriptor>) -> PlayDescriptor {
            let first = candidates[0].clone();
            self.prefetch
                .on_streams(&first.origin.content.id, Some(candidates));
            self.expect(name, trying(first.clone()));
            first
        }

        fn at_layout(&mut self, name: &str) -> PlayDescriptor {
            self.at_streams(name, "tt1:1:2");
            let candidate = desc(1, "S1", "tt1:1:2", FileChoice::LargestVideo);
            self.prefetch
                .on_streams(&content("tt1:1:2"), Some(vec![candidate.clone()]));
            self.expect(name, need_layout(candidate.clone()));
            candidate
        }
    }

    type StepRow = (&'static str, fn(&str, &mut Fixture));

    #[test]
    fn s_prefetch_step_table() {
        #[rustfmt::skip]
        let rows: &[StepRow] = &[
            ("waiting", |name, m| { m.prefetch.retry_at = Some(ts(NOW_MS + 1)); m.expect(name, PrefetchStep::RetryAt(ts(NOW_MS + 1))); }),
            ("gate boundary", |name, m| { m.prefetch.retry_at = Some(ts(NOW_MS)); m.expect(name, need_meta(1)); }),
            ("wake clears idle retry", |name, m| { m.prefetch.retry_at = Some(ts(NOW_MS + 1)); m.prefetch.wake(); m.expect(name, need_meta(1)); }),
            ("current not complete", |name, m| { m.entries = vec![entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()])]; m.expect(name, retry()); }),
            ("current incomplete is not complete", |name, m| { m.entries = vec![entry(1, RunState::Active, vec![f(0, "tt1:1:1").progress(D).build(), f(1, "tt1:1:1").progress(FileProgress::Failed(FileFailure::Backend("x".into()))).build()])]; m.expect(name, retry()); }),
            ("current complete via other hash", |name, m| { m.entries = vec![entry(9, RunState::Active, vec![f(0, "tt1:1:1").progress(C).build()])]; m.expect(name, need_meta(1)); }),
            ("current complete via other kind", |name, m| { m.entries = vec![entry(1, RunState::Active, vec![f(0, "tt1:1:1").kind("anime").progress(C).build()])]; m.expect(name, retry()); }),
            ("current complete though paused", |name, m| { m.entries = vec![entry(1, RunState::Paused, vec![f(0, "tt1:1:1").progress(C).build()])]; m.expect(name, need_meta(1)); }),
            ("remembered source filters", |name, m| {
                m.prefetch.cursor.metadata_source = Some(manifest(2));
                m.expect(name, need_meta(2));
                m.meta(2, &["tt1:1:1", "tt1:1:2"]);
                assert_eq!(m.prefetch.take_cursor_update(), None, "{name}");
            }),
            ("remembered source gone", |name, m| { m.prefetch.cursor.metadata_source = Some(manifest(9)); m.expect(name, retry()); }),
            ("no meta sources", |name, m| { m.sources.clear(); m.expect(name, retry()); }),
            ("meta wrong id", |name, m| { m.expect(name, need_meta(1)); m.prefetch.on_meta(&manifest(1), Some(&chapter_meta(Some("tt999"), &["tt1:1:1"]))); m.expect(name, need_meta(2)); }),
            ("meta missing current id", |name, m| { m.expect(name, need_meta(1)); m.prefetch.on_meta(&manifest(1), Some(&chapter_meta(Some("tt1"), &["tt1:1:2"]))); m.expect(name, need_meta(2)); }),
            ("meta error", |name, m| { m.expect(name, need_meta(1)); m.prefetch.on_meta(&manifest(1), None); m.expect(name, need_meta(2)); }),
            ("duplicate meta reply ignored", |name, m| {
                m.expect(name, need_meta(1));
                m.prefetch.on_meta(&manifest(1), Some(&chapter_meta(Some("tt999"), &["tt1:1:1"])));
                m.expect(name, need_meta(2));
                m.prefetch.on_meta(&manifest(1), Some(&chapter_meta(Some("tt1"), &["tt1:1:1", "tt1:1:2"])));
                m.expect(name, need_meta(2));
            }),
            ("remember winning source", |name, m| {
                m.expect(name, need_meta(1));
                m.prefetch.on_meta(&manifest(1), None);
                m.expect(name, need_meta(2));
                m.meta(2, &["tt1:1:1", "tt1:1:2"]);
                assert_eq!(m.prefetch.take_cursor_update(), Some(remembering(cursor("tt1:1:1"), 2)), "{name}");
                assert_eq!(m.prefetch.take_cursor_update(), None, "{name}");
            }),
            ("resolved empty", |name, m| { m.resolve(name, &["tt1:1:1"]); m.expect(name, retry()); assert!(m.prefetch.window().is_empty(), "{name}"); }),
            ("window filled", |name, m| { m.resolve(name, &["tt1:1:1", "tt1:1:2"]); m.expect(name, need_streams("tt1:1:2")); assert_eq!(m.prefetch.window(), [content("tt1:1:2")].as_slice(), "{name}"); }),
            ("unresolved keeps window", |name, m| {
                m.prefetch.window = vec![content("tt1:1:2")];
                m.sources = vec![manifest(9)];
                m.expect(name, need_meta(9));
                m.prefetch.on_meta(&manifest(9), None);
                m.expect(name, retry());
                assert_eq!(m.prefetch.window(), [content("tt1:1:2")].as_slice(), "{name}");
                assert_eq!(m.prefetch.take_cursor_update(), None, "{name}");
            }),
            ("existing paused", |name, m| { m.entries.push(entry(2, RunState::Paused, vec![f(0, "tt1:1:2").progress(D).build()])); m.resolve(name, &["tt1:1:1", "tt1:1:2"]); m.expect(name, retry()); }),
            ("existing downloading", |name, m| { m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(D).build()])); m.resolve(name, &["tt1:1:1", "tt1:1:2"]); m.expect(name, retry()); }),
            ("existing complete", |name, m| { m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()])); m.resolve(name, &["tt1:1:1", "tt1:1:2"]); m.expect(name, retry()); }),
            ("existing failed", |name, m| { m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(FileProgress::Failed(FileFailure::Backend("x".into()))).build()])); m.resolve(name, &["tt1:1:1", "tt1:1:2"]); m.expect(name, need_streams("tt1:1:2")); }),
            ("existing skips failed", |name, m| {
                m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(FileProgress::Failed(FileFailure::Backend("x".into()))).build(), f(1, "tt1:1:2").progress(D).build()]));
                m.resolve(name, &["tt1:1:1", "tt1:1:2"]);
                m.expect(name, retry());
            }),
            ("paused complete does not advance", |name, m| { m.prefetch.ahead = ahead(2); m.entries.push(entry(2, RunState::Paused, vec![f(0, "tt1:1:2").progress(C).build()])); m.resolve(name, &["tt1:1:1", "tt1:1:2", "tt1:1:3"]); m.expect(name, retry()); }),
            ("no streams", |name, m| { m.at_streams(name, "tt1:1:2"); m.prefetch.on_streams(&content("tt1:1:2"), Some(Vec::new())); m.expect(name, retry()); }),
            ("streams error", |name, m| { m.at_streams(name, "tt1:1:2"); m.prefetch.on_streams(&content("tt1:1:2"), None); m.expect(name, retry()); }),
            ("candidate order", |name, m| { m.at_streams(name, "tt1:1:2"); m.prefetch.on_streams(&content("tt1:1:2"), Some(vec![desc(2, "S2", "tt1:1:2", exact(0)), desc(1, "S2", "tt1:1:2", exact(0)), desc(2, "S1", "tt1:1:2", exact(0))])); m.expect(name, trying(desc(1, "S2", "tt1:1:2", exact(0)))); }),
            ("untargeted two videos", |name, m| { let candidate = m.at_layout(name); m.prefetch.on_layout(&candidate, Some(&layout(&[("a.mkv", 10), ("b.mp4", 10)]))); m.expect(name, retry()); }),
            ("untargeted no videos", |name, m| { let candidate = m.at_layout(name); m.prefetch.on_layout(&candidate, Some(&layout(&[("readme.txt", 10)]))); m.expect(name, retry()); }),
            ("untargeted metadata failed", |name, m| { let candidate = m.at_layout(name); m.prefetch.on_layout(&candidate, None); m.expect(name, retry()); }),
            ("selected downloading does not advance", |name, m| {
                m.prefetch.ahead = ahead(2);
                m.resolve(name, &["tt1:1:1", "tt1:1:2", "tt1:1:3"]);
                m.expect(name, need_streams("tt1:1:2"));
                let candidate = m.try_first(name, vec![desc(1, "S1", "tt1:1:2", exact(0))]);
                m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(D).build()]));
                m.prefetch.on_selected(&candidate, true);
                m.expect(name, retry());
            }),
            ("selected complete", |name, m| { m.at_streams(name, "tt1:1:2"); let candidate = m.try_first(name, vec![desc(1, "S1", "tt1:1:2", exact(0))]); m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()])); m.prefetch.on_selected(&candidate, true); m.expect(name, retry()); }),
            ("selected complete more ids", |name, m| {
                m.prefetch.ahead = ahead(2);
                m.resolve(name, &["tt1:1:1", "tt1:1:2", "tt1:1:3"]);
                m.expect(name, need_streams("tt1:1:2"));
                let candidate = m.try_first(name, vec![desc(1, "S1", "tt1:1:2", exact(0))]);
                m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()]));
                m.prefetch.on_selected(&candidate, true);
                m.expect(name, need_streams("tt1:1:3"));
            }),
            ("selected but absent retries", |name, m| { m.at_streams(name, "tt1:1:2"); let candidate = m.try_first(name, vec![desc(1, "S1", "tt1:1:2", exact(0))]); m.prefetch.on_selected(&candidate, true); m.expect(name, retry()); }),
            ("all ids complete", |name, m| { m.prefetch.ahead = ahead(2); m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()])); m.entries.push(entry(3, RunState::Active, vec![f(0, "tt1:1:3").progress(C).build()])); m.resolve(name, &["tt1:1:1", "tt1:1:2", "tt1:1:3"]); m.expect(name, retry()); }),
            ("idempotent while waiting", |name, m| {
                m.expect(name, need_meta(1));
                m.expect(name, need_meta(1));
                m.meta(1, &["tt1:1:1", "tt1:1:2"]);
                m.expect(name, need_streams("tt1:1:2"));
                m.expect(name, need_streams("tt1:1:2"));
                let candidate = desc(1, "S1", "tt1:1:2", exact(0));
                m.prefetch.on_streams(&content("tt1:1:2"), Some(vec![candidate.clone()]));
                m.expect(name, trying(candidate.clone()));
                m.expect(name, trying(candidate));
            }),
            ("mismatched reply ignored", |name, m| {
                m.expect(name, need_meta(1));
                m.prefetch.on_streams(&content("tt1:1:2"), Some(vec![desc(1, "S1", "tt1:1:2", exact(0))]));
                m.prefetch.on_layout(&desc(1, "S1", "tt1:1:2", FileChoice::LargestVideo), Some(&layout(&[("movie.mkv", 10)])));
                m.prefetch.on_selected(&desc(1, "S1", "tt1:1:2", exact(0)), true);
                m.expect(name, need_meta(1));
            }),
            ("exact candidate then next", |name, m| {
                m.at_streams(name, "tt1:1:2");
                let first = m.try_first(name, vec![desc(1, "S1", "tt1:1:2", exact(0)), desc(2, "S1", "tt1:1:2", exact(0))]);
                m.prefetch.on_selected(&first, false);
                m.expect(name, trying(desc(2, "S1", "tt1:1:2", exact(0))));
            }),
            ("all candidates fail", |name, m| {
                m.prefetch.ahead = ahead(2);
                m.resolve(name, &["tt1:1:1", "tt1:1:2", "tt1:1:3"]);
                m.expect(name, need_streams("tt1:1:2"));
                let candidate = m.try_first(name, vec![desc(1, "S1", "tt1:1:2", exact(0))]);
                m.prefetch.on_selected(&candidate, false);
                m.expect(name, retry());
            }),
            ("untargeted one video", |name, m| {
                let mut candidate = m.at_layout(name);
                m.prefetch.on_layout(&candidate, Some(&layout(&[("readme.txt", 10), ("sample.mp4", 10), ("cover.jpg", 10), ("movie.mkv", 10)])));
                candidate.torrent.choice = exact(3);
                m.expect(name, trying(candidate));
            }),
            ("untargeted sample excluded", |name, m| {
                let mut candidate = m.at_layout(name);
                m.prefetch.on_layout(&candidate, Some(&layout(&[("sample.mp4", 10), ("movie.mkv", 10)])));
                candidate.torrent.choice = exact(1);
                m.expect(name, trying(candidate));
            }),
            ("one at a time with longer window", |name, m| {
                m.prefetch.ahead = ahead(3);
                m.entries.push(entry(2, RunState::Active, vec![f(0, "tt1:1:2").progress(C).build()]));
                m.entries.push(entry(3, RunState::Active, vec![f(0, "tt1:1:3").progress(C).build()]));
                m.resolve(name, &["tt1:1:1", "tt1:1:2", "tt1:1:3", "tt1:1:4"]);
                m.expect(name, need_streams("tt1:1:4"));
            }),
            ("two passes after retry", |name, m| {
                m.expect(name, need_meta(1));
                m.meta(1, &["tt1:1:1"]);
                m.expect(name, retry());
                m.prefetch.wake();
                m.expect(name, need_meta(1));
            }),
            ("wake during run reruns immediately", |name, m| {
                m.expect(name, need_meta(1));
                m.prefetch.wake();
                m.meta(1, &["tt1:1:1"]);
                m.expect(name, need_meta(1));
            }),
        ];
        for &(name, row) in rows {
            row(name, &mut fixture());
        }
    }
}
