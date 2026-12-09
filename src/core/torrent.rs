use std::collections::HashSet;
use std::fmt;
use std::hash::Hash;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use data_encoding::{BASE32_NOPAD, HEXLOWER, HEXLOWER_PERMISSIVE};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct InfoHash([u8; 20]);

impl InfoHash {
    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&HEXLOWER.encode(&self.0))
    }
}

impl FromStr for InfoHash {
    type Err = InvalidInfoHash;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        let decoded = if bytes.len() == 40 {
            HEXLOWER_PERMISSIVE.decode(bytes)
        } else if bytes.len() == 32 {
            BASE32_NOPAD.decode(s.to_ascii_uppercase().as_bytes())
        } else {
            return Err(InvalidInfoHash);
        }
        .map_err(|_| InvalidInfoHash)?;
        let hash: [u8; 20] = decoded.try_into().map_err(|_| InvalidInfoHash)?;
        Ok(Self(hash))
    }
}

impl TryFrom<String> for InfoHash {
    type Error = InvalidInfoHash;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<InfoHash> for String {
    fn from(value: InfoHash) -> Self {
        value.to_string()
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn unique<T, K>(items: impl IntoIterator<Item = T>, key: impl Fn(&T) -> K) -> Vec<T>
where
    K: Eq + Hash,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(key(&item)) {
            out.push(item);
        }
    }
    out
}

#[derive(Debug, thiserror::Error)]
#[error("invalid info hash")]
pub struct InvalidInfoHash;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileIdx(u32);

impl FileIdx {
    pub fn new(value: u32) -> Self {
        Self(value)
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileKey {
    pub hash: InfoHash,
    pub idx: FileIdx,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Tracker(Url);

impl Tracker {
    pub fn parse(raw: &str) -> Option<Self> {
        let url = Url::parse(raw).ok()?;
        matches!(url.scheme(), "http" | "https" | "udp" | "ws" | "wss").then_some(Self(url))
    }

    pub fn url(&self) -> &Url {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WebSeed(Url);

impl WebSeed {
    pub fn parse(raw: &str) -> Option<Self> {
        let url = Url::parse(raw).ok()?;
        matches!(url.scheme(), "http" | "https").then_some(Self(url))
    }

    pub fn url(&self) -> &Url {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChoice {
    Exact(FileIdx),
    LargestVideo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentRef {
    pub hash: InfoHash,
    pub choice: FileChoice,
    pub trackers: Vec<Tracker>,
    pub web_seeds: Vec<WebSeed>,
    pub private: bool,
    pub filename_hint: Option<String>,
}

impl TorrentRef {
    pub fn merge_peers(&mut self, other: &TorrentRef) {
        let trackers = unique(
            self.trackers.iter().chain(&other.trackers).cloned(),
            |tracker| tracker.clone(),
        );
        self.trackers = trackers;
        let web_seeds = unique(
            self.web_seeds.iter().chain(&other.web_seeds).cloned(),
            |web_seed| web_seed.clone(),
        );
        self.web_seeds = web_seeds;
        self.private |= other.private;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(PathBuf);

impl RelPath {
    pub fn parse(raw: &str) -> Result<Self, RelPathError> {
        Self::from_components(raw.split('/'))
    }

    pub fn from_components<I, S>(components: I) -> Result<Self, RelPathError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut path = PathBuf::new();
        for raw in components {
            for component in raw.as_ref().split('/') {
                if component.contains('\0') || component == ".." {
                    return Err(RelPathError::Unsafe);
                }
                if component.is_empty() || component == "." {
                    continue;
                }
                path.push(component);
            }
        }
        if path.as_os_str().is_empty() {
            Err(RelPathError::Empty)
        } else {
            Ok(Self(path))
        }
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RelPathError {
    #[error("empty path")]
    Empty,
    #[error("unsafe path")]
    Unsafe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteLen(NonZeroU64);

impl ByteLen {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Debug)]
pub struct TorrentLayout {
    piece_len: NonZeroU64,
    files: Vec<FileSpan>,
}

#[derive(Clone, Debug)]
pub struct FileSpan {
    pub idx: FileIdx,
    pub path: RelPath,
    pub len: u64,
    pub offset: u64,
}

impl TorrentLayout {
    pub fn new(piece_len: u64, files: Vec<(RelPath, u64)>) -> Result<Self, LayoutError> {
        let piece_len = NonZeroU64::new(piece_len).ok_or(LayoutError::InvalidPieceLength)?;
        if files.is_empty() {
            return Err(LayoutError::Empty);
        }
        if u32::try_from(files.len()).is_err() {
            return Err(LayoutError::TooLarge);
        }
        let mut spans = Vec::with_capacity(files.len());
        let mut offset = 0u64;
        for (index, (path, len)) in files.into_iter().enumerate() {
            spans.push(FileSpan {
                idx: FileIdx::new(index as u32),
                path,
                len,
                offset,
            });
            offset = offset.checked_add(len).ok_or(LayoutError::TooLarge)?;
        }
        if offset > 0 && (offset - 1) / piece_len > u64::from(u32::MAX) {
            return Err(LayoutError::TooLarge);
        }
        Ok(Self {
            piece_len,
            files: spans,
        })
    }

    pub fn file(&self, idx: FileIdx) -> Option<&FileSpan> {
        self.files.get(idx.get() as usize)
    }

    pub fn videos(&self) -> impl Iterator<Item = &FileSpan> {
        self.files
            .iter()
            .filter(|file| is_video(file.path.as_path()) && !is_sample(file.path.as_path()))
    }

    pub fn choose(&self, c: &FileChoice) -> Result<ChosenFile, ChooseError> {
        let span = match c {
            FileChoice::Exact(idx) => self.file(*idx).ok_or(ChooseError::UnknownFile)?,
            FileChoice::LargestVideo => self
                .videos()
                .fold(None::<&FileSpan>, |best, file| match best {
                    Some(current) if current.len >= file.len => Some(current),
                    _ => Some(file),
                })
                .ok_or(ChooseError::NoVideo)?,
        };
        let len = ByteLen::new(span.len).ok_or(ChooseError::NoVideo)?;
        Ok(ChosenFile {
            idx: span.idx,
            path: span.path.clone(),
            media: MediaType::from_path(span.path.as_path()),
            pieces: FilePieces {
                piece_len: self.piece_len,
                offset: span.offset,
                len,
            },
        })
    }

    pub fn single_video(&self) -> Option<&FileSpan> {
        let mut videos = self.videos();
        let first = videos.next()?;
        videos.next().is_none().then_some(first)
    }
}

fn file_name(path: &Path) -> Option<&str> {
    path.file_name().and_then(|name| name.to_str())
}

struct MediaEntry {
    extension: &'static str,
    media: &'static str,
    video: bool,
}

const MEDIA_TABLE: &[MediaEntry] = &[
    MediaEntry {
        extension: "mkv",
        media: "video/x-matroska",
        video: true,
    },
    MediaEntry {
        extension: "mp4",
        media: "video/mp4",
        video: true,
    },
    MediaEntry {
        extension: "m4v",
        media: "video/x-m4v",
        video: true,
    },
    MediaEntry {
        extension: "avi",
        media: "video/x-msvideo",
        video: true,
    },
    MediaEntry {
        extension: "webm",
        media: "video/webm",
        video: true,
    },
    MediaEntry {
        extension: "mov",
        media: "video/quicktime",
        video: true,
    },
    MediaEntry {
        extension: "ts",
        media: "video/mp2t",
        video: true,
    },
    MediaEntry {
        extension: "m2ts",
        media: "video/mp2t",
        video: true,
    },
    MediaEntry {
        extension: "vtt",
        media: "text/vtt",
        video: false,
    },
    MediaEntry {
        extension: "jpg",
        media: "image/jpeg",
        video: false,
    },
    MediaEntry {
        extension: "jpeg",
        media: "image/jpeg",
        video: false,
    },
    MediaEntry {
        extension: "png",
        media: "image/png",
        video: false,
    },
    MediaEntry {
        extension: "mp3",
        media: "audio/mpeg",
        video: false,
    },
    MediaEntry {
        extension: "zip",
        media: "application/zip",
        video: false,
    },
];

fn media_entry(extension: &str) -> Option<&'static MediaEntry> {
    MEDIA_TABLE
        .iter()
        .find(|entry| entry.extension == extension)
}

fn is_video(path: &Path) -> bool {
    let Some(name) = file_name(path) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let Some((_, extension)) = lower.rsplit_once('.') else {
        return false;
    };
    media_entry(extension).is_some_and(|entry| entry.video)
}

fn is_ascii_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_sample(path: &Path) -> bool {
    let Some(name) = file_name(path) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rest) = lower.get(from..) {
        let Some(found) = rest.find("sample") else {
            break;
        };
        let start = from + found;
        let end = start + "sample".len();
        let before = lower.get(..start).and_then(|s| s.chars().next_back());
        let after = lower.get(end..).and_then(|s| s.chars().next());
        if !is_ascii_word(before) && !is_ascii_word(after) {
            return true;
        }
        from = end;
    }
    false
}

#[derive(Clone, Debug)]
pub struct ChosenFile {
    pub idx: FileIdx,
    pub path: RelPath,
    pub media: MediaType,
    pub pieces: FilePieces,
}

impl ChosenFile {
    pub fn len(&self) -> ByteLen {
        self.pieces.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MediaType(&'static str);

impl MediaType {
    pub fn from_path(path: &Path) -> Self {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase());
        Self(
            extension
                .as_deref()
                .and_then(media_entry)
                .map(|entry| entry.media)
                .unwrap_or("application/octet-stream"),
        )
    }

    pub fn as_str(&self) -> &'static str {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn end(&self) -> u64 {
        self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeRequest {
    Whole(ByteRange),
    Partial(ByteRange),
}

const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

impl RangeRequest {
    pub fn parse(header: Option<&str>, len: ByteLen) -> Result<Self, Unsatisfiable> {
        let size = len.get();
        let Some(header) = header.filter(|header| !header.is_empty()) else {
            return Ok(Self::Whole(ByteRange {
                start: 0,
                end: size - 1,
            }));
        };
        let rest = header.strip_prefix("bytes=").ok_or(Unsatisfiable)?;
        let (first, second) = rest.split_once('-').ok_or(Unsatisfiable)?;
        if !first.bytes().all(|b| b.is_ascii_digit()) || !second.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(Unsatisfiable);
        }
        if first.is_empty() && second.is_empty() {
            return Err(Unsatisfiable);
        }
        let start = if first.is_empty() {
            let suffix = second.parse::<u64>().unwrap_or(u64::MAX);
            size.saturating_sub(suffix)
        } else {
            first.parse::<u64>().map_err(|_| Unsatisfiable)?
        };
        let end = if !first.is_empty() && !second.is_empty() {
            second
                .parse::<u64>()
                .map(|value| value.min(size - 1))
                .unwrap_or(size - 1)
        } else {
            size - 1
        };
        if start > MAX_SAFE_INTEGER || end > MAX_SAFE_INTEGER {
            return Err(Unsatisfiable);
        }
        if start >= size || end < start {
            return Err(Unsatisfiable);
        }
        Ok(Self::Partial(ByteRange { start, end }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilePieces {
    piece_len: NonZeroU64,
    offset: u64,
    len: ByteLen,
}

impl FilePieces {
    pub fn len(&self) -> ByteLen {
        self.len
    }

    pub fn pieces_for(&self, r: ByteRange) -> std::ops::RangeInclusive<u32> {
        let piece_len = u128::from(self.piece_len.get());
        let first = (u128::from(self.offset) + u128::from(r.start)) / piece_len;
        let last = (u128::from(self.offset) + u128::from(r.end)) / piece_len;
        let first = u32::try_from(first).expect("piece index fits u32 by layout");
        let last = u32::try_from(last).expect("piece index fits u32 by layout");
        first..=last
    }
}

#[derive(Clone, Debug)]
pub struct PieceMap {
    geometry: FilePieces,
    have: Vec<bool>,
}

impl PieceMap {
    pub fn new(geometry: FilePieces, have: Vec<bool>) -> Result<Self, PieceMapError> {
        let last = *geometry
            .pieces_for(ByteRange {
                start: 0,
                end: geometry.len.get() - 1,
            })
            .end();
        let needed = usize::try_from(last)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(PieceMapError::Incomplete)?;
        if have.len() < needed {
            return Err(PieceMapError::Incomplete);
        }
        Ok(Self { geometry, have })
    }

    pub fn readable_from(&self, start: u64, end: u64) -> u64 {
        let len = self.geometry.len.get();
        if start >= len {
            return 0;
        }
        let last = end.min(len - 1);
        if last < start {
            return 0;
        }
        let piece_len = u128::from(self.geometry.piece_len.get());
        let mut position = u128::from(self.geometry.offset) + u128::from(start);
        let mut in_piece = u64::try_from(position % piece_len).expect("piece offset fits u64");
        let mut remaining = last - start + 1;
        let mut available = 0u64;
        while remaining > 0 {
            let piece =
                u32::try_from(position / piece_len).expect("piece index fits u32 by layout");
            if !self.have.get(piece as usize).copied().unwrap_or(false) {
                break;
            }
            let step = (self.geometry.piece_len.get() - in_piece).min(remaining);
            available += step;
            remaining -= step;
            position += u128::from(step);
            in_piece = 0;
        }
        available
    }
}

#[derive(Clone, Debug)]
pub enum Availability {
    Complete,
    Pieces(PieceMap),
    Opaque { done: bool },
}

#[derive(Clone, Debug)]
pub struct MetaInfo {
    pub hash: InfoHash,
    pub layout: TorrentLayout,
    pub trackers: Vec<Tracker>,
    pub web_seeds: Vec<WebSeed>,
    pub private: bool,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentRefParts {
    pub hash: InfoHash,
    pub trackers: Vec<Tracker>,
    pub web_seeds: Vec<WebSeed>,
    pub private: bool,
    pub filename_hint: Option<String>,
}

const MAX_DEPTH: u32 = 100;

enum BValue<'a> {
    Int(i128),
    Bytes(&'a [u8]),
    List(Vec<BNode<'a>>),
    Dict(Vec<(Vec<u8>, BNode<'a>)>),
}

struct BNode<'a> {
    value: BValue<'a>,
    start: usize,
    end: usize,
}

impl<'a> BNode<'a> {
    fn as_dict(&self) -> Option<&[(Vec<u8>, BNode<'a>)]> {
        match &self.value {
            BValue::Dict(entries) => Some(entries),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[BNode<'a>]> {
        match &self.value {
            BValue::List(items) => Some(items),
            _ => None,
        }
    }

    fn as_bytes(&self) -> Option<&'a [u8]> {
        match &self.value {
            BValue::Bytes(bytes) => Some(*bytes),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i128> {
        match &self.value {
            BValue::Int(value) => Some(*value),
            _ => None,
        }
    }

    fn truthy(&self) -> bool {
        match &self.value {
            BValue::Int(value) => *value != 0,
            _ => true,
        }
    }
}

fn entry<'a, 'b>(entries: &'b [(Vec<u8>, BNode<'a>)], key: &[u8]) -> Option<&'b BNode<'a>> {
    entries
        .iter()
        .rev()
        .find(|(name, _)| name.as_slice() == key)
        .map(|(_, node)| node)
}

struct Decoder<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn parse(&mut self, depth: u32) -> Result<BNode<'a>, TorrentFileError> {
        if depth > MAX_DEPTH {
            return Err(TorrentFileError::InvalidBencode);
        }
        let start = self.pos;
        match self.byte() {
            Some(b'i') => self.integer(start),
            Some(b'l') => self.list(start, depth),
            Some(b'd') => self.dict(start, depth),
            Some(b'0'..=b'9') => self.bytes(start),
            _ => Err(TorrentFileError::InvalidBencode),
        }
    }

    fn integer(&mut self, start: usize) -> Result<BNode<'a>, TorrentFileError> {
        self.pos += 1;
        let rest = self
            .input
            .get(self.pos..)
            .ok_or(TorrentFileError::InvalidBencode)?;
        let end = rest
            .iter()
            .position(|byte| *byte == b'e')
            .ok_or(TorrentFileError::InvalidBencode)?;
        let digits = rest.get(..end).ok_or(TorrentFileError::InvalidBencode)?;
        let text = std::str::from_utf8(digits).map_err(|_| TorrentFileError::InvalidBencode)?;
        let value = text
            .parse::<i128>()
            .map_err(|_| TorrentFileError::InvalidBencode)?;
        self.pos += end + 1;
        Ok(BNode {
            value: BValue::Int(value),
            start,
            end: self.pos,
        })
    }

    fn bytes(&mut self, start: usize) -> Result<BNode<'a>, TorrentFileError> {
        let mut len: usize = 0;
        loop {
            let byte = self.byte().ok_or(TorrentFileError::InvalidBencode)?;
            self.pos += 1;
            match byte {
                b':' => break,
                b'0'..=b'9' => {
                    len = len
                        .checked_mul(10)
                        .and_then(|value| value.checked_add(usize::from(byte - b'0')))
                        .ok_or(TorrentFileError::InvalidBencode)?;
                }
                _ => return Err(TorrentFileError::InvalidBencode),
            }
        }
        let end = self
            .pos
            .checked_add(len)
            .ok_or(TorrentFileError::InvalidBencode)?;
        let value = self
            .input
            .get(self.pos..end)
            .ok_or(TorrentFileError::InvalidBencode)?;
        self.pos = end;
        Ok(BNode {
            value: BValue::Bytes(value),
            start,
            end,
        })
    }

    fn list(&mut self, start: usize, depth: u32) -> Result<BNode<'a>, TorrentFileError> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            if self.byte() == Some(b'e') {
                self.pos += 1;
                break;
            }
            items.push(self.parse(depth + 1)?);
        }
        Ok(BNode {
            value: BValue::List(items),
            start,
            end: self.pos,
        })
    }

    fn dict(&mut self, start: usize, depth: u32) -> Result<BNode<'a>, TorrentFileError> {
        self.pos += 1;
        let mut entries = Vec::new();
        loop {
            if self.byte() == Some(b'e') {
                self.pos += 1;
                break;
            }
            let key = self.parse(depth + 1)?;
            let BValue::Bytes(key) = key.value else {
                return Err(TorrentFileError::InvalidBencode);
            };
            let value = self.parse(depth + 1)?;
            entries.push((key.to_vec(), value));
        }
        Ok(BNode {
            value: BValue::Dict(entries),
            start,
            end: self.pos,
        })
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn path_components(node: &BNode<'_>) -> Result<Vec<String>, TorrentFileError> {
    match &node.value {
        BValue::Bytes(bytes) => Ok(vec![text(bytes)]),
        BValue::List(items) => items
            .iter()
            .map(|item| {
                item.as_bytes()
                    .map(text)
                    .ok_or(TorrentFileError::InvalidLayout)
            })
            .collect(),
        _ => Err(TorrentFileError::InvalidLayout),
    }
}

fn torrent_trackers(top: &[(Vec<u8>, BNode<'_>)]) -> Result<Vec<Tracker>, TorrentFileError> {
    let mut raw: Vec<&[u8]> = Vec::new();
    match entry(top, b"announce-list").map(|node| &node.value) {
        Some(BValue::List(tiers)) if !tiers.is_empty() => {
            for tier in tiers {
                let urls = tier.as_list().ok_or(TorrentFileError::InvalidTrackerList)?;
                for url in urls {
                    if let Some(bytes) = url.as_bytes() {
                        raw.push(bytes);
                    }
                }
            }
        }
        _ => {
            if let Some(bytes) = entry(top, b"announce").and_then(|node| node.as_bytes()) {
                raw.push(bytes);
            }
        }
    }
    Ok(unique(
        raw.into_iter()
            .filter_map(|bytes| Tracker::parse(&text(bytes))),
        |tracker| tracker.clone(),
    ))
}

fn torrent_web_seeds(top: &[(Vec<u8>, BNode<'_>)]) -> Vec<WebSeed> {
    let mut raw: Vec<&[u8]> = Vec::new();
    match entry(top, b"url-list").map(|node| &node.value) {
        Some(BValue::Bytes(bytes)) => {
            if !bytes.is_empty() {
                raw.push(bytes);
            }
        }
        Some(BValue::List(items)) => {
            for item in items {
                if let Some(bytes) = item.as_bytes() {
                    raw.push(bytes);
                }
            }
        }
        _ => {}
    }
    unique(
        raw.into_iter()
            .filter_map(|bytes| WebSeed::parse(&text(bytes))),
        |web_seed| web_seed.clone(),
    )
}

pub fn parse_torrent_file(bytes: &[u8]) -> Result<MetaInfo, TorrentFileError> {
    let root = Decoder::new(bytes).parse(0)?;
    let top = root.as_dict().ok_or(TorrentFileError::InvalidBencode)?;
    let info_node = entry(top, b"info").ok_or(TorrentFileError::MissingInfo)?;
    let info = info_node.as_dict().ok_or(TorrentFileError::MissingInfo)?;
    let raw_info = bytes
        .get(info_node.start..info_node.end)
        .ok_or(TorrentFileError::MissingInfo)?;
    let hash = InfoHash(Sha1::digest(raw_info).into());
    let name_node = match entry(info, b"name.utf-8") {
        Some(node) if node.truthy() => node,
        _ => entry(info, b"name").ok_or(TorrentFileError::InvalidLayout)?,
    };
    let name = text(
        name_node
            .as_bytes()
            .ok_or(TorrentFileError::InvalidLayout)?,
    );
    if name.is_empty() {
        return Err(TorrentFileError::InvalidName);
    }
    let piece_len = entry(info, b"piece length")
        .and_then(|node| node.as_int())
        .and_then(|value| u64::try_from(value).ok())
        .ok_or(TorrentFileError::InvalidLayout)?;
    entry(info, b"pieces")
        .and_then(|node| node.as_bytes())
        .ok_or(TorrentFileError::InvalidLayout)?;
    let mut files: Vec<(RelPath, u64)> = Vec::new();
    if let Some(files_node) = entry(info, b"files") {
        let list = files_node
            .as_list()
            .ok_or(TorrentFileError::InvalidLayout)?;
        for file in list {
            let dict = file.as_dict().ok_or(TorrentFileError::InvalidLayout)?;
            let length = entry(dict, b"length")
                .and_then(|node| node.as_int())
                .and_then(|value| u64::try_from(value).ok())
                .ok_or(TorrentFileError::InvalidLayout)?;
            let path_node = match entry(dict, b"path.utf-8") {
                Some(node) if node.truthy() => node,
                _ => entry(dict, b"path").ok_or(TorrentFileError::InvalidLayout)?,
            };
            let components = path_components(path_node)?;
            let path = RelPath::from_components(
                std::iter::once(name.as_str()).chain(components.iter().map(String::as_str)),
            )
            .map_err(|_| TorrentFileError::InvalidLayout)?;
            files.push((path, length));
        }
    } else {
        let length = entry(info, b"length")
            .and_then(|node| node.as_int())
            .and_then(|value| u64::try_from(value).ok())
            .ok_or(TorrentFileError::InvalidLayout)?;
        let path = RelPath::parse(&name).map_err(|error| match error {
            RelPathError::Empty => TorrentFileError::InvalidName,
            RelPathError::Unsafe => TorrentFileError::InvalidLayout,
        })?;
        files.push((path, length));
    }
    let layout =
        TorrentLayout::new(piece_len, files).map_err(|_| TorrentFileError::InvalidLayout)?;
    let trackers = torrent_trackers(top)?;
    let web_seeds = torrent_web_seeds(top);
    let private = entry(info, b"private").is_some_and(|node| node.truthy());
    Ok(MetaInfo {
        hash,
        layout,
        trackers,
        web_seeds,
        private,
        name,
    })
}

fn percent_decode(raw: &str) -> Result<String, MagnetError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let high = bytes
                .get(index + 1)
                .copied()
                .and_then(hex_value)
                .ok_or(MagnetError::InvalidPercentEncoding)?;
            let low = bytes
                .get(index + 2)
                .copied()
                .and_then(hex_value)
                .ok_or(MagnetError::InvalidPercentEncoding)?;
            out.push(high << 4 | low);
            index += 3;
        } else {
            out.push(byte);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| MagnetError::InvalidPercentEncoding)
}

fn magnet_hash(values: &[&str]) -> Result<InfoHash, MagnetError> {
    let mut hash: Option<Result<InfoHash, MagnetError>> = None;
    for value in values {
        let Some(rest) = value.strip_prefix("urn:btih:") else {
            continue;
        };
        let candidate = if rest.len() >= 40 {
            rest.get(..40)
        } else if rest.len() >= 32 {
            rest.get(..32)
        } else {
            None
        };
        if let Some(candidate) = candidate {
            hash = Some(
                candidate
                    .parse::<InfoHash>()
                    .map_err(|_| MagnetError::InvalidInfoHash),
            );
        }
    }
    hash.unwrap_or(Err(MagnetError::MissingInfoHash))
}

pub fn parse_magnet(uri: &str) -> Result<TorrentRefParts, MagnetError> {
    let rest = uri
        .strip_prefix("stream-magnet:")
        .or_else(|| uri.strip_prefix("magnet:"))
        .ok_or(MagnetError::MissingInfoHash)?;
    let data = rest.strip_prefix('?').ok_or(MagnetError::MissingInfoHash)?;
    let mut xts: Vec<&str> = Vec::new();
    let mut trackers: Vec<String> = Vec::new();
    let mut sources: Vec<String> = Vec::new();
    let mut seeds: Vec<String> = Vec::new();
    let mut filename_hint = None;
    for param in data.split('&') {
        let mut parts = param.split('=');
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(value) = parts.next() else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        match key {
            "xt" => xts.push(value),
            "tr" => trackers.push(percent_decode(value)?),
            "as" => sources.push(percent_decode(value)?),
            "ws" => seeds.push(percent_decode(value)?),
            "dn" => filename_hint = Some(percent_decode(value)?.replace('+', " ")),
            _ => {}
        }
    }
    let hash = magnet_hash(&xts)?;
    let trackers = unique(
        trackers
            .into_iter()
            .filter_map(|value| Tracker::parse(&value)),
        |tracker| tracker.clone(),
    );
    let mut raw_seeds = sources;
    raw_seeds.extend(seeds);
    let web_seeds = unique(
        raw_seeds
            .into_iter()
            .filter_map(|value| WebSeed::parse(&value)),
        |web_seed| web_seed.clone(),
    );
    Ok(TorrentRefParts {
        hash,
        trackers,
        web_seeds,
        private: false,
        filename_hint,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("invalid piece length")]
    InvalidPieceLength,
    #[error("empty torrent")]
    Empty,
    #[error("torrent layout too large")]
    TooLarge,
}

#[derive(Debug, thiserror::Error)]
pub enum ChooseError {
    #[error("no video file")]
    NoVideo,
    #[error("unknown file index")]
    UnknownFile,
}

#[derive(Debug, thiserror::Error)]
#[error("range not satisfiable")]
pub struct Unsatisfiable;

#[derive(Debug, thiserror::Error)]
pub enum PieceMapError {
    #[error("piece map does not cover the file")]
    Incomplete,
}

#[derive(Debug, thiserror::Error)]
pub enum TorrentFileError {
    #[error("invalid bencode")]
    InvalidBencode,
    #[error("missing info dictionary")]
    MissingInfo,
    #[error("invalid torrent layout")]
    InvalidLayout,
    #[error("invalid name")]
    InvalidName,
    #[error("invalid tracker list")]
    InvalidTrackerList,
}

#[derive(Debug, thiserror::Error)]
pub enum MagnetError {
    #[error("missing info hash")]
    MissingInfoHash,
    #[error("invalid info hash")]
    InvalidInfoHash,
    #[error("invalid percent encoding")]
    InvalidPercentEncoding,
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HEX: &str = "0123456789abcdef0123456789abcdef01234567";
    const BASE32: &str = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH";
    const PIECES: [u8; 40] = [0xab; 40];

    fn hash(hex: &str) -> InfoHash {
        InfoHash::from_str(hex).unwrap()
    }

    fn tracker(url: &str) -> Tracker {
        Tracker::parse(url).unwrap()
    }

    fn seed(url: &str) -> WebSeed {
        WebSeed::parse(url).unwrap()
    }

    fn byte_len(len: u64) -> ByteLen {
        ByteLen::new(len).unwrap()
    }

    fn range(start: u64, end: u64) -> ByteRange {
        ByteRange { start, end }
    }

    fn path(raw: &str) -> RelPath {
        RelPath::parse(raw).unwrap()
    }

    fn geometry(piece_len: u64, offset: u64, len: u64) -> FilePieces {
        FilePieces {
            piece_len: NonZeroU64::new(piece_len).unwrap(),
            offset,
            len: byte_len(len),
        }
    }

    fn layout(files: Vec<(&str, u64)>) -> TorrentLayout {
        TorrentLayout::new(
            16384,
            files
                .into_iter()
                .map(|(name, len)| (path(name), len))
                .collect(),
        )
        .unwrap()
    }

    fn spans(layout: &TorrentLayout) -> Vec<(&str, u64, u64)> {
        let mut out = Vec::new();
        let mut index = 0u32;
        while let Some(file) = layout.file(FileIdx::new(index)) {
            out.push((file.path.as_path().to_str().unwrap(), file.len, file.offset));
            index += 1;
        }
        out
    }

    #[test]
    fn s_range_table() {
        #[rustfmt::skip]
        let cases: &[(Option<&str>, u64, Option<RangeRequest>)] = &[
            (None, 100, Some(RangeRequest::Whole(range(0, 99)))),
            (Some(""), 100, Some(RangeRequest::Whole(range(0, 99)))),
            (Some(" "), 100, None),
            (Some("bytes=0-0"), 100, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=0-"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=-5"), 100, Some(RangeRequest::Partial(range(95, 99)))),
            (Some("bytes=95-200"), 100, Some(RangeRequest::Partial(range(95, 99)))),
            (Some("bytes=100-"), 100, None),
            (Some("bytes=-0"), 100, None),
            (Some("bytes=-"), 100, None),
            (Some("bytes=-101"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=10-1"), 100, None),
            (Some("bytes=0-1,2-3"), 100, None),
            (Some("invalid"), 100, None),
            (Some("Bytes=0-1"), 100, None),
            (Some("bytes=0 -1"), 100, None),
            (Some("bytes=0-1 "), 100, None),
            (Some("bytes=0-1\n"), 100, None),
            (Some("bytes=00-01"), 100, Some(RangeRequest::Partial(range(0, 1)))),
            (Some("bytes=000-000"), 100, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=99-99"), 100, Some(RangeRequest::Partial(range(99, 99)))),
            (Some("bytes=99-"), 100, Some(RangeRequest::Partial(range(99, 99)))),
            (Some("bytes=0-18446744073709551615"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=0-9007199254740992"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=9007199254740992-"), 100, None),
            (Some("bytes=0-"), 9007199254740992, Some(RangeRequest::Partial(range(0, 9007199254740991)))),
            (Some("bytes=0-"), 18014398509481984, None),
            (Some("bytes=9007199254740992-"), 18014398509481984, None),
            (Some("bytes=9007199254740991-9007199254740991"), 18014398509481984, Some(RangeRequest::Partial(range(9007199254740991, 9007199254740991)))),
            (Some("bytes=0-9007199254740991"), 18014398509481984, Some(RangeRequest::Partial(range(0, 9007199254740991)))),
            (Some("bytes=0-9007199254740992"), 18014398509481984, None),
            (Some("bytes=-1"), 18014398509481984, None),
            (Some("bytes=-999999999999999999999999"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=999999999999999999999999-"), 100, None),
            (Some("bytes=0-0"), 1, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=-2"), 1, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=1-"), 1, None),
            (Some("bytes=+0-1"), 100, None),
        ];
        for (index, (header, len, expected)) in cases.iter().enumerate() {
            assert_eq!(
                RangeRequest::parse(*header, byte_len(*len)).ok(),
                *expected,
                "row {}",
                index + 1
            );
        }
    }

    #[test]
    fn s_file_pieces_table() {
        #[rustfmt::skip]
        let cases: &[(u64, u64, u64, u64, u64, u32, u32)] = &[
            (16384, 0, 100, 0, 99, 0, 0),
            (16384, 0, 16384, 0, 16383, 0, 0),
            (16384, 0, 16385, 0, 16384, 0, 1),
            (16384, 100, 16384, 0, 16383, 0, 1),
            (16384, 16383, 2, 0, 1, 0, 1),
            (16384, 16384, 1, 0, 0, 1, 1),
            (16, 10, 100, 0, 0, 0, 0),
            (16, 10, 100, 5, 5, 0, 0),
            (16, 10, 100, 6, 6, 1, 1),
            (16, 10, 100, 0, 99, 0, 6),
            (1, 0, 5, 0, 4, 0, 4),
            (16384, 0, 100, 99, 99, 0, 0),
        ];
        for (index, (piece_len, offset, len, start, end, first, last)) in cases.iter().enumerate() {
            let pieces = geometry(*piece_len, *offset, *len).pieces_for(range(*start, *end));
            assert_eq!(pieces, *first..=*last, "row F{}", index + 1);
        }
    }

    type PieceMapRow<'a> = (u64, u64, u64, &'a [bool], u64, u64, u64);

    #[test]
    fn s_piece_map_table() {
        #[rustfmt::skip]
        let geometry_rows: &[(u64, u64, u64, usize, bool)] = &[
            (10, 0, 25, 2, false),
            (10, 0, 25, 3, true),
            (10, 0, 25, 8, true),
            (10, 5, 20, 3, true),
        ];
        for (index, (piece_len, offset, len, have_len, expected)) in
            geometry_rows.iter().enumerate()
        {
            let map = PieceMap::new(geometry(*piece_len, *offset, *len), vec![true; *have_len]);
            assert_eq!(map.is_ok(), *expected, "row M{}", index + 1);
        }
        #[rustfmt::skip]
        let rows: &[PieceMapRow<'_>] = &[
            (10, 0, 25, &[true, false, true], 0, 24, 10),
            (10, 0, 25, &[true, false, true], 5, 24, 5),
            (10, 0, 25, &[true, false, true], 10, 24, 0),
            (10, 0, 25, &[true, false, true], 20, 24, 5),
            (10, 0, 25, &[true, false, true], 0, 4, 5),
            (10, 0, 25, &[true, false, true], 0, 100, 10),
            (10, 0, 25, &[true, true, true], 0, 24, 25),
            (10, 0, 25, &[true, true, true], 15, 24, 10),
            (10, 5, 20, &[true, true, false], 0, 19, 15),
            (10, 5, 20, &[true, true, false], 5, 19, 10),
            (10, 5, 20, &[true, false, true], 0, 19, 5),
            (10, 5, 20, &[true, true, true], 15, 19, 5),
            (10, 0, 25, &[true, true, true, true, true, true], 0, 100, 25),
        ];
        for (index, (piece_len, offset, len, have, start, end, expected)) in rows.iter().enumerate()
        {
            let map = PieceMap::new(geometry(*piece_len, *offset, *len), have.to_vec()).unwrap();
            assert_eq!(
                map.readable_from(*start, *end),
                *expected,
                "row N{}",
                index + 1
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn s_pieces_props(
            piece_len in 1u64..=4096,
            offset in 0u64..=200_000,
            len in 1u64..=200_000,
            start_seed in 0u64..200_000,
            end_seed in 0u64..200_000,
            extra in 0usize..=4,
        ) {
            let start = start_seed % len;
            let end = start + end_seed % (len - start);
            let geometry = geometry(piece_len, offset, len);
            let pieces = geometry.pieces_for(range(start, end));
            prop_assert_eq!(*pieces.start(), ((offset + start) / piece_len) as u32);
            prop_assert_eq!(*pieces.end(), ((offset + end) / piece_len) as u32);
            prop_assert!(pieces.start() <= pieces.end());
            for piece in pieces {
                prop_assert!(u64::from(piece) * piece_len <= offset + end);
                prop_assert!((u64::from(piece) + 1) * piece_len > offset + start);
            }
            let covered = ((offset + len - 1) / piece_len) as usize + 1 + extra;
            let have: Vec<bool> = (0..covered).map(|i| (i * 7 + 3) % 5 != 0).collect();
            let first_available = have
                .get(((offset + start) / piece_len) as usize)
                .copied()
                .unwrap_or(false);
            let map = PieceMap::new(geometry, have).unwrap();
            let available = map.readable_from(start, end);
            prop_assert!(available <= end - start + 1);
            prop_assert!(available <= len - start);
            prop_assert_eq!(available > 0, first_available);
            let all = PieceMap::new(geometry, vec![true; covered]).unwrap();
            prop_assert_eq!(all.readable_from(start, end), end - start + 1);
        }
    }

    #[test]
    fn s_rel_path_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Result<&str, RelPathError>)] = &[
            ("movie.mp4", Ok("movie.mp4")),
            ("dir/movie.mp4", Ok("dir/movie.mp4")),
            ("a/b/c", Ok("a/b/c")),
            ("", Err(RelPathError::Empty)),
            ("/abs.mp4", Ok("abs.mp4")),
            ("..", Err(RelPathError::Unsafe)),
            ("a/../b", Err(RelPathError::Unsafe)),
            ("a/..", Err(RelPathError::Unsafe)),
            ("../a", Err(RelPathError::Unsafe)),
            ("a\0b.mp4", Err(RelPathError::Unsafe)),
            (concat!("a/", "/b"), Ok(concat!("a/", "b"))),
            ("./a", Ok("a")),
            ("a/", Ok("a")),
            ("a\\b.mp4", Ok("a\\b.mp4")),
            ("...", Ok("...")),
            ("a..b/c", Ok("a..b/c")),
        ];
        for (index, (input, expected)) in cases.iter().enumerate() {
            let actual = RelPath::parse(input);
            match expected {
                Ok(expected) => assert_eq!(
                    actual.unwrap().as_path(),
                    Path::new(expected),
                    "row {}",
                    index + 1
                ),
                Err(expected) => assert_eq!(actual.unwrap_err(), *expected, "row {}", index + 1),
            }
        }
    }

    #[test]
    fn s_layout_table() {
        assert_eq!(
            spans(&layout(vec![("a", 10), ("b", 20), ("c", 5)])),
            vec![("a", 10, 0), ("b", 20, 10), ("c", 5, 30)]
        );
        assert_eq!(
            spans(&layout(vec![("a", 10), ("b", 0), ("c", 5)])),
            vec![("a", 10, 0), ("b", 0, 10), ("c", 5, 10)]
        );
        assert!(matches!(
            TorrentLayout::new(16384, vec![]),
            Err(LayoutError::Empty)
        ));
        assert!(matches!(
            TorrentLayout::new(0, vec![(path("a"), 10)]),
            Err(LayoutError::InvalidPieceLength)
        ));
        assert!(matches!(
            TorrentLayout::new(16384, vec![(path("a"), u64::MAX), (path("b"), 1)]),
            Err(LayoutError::TooLarge)
        ));
        let boundary = u64::from(u32::MAX) + 1;
        assert_eq!(
            spans(&TorrentLayout::new(1, vec![(path("a"), boundary)]).unwrap()),
            vec![("a", boundary, 0)]
        );
        assert!(matches!(
            TorrentLayout::new(1, vec![(path("a"), boundary + 1)]),
            Err(LayoutError::TooLarge)
        ));
    }

    #[test]
    fn s_choose_table() {
        let multi = layout(vec![
            ("a.txt", 100),
            ("b.mp4", 200),
            ("sample.mp4", 500),
            ("c.mkv", 200),
            ("d.MP4", 0),
        ]);
        let chosen = multi.choose(&FileChoice::LargestVideo).unwrap();
        assert_eq!(
            (
                chosen.idx,
                chosen.path.as_path(),
                chosen.len().get(),
                chosen.media.as_str()
            ),
            (FileIdx::new(1), Path::new("b.mp4"), 200, "video/mp4")
        );
        let chosen = multi.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
        assert_eq!(chosen.idx, FileIdx::new(0));
        assert_eq!(chosen.media.as_str(), "application/octet-stream");
        assert_eq!(
            multi
                .choose(&FileChoice::Exact(FileIdx::new(2)))
                .unwrap()
                .idx,
            FileIdx::new(2)
        );
        assert!(matches!(
            multi.choose(&FileChoice::Exact(FileIdx::new(4))),
            Err(ChooseError::NoVideo)
        ));
        assert!(matches!(
            multi.choose(&FileChoice::Exact(FileIdx::new(9))),
            Err(ChooseError::UnknownFile)
        ));
        assert!(matches!(
            layout(vec![("x.txt", 10)]).choose(&FileChoice::LargestVideo),
            Err(ChooseError::NoVideo)
        ));
        assert!(matches!(
            layout(vec![("sample.mp4", 10)]).choose(&FileChoice::LargestVideo),
            Err(ChooseError::NoVideo)
        ));
        assert_eq!(
            layout(vec![("s.mp4", 10), ("t.mp4", 10)])
                .choose(&FileChoice::LargestVideo)
                .unwrap()
                .idx,
            FileIdx::new(0)
        );
        assert_eq!(
            layout(vec![("SAMPLE.MKV", 10), ("movie.mkv", 5)])
                .choose(&FileChoice::LargestVideo)
                .unwrap()
                .idx,
            FileIdx::new(1)
        );
        assert_eq!(
            layout(vec![("movie_sample.mkv", 10), ("_sample.mkv", 5)])
                .choose(&FileChoice::LargestVideo)
                .unwrap()
                .idx,
            FileIdx::new(0)
        );
        assert_eq!(
            layout(vec![
                ("movie_sample.mkv", 10),
                ("_sample.mkv", 5),
                ("x_sample_y.mkv", 20)
            ])
            .choose(&FileChoice::LargestVideo)
            .unwrap()
            .idx,
            FileIdx::new(2)
        );
        assert_eq!(
            layout(vec![("other.mp4", 10), ("sampleé.mp4", 20)])
                .choose(&FileChoice::LargestVideo)
                .unwrap()
                .idx,
            FileIdx::new(0)
        );
        #[rustfmt::skip]
        let media_cases: &[(&str, &str)] = &[
            ("movie.mkv", "video/x-matroska"),
            ("movie.MP4", "video/mp4"),
            ("movie.m4v", "video/x-m4v"),
            ("movie.avi", "video/x-msvideo"),
            ("movie.webm", "video/webm"),
            ("movie.mov", "video/quicktime"),
            ("movie.ts", "video/mp2t"),
            ("movie.m2ts", "video/mp2t"),
            ("movie.srt", "application/octet-stream"),
            ("movie", "application/octet-stream"),
            ("movie.mp4.tmp", "application/octet-stream"),
            (".mp4", "application/octet-stream"),
            ("movie.", "application/octet-stream"),
            ("dir.mp4/movie", "application/octet-stream"),
        ];
        for &(name, expected) in media_cases {
            let chosen = layout(vec![(name, 10)])
                .choose(&FileChoice::Exact(FileIdx::new(0)))
                .unwrap();
            assert_eq!(chosen.media.as_str(), expected, "{name}");
        }
    }

    type SingleVideoRow<'a> = (&'a [(&'a str, u64)], Option<u32>);

    #[test]
    fn s_single_video_table() {
        #[rustfmt::skip]
        let cases: &[SingleVideoRow<'_>] = &[
            (&[("a.mp4", 1)], Some(0)),
            (&[("a.mp4", 1), ("b.mkv", 2)], None),
            (&[("a.txt", 1)], None),
            (&[("movie.mp4", 1), ("sample.mp4", 2)], Some(0)),
            (&[("movie.mp4", 0)], Some(0)),
            (&[("x-sample-y.mp4", 1)], None),
            (&[("movie.m2ts", 1)], Some(0)),
            (&[("a.b.mp4", 1)], Some(0)),
        ];
        for (index, (files, expected)) in cases.iter().enumerate() {
            assert_eq!(
                layout(files.to_vec())
                    .single_video()
                    .map(|file| file.idx.get()),
                *expected,
                "row V{}",
                index + 1
            );
        }
    }

    fn torrent_ref(trackers: &[&str], web_seeds: &[&str], private: bool, hint: &str) -> TorrentRef {
        TorrentRef {
            hash: hash(HEX),
            choice: FileChoice::LargestVideo,
            trackers: trackers.iter().map(|url| tracker(url)).collect(),
            web_seeds: web_seeds.iter().map(|url| seed(url)).collect(),
            private,
            filename_hint: Some(hint.to_string()),
        }
    }

    #[test]
    fn s_merge_peers_table() {
        let a = torrent_ref(
            &["http://a/1", "udp://b:1"],
            &["http://w/1"],
            false,
            "a.mkv",
        );
        let b = torrent_ref(
            &["udp://b:1", "http://c/2"],
            &["http://w/1", "http://w/2"],
            true,
            "b.mkv",
        );
        let mut merged = a.clone();
        merged.merge_peers(&b);
        assert_eq!(
            merged.trackers,
            vec![
                tracker("http://a/1"),
                tracker("udp://b:1"),
                tracker("http://c/2")
            ]
        );
        assert_eq!(
            merged.web_seeds,
            vec![seed("http://w/1"), seed("http://w/2")]
        );
        assert!(merged.private);
        assert_eq!(merged.filename_hint.as_deref(), Some("a.mkv"));
        let mut reversed = b.clone();
        reversed.merge_peers(&a);
        assert_eq!(
            reversed.trackers,
            vec![
                tracker("udp://b:1"),
                tracker("http://c/2"),
                tracker("http://a/1")
            ]
        );
        assert!(reversed.private);
    }

    #[derive(Debug)]
    enum Magnet {
        Ok {
            hash: InfoHash,
            trackers: Vec<Tracker>,
            seeds: Vec<WebSeed>,
            hint: Option<&'static str>,
        },
        Missing,
        InvalidHash,
        Percent,
    }

    fn magnet_ok(hash: InfoHash) -> Magnet {
        Magnet::Ok {
            hash,
            trackers: vec![],
            seeds: vec![],
            hint: None,
        }
    }

    #[test]
    fn s_magnet_table() {
        let h = hash(HEX);
        let other = hash("ffffffffffffffffffffffffffffffffffffffff");
        #[rustfmt::skip]
        let cases: &[(String, Magnet)] = &[
            (format!("magnet:?xt=urn:btih:{HEX}"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{}", HEX.to_ascii_uppercase()), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{BASE32}"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{}", BASE32.to_ascii_lowercase()), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{HEX}&tr=http%3A%2F%2Fa.example%2Fann&tr=udp%3A%2F%2Fb.example%3A80"), Magnet::Ok { hash: h, trackers: vec![tracker("http://a.example/ann"), tracker("udp://b.example:80")], seeds: vec![], hint: None }),
            (format!("magnet:?xt=urn:btih:{HEX}&tr=http%3A%2F%2Fa.example%2Fann&tr=http%3A%2F%2Fa.example%2Fann"), Magnet::Ok { hash: h, trackers: vec![tracker("http://a.example/ann")], seeds: vec![], hint: None }),
            (format!("magnet:?xt=urn:btih:{HEX}&tr=HTTP%3A%2F%2FA.EXAMPLE%2Fx&tr=http%3A%2F%2Fa.example%2Fx"), Magnet::Ok { hash: h, trackers: vec![tracker("http://a.example/x")], seeds: vec![], hint: None }),
            (format!("magnet:?xt=urn:btih:{HEX}&ws=https%3A%2F%2Fw.example%2Ff&ws=https%3A%2F%2Fw.example%2Ff"), Magnet::Ok { hash: h, trackers: vec![], seeds: vec![seed("https://w.example/f")], hint: None }),
            (format!("magnet:?xt=urn:btih:{HEX}&as=https%3A%2F%2Fs.example%2Ff&ws=https%3A%2F%2Fw.example%2Ff"), Magnet::Ok { hash: h, trackers: vec![], seeds: vec![seed("https://s.example/f"), seed("https://w.example/f")], hint: None }),
            (format!("stream-magnet:?xt=urn:btih:{HEX}"), magnet_ok(h)),
            (format!("MAGNET:?xt=urn:btih:{HEX}"), Magnet::Missing),
            (format!("magnet:xt=urn:btih:{HEX}"), Magnet::Missing),
            (format!("magnet:?xt=urn:btih:{HEX}&dn=My%20Show%2BEP1"), Magnet::Ok { hash: h, trackers: vec![], seeds: vec![], hint: Some("My Show EP1") }),
            (format!("magnet:?xt=urn:btih:{HEX}&dn=My+Show"), Magnet::Ok { hash: h, trackers: vec![], seeds: vec![], hint: Some("My Show") }),
            (format!("magnet:?xt=urn:btih:{HEX}&dn=%E7%94%B5%E5%BD%B1"), Magnet::Ok { hash: h, trackers: vec![], seeds: vec![], hint: Some("电影") }),
            (format!("magnet:?xt=urn:btih:{HEX}&ix=3"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{HEX}00"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{}", "0".repeat(32)), Magnet::InvalidHash),
            (format!("magnet:?xt=urn:btmh:1220{}", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"), Magnet::Missing),
            (format!("magnet:?xt=urn:btih:{HEX}&xt=urn:btih:{}", "f".repeat(40)), magnet_ok(other)),
            (format!("magnet:?xt=urn%3Abtih%3A{HEX}"), Magnet::Missing),
            ("magnet:?xt=urn:btih:".to_string(), Magnet::Missing),
            ("magnet:?".to_string(), Magnet::Missing),
            ("magnet:".to_string(), Magnet::Missing),
            (format!("magnet:?xt=urn:btih:{HEX}#fragment"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{HEX}&tr=not-a-url"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{HEX}&tr=ftp%3A%2F%2Fx%2Fa"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{HEX}&ws=ftp%3A%2F%2Fx%2Ff"), magnet_ok(h)),
            (format!("magnet:?xt=urn:btih:{HEX}&tr=http%3A%2F%2Fa%2F%zz"), Magnet::Percent),
        ];
        for (index, (uri, expected)) in cases.iter().enumerate() {
            match expected {
                Magnet::Ok {
                    hash,
                    trackers,
                    seeds,
                    hint,
                } => {
                    let actual = parse_magnet(uri).unwrap();
                    assert_eq!(actual.hash, *hash, "row MG{}", index + 1);
                    assert_eq!(&actual.trackers, trackers, "row MG{}", index + 1);
                    assert_eq!(&actual.web_seeds, seeds, "row MG{}", index + 1);
                    assert_eq!(
                        actual.filename_hint.as_deref(),
                        *hint,
                        "row MG{}",
                        index + 1
                    );
                    assert!(!actual.private, "row MG{}", index + 1);
                }
                Magnet::Missing => assert!(
                    matches!(parse_magnet(uri), Err(MagnetError::MissingInfoHash)),
                    "row MG{}",
                    index + 1
                ),
                Magnet::InvalidHash => assert!(
                    matches!(parse_magnet(uri), Err(MagnetError::InvalidInfoHash)),
                    "row MG{}",
                    index + 1
                ),
                Magnet::Percent => assert!(
                    matches!(parse_magnet(uri), Err(MagnetError::InvalidPercentEncoding)),
                    "row MG{}",
                    index + 1
                ),
            }
        }
        #[rustfmt::skip]
        let hash_cases: &[(&str, bool)] = &[
            ("0123456789abcdef0123456789abcdef01234567", true),
            ("0123456789abcdef0123456789abcdef012345678", false),
            ("AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH", true),
            ("AERUKZ4JVPG66AJDIVTYTK6N54ASGRLHA", false),
        ];
        for (index, (value, expected)) in hash_cases.iter().enumerate() {
            assert_eq!(
                InfoHash::from_str(value).is_ok(),
                *expected,
                "hash row {}",
                index + 1
            );
        }
    }

    enum B<'a> {
        Int(i128),
        Str(&'a [u8]),
        List(Vec<B<'a>>),
        Dict(Vec<(&'a str, B<'a>)>),
    }

    fn bencode(value: &B<'_>) -> Vec<u8> {
        match value {
            B::Int(value) => format!("i{value}e").into_bytes(),
            B::Str(bytes) => {
                let mut out = format!("{}:", bytes.len()).into_bytes();
                out.extend_from_slice(bytes);
                out
            }
            B::List(items) => {
                let mut out = vec![b'l'];
                for item in items {
                    out.extend(bencode(item));
                }
                out.push(b'e');
                out
            }
            B::Dict(entries) => {
                let mut out = vec![b'd'];
                for (key, value) in entries {
                    out.extend(bencode(&B::Str(key.as_bytes())));
                    out.extend(bencode(value));
                }
                out.push(b'e');
                out
            }
        }
    }

    fn torrent(info: B<'_>, top: Vec<(&str, B<'_>)>) -> Vec<u8> {
        let mut entries = top;
        entries.push(("info", info));
        bencode(&B::Dict(entries))
    }

    fn standard_info<'a>() -> B<'a> {
        B::Dict(vec![
            ("length", B::Int(100)),
            ("name", B::Str(b"test")),
            ("piece length", B::Int(16384)),
            ("pieces", B::Str(&PIECES)),
        ])
    }

    fn with_private<'a>(value: B<'a>) -> B<'a> {
        B::Dict(vec![
            ("length", B::Int(100)),
            ("name", B::Str(b"test")),
            ("piece length", B::Int(16384)),
            ("pieces", B::Str(&PIECES)),
            ("private", value),
        ])
    }

    fn file<'a>(length: i128, path: B<'a>) -> B<'a> {
        B::Dict(vec![("length", B::Int(length)), ("path", path)])
    }

    fn strings<'a>(items: &[&'a str]) -> B<'a> {
        B::List(items.iter().map(|item| B::Str(item.as_bytes())).collect())
    }

    #[derive(Default)]
    struct TorrentCase {
        bytes: Vec<u8>,
        hash: Option<&'static str>,
        name: Option<&'static str>,
        private: Option<bool>,
        spans: Option<Vec<(&'static str, u64, u64)>>,
        trackers: Option<Vec<Tracker>>,
        seeds: Option<Vec<WebSeed>>,
    }

    fn case(bytes: Vec<u8>) -> TorrentCase {
        TorrentCase {
            bytes,
            ..TorrentCase::default()
        }
    }

    #[test]
    fn s_torrent_file_table() {
        #[rustfmt::skip]
        let cases: &[TorrentCase] = &[
            TorrentCase { hash: Some("1135dccb9cb60516eadae61ea752a47f4c5fbde2"), name: Some("test"), spans: Some(vec![("test", 100, 0)]), ..case(torrent(standard_info(), vec![])) },
            TorrentCase { hash: Some("2a1e646a1cf1a8724190dc681d245050f54fcdaf"), ..case(torrent(B::Dict(vec![("name", B::Str(b"test")), ("length", B::Int(100)), ("pieces", B::Str(&PIECES)), ("piece length", B::Int(16384))]), vec![])) },
            TorrentCase { hash: Some("85fa8a6fb75fe1d0e53b440fadf68a6ebfef5bc0"), ..case(torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES)), ("x-custom", B::Str(b"hello"))]), vec![])) },
            TorrentCase { hash: Some("7b12bf987eb05dfd2c34a3329125e3041341ac11"), spans: Some(vec![("test/a.mp4", 100, 0)]), ..case(torrent(B::Dict(vec![("file tree", B::Dict(vec![])), ("files", B::List(vec![file(100, strings(&["a.mp4"]))])), ("meta version", B::Int(2)), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("d7cacd681320c29c2989d77c1f51f477327c4656"), spans: Some(vec![("test/utf8.mp4", 10, 0)]), ..case(torrent(B::Dict(vec![("files", B::List(vec![B::Dict(vec![("length", B::Int(10)), ("path", strings(&["plain.mp4"])), ("path.utf-8", strings(&["utf8.mp4"]))])])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("71c669605f667feac971121cc4ee8d035dab5d65"), spans: Some(vec![("test", 10, 0)]), ..case(torrent(B::Dict(vec![("files", B::List(vec![B::Dict(vec![("length", B::Int(10)), ("path", strings(&["plain.mp4"])), ("path.utf-8", strings(&[]))])])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("a9e8b8ce3bf83b8a0b0fce01ca6503b6322bfa6d"), name: Some("utftest"), spans: Some(vec![("utftest", 100, 0)]), ..case(torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"test")), ("name.utf-8", B::Str(b"utftest")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("0f35b0f56fdf9894320ffaa89cd4332837f36307"), private: Some(true), ..case(torrent(with_private(B::Int(1)), vec![])) },
            TorrentCase { hash: Some("b22ccc934b7c9fea7f33f07678c0efa39254a554"), spans: Some(vec![("root/empty.mp4", 0, 0), ("root/.pad/16384", 16384, 0), ("root/movie.mp4", 5, 16384)]), ..case(torrent(B::Dict(vec![("files", B::List(vec![file(0, strings(&["empty.mp4"])), file(16384, strings(&[".pad", "16384"])), file(5, strings(&["movie.mp4"]))])), ("name", B::Str(b"root")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("22c3dc870174b21b6a1fa693eab37ed315cdebf5"), spans: Some(vec![("root/plain.mp4", 10, 0)]), ..case(torrent(B::Dict(vec![("files", B::List(vec![file(10, B::Str(b"plain.mp4"))])), ("name", B::Str(b"root")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("c1c37aeb96cb8a54eb333e578579547b68aa8edb"), spans: Some(vec![("test/a.mp4", 10, 0)]), ..case(torrent(B::Dict(vec![("length", B::Int(999)), ("files", B::List(vec![file(10, strings(&["a.mp4"]))])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { trackers: Some(vec![tracker("http://top.example/a")]), ..case(torrent(standard_info(), vec![("announce", B::Str(b"http://top.example/a"))])) },
            TorrentCase { trackers: Some(vec![tracker("http://t1.example/a"), tracker("udp://t2.example:80")]), ..case(torrent(standard_info(), vec![("announce", B::Str(b"http://top.example/a")), ("announce-list", B::List(vec![B::List(vec![B::Str(b"http://t1.example/a"), B::Str(b"http://t1.example/a")]), B::List(vec![B::Str(b"udp://t2.example:80")])]))])) },
            TorrentCase { trackers: Some(vec![tracker("http://top.example/a")]), ..case(torrent(standard_info(), vec![("announce", B::Str(b"http://top.example/a")), ("announce-list", B::List(vec![]))])) },
            TorrentCase { trackers: Some(vec![]), ..case(torrent(standard_info(), vec![("announce", B::Str(b"http://top.example/a")), ("announce-list", B::List(vec![B::List(vec![]), B::List(vec![])]))])) },
            TorrentCase { seeds: Some(vec![seed("https://a.example/f")]), ..case(torrent(standard_info(), vec![("url-list", B::Str(b"https://a.example/f"))])) },
            TorrentCase { seeds: Some(vec![]), ..case(torrent(standard_info(), vec![("url-list", B::Str(b""))])) },
            TorrentCase { seeds: Some(vec![seed("https://a.example/f"), seed("https://b.example/g")]), ..case(torrent(standard_info(), vec![("url-list", B::List(vec![B::Str(b"https://a.example/f"), B::Str(b"https://a.example/f"), B::Str(b"https://b.example/g")]))])) },
            TorrentCase { private: Some(false), ..case(torrent(with_private(B::Int(0)), vec![])) },
            TorrentCase { private: Some(true), ..case(torrent(with_private(B::Int(2)), vec![])) },
            TorrentCase { private: Some(true), ..case(torrent(with_private(B::Int(-1)), vec![])) },
            TorrentCase { private: Some(true), ..case(torrent(with_private(B::Str(b"0")), vec![])) },
            TorrentCase { name: Some("utftest"), spans: Some(vec![("utftest", 100, 0)]), ..case(torrent(B::Dict(vec![("length", B::Int(100)), ("name.utf-8", B::Str(b"utftest")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { spans: Some(vec![("a/b.mp4", 100, 0)]), ..case(torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"a/b.mp4")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("5194ec1af9375eba3b63fbbbfb184f0b7295f881"), name: Some("test"), ..case(torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"first")), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { hash: Some("17b2f1dc0b45a4e663e14a105c4b977719fe1890"), name: Some("test"), ..case(torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"test")), ("name.utf-8", B::Int(0)), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
            TorrentCase { spans: Some(vec![("root/abs.mp4", 10, 0)]), ..case(torrent(B::Dict(vec![("files", B::List(vec![file(10, strings(&["/abs.mp4"]))])), ("name", B::Str(b"root")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![])) },
        ];
        for (index, case) in cases.iter().enumerate() {
            let meta = parse_torrent_file(&case.bytes).unwrap();
            if let Some(hash) = case.hash {
                assert_eq!(meta.hash.to_string(), hash, "row {}", index + 1);
            }
            if let Some(name) = case.name {
                assert_eq!(meta.name, name, "row {}", index + 1);
            }
            if let Some(private) = case.private {
                assert_eq!(meta.private, private, "row {}", index + 1);
            }
            if let Some(expected) = &case.spans {
                assert_eq!(&spans(&meta.layout), expected, "row {}", index + 1);
            }
            if let Some(trackers) = &case.trackers {
                assert_eq!(&meta.trackers, trackers, "row {}", index + 1);
            }
            if let Some(seeds) = &case.seeds {
                assert_eq!(&meta.web_seeds, seeds, "row {}", index + 1);
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FileError {
        Bencode,
        Missing,
        Layout,
        Name,
        TrackerList,
    }

    fn file_error(result: Result<MetaInfo, TorrentFileError>) -> FileError {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(TorrentFileError::InvalidBencode) => FileError::Bencode,
            Err(TorrentFileError::MissingInfo) => FileError::Missing,
            Err(TorrentFileError::InvalidLayout) => FileError::Layout,
            Err(TorrentFileError::InvalidName) => FileError::Name,
            Err(TorrentFileError::InvalidTrackerList) => FileError::TrackerList,
        }
    }

    #[test]
    fn s_torrent_file_errors() {
        #[rustfmt::skip]
        let rows: &[(Vec<u8>, FileError)] = &[
            (b"not bencode".to_vec(), FileError::Bencode),
            (b"i1e".to_vec(), FileError::Bencode),
            (b"d4:name4:teste".to_vec(), FileError::Missing),
            (b"d4:info4:teste".to_vec(), FileError::Missing),
            (b"d1:x18446744073709551617:ae".to_vec(), FileError::Bencode),
            (torrent(B::Dict(vec![("length", B::Int(100)), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("file tree", B::Dict(vec![])), ("meta version", B::Int(2)), ("name", B::Str(b"test")), ("piece length", B::Int(16384))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"test")), ("piece length", B::Int(0)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"test")), ("piece length", B::Int(-4)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("files", B::List(vec![])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("length", B::Int(-5)), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("length", B::Int(18446744073709551616)), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("files", B::List(vec![file(1 << 63, strings(&["a"])), file(1 << 63, strings(&["b"]))])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("files", B::List(vec![file(10, strings(&["..", "evil.mp4"]))])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"../evil.mp4")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("files", B::List(vec![file(10, strings(&["a\0b.mp4"]))])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Name),
            (torrent(B::Dict(vec![("length", B::Int(100)), ("name", B::Str(b"test")), ("name.utf-8", B::Str(b"")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Name),
            (torrent(standard_info(), vec![("announce-list", B::List(vec![B::Str(b"http://t1.example/a")]))]), FileError::TrackerList),
            (torrent(B::Dict(vec![("files", B::List(vec![B::Dict(vec![("path", strings(&["a.mp4"]))])])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
            (torrent(B::Dict(vec![("files", B::List(vec![B::Dict(vec![("length", B::Int(10))])])), ("name", B::Str(b"test")), ("piece length", B::Int(16384)), ("pieces", B::Str(&PIECES))]), vec![]), FileError::Layout),
        ];
        for (index, (bytes, expected)) in rows.iter().enumerate() {
            assert_eq!(
                file_error(parse_torrent_file(bytes)),
                *expected,
                "row E{}",
                index + 1
            );
        }
        let nested = |depth: usize| {
            let mut value = B::Int(0);
            for _ in 0..depth {
                value = B::List(vec![value]);
            }
            torrent(standard_info(), vec![("x", value)])
        };
        assert!(parse_torrent_file(&nested(99)).is_ok());
        assert!(matches!(
            parse_torrent_file(&nested(100)),
            Err(TorrentFileError::InvalidBencode)
        ));
        let zero = torrent(
            B::Dict(vec![
                ("length", B::Int(0)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![],
        );
        let meta = parse_torrent_file(&zero).unwrap();
        assert_eq!(spans(&meta.layout), vec![("test", 0, 0)]);
        assert!(matches!(
            meta.layout.choose(&FileChoice::LargestVideo),
            Err(ChooseError::NoVideo)
        ));
        let odd = torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&[0xab; 25])),
            ]),
            vec![],
        );
        assert!(parse_torrent_file(&odd).is_ok());
    }
}
