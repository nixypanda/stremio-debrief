use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use data_encoding::BASE32_NOPAD;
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
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for InfoHash {
    type Err = InvalidInfoHash;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        if bytes.len() == 40 {
            let mut hash = Vec::with_capacity(20);
            for pair in bytes.as_chunks::<2>().0 {
                let high = hex_value(pair[0]).ok_or(InvalidInfoHash)?;
                let low = hex_value(pair[1]).ok_or(InvalidInfoHash)?;
                hash.push(high << 4 | low);
            }
            let hash: [u8; 20] = hash.try_into().map_err(|_| InvalidInfoHash)?;
            Ok(Self(hash))
        } else if bytes.len() == 32 {
            let upper = s.to_ascii_uppercase();
            let decoded = BASE32_NOPAD
                .decode(upper.as_bytes())
                .map_err(|_| InvalidInfoHash)?;
            let hash: [u8; 20] = decoded.try_into().map_err(|_| InvalidInfoHash)?;
            Ok(Self(hash))
        } else {
            Err(InvalidInfoHash)
        }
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

fn sha1_bytes(bytes: &[u8]) -> [u8; 20] {
    let digest = Sha1::digest(bytes);
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&digest);
    hash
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
        for tracker in &other.trackers {
            if !self.trackers.contains(tracker) {
                self.trackers.push(tracker.clone());
            }
        }
        for web_seed in &other.web_seeds {
            if !self.web_seeds.contains(web_seed) {
                self.web_seeds.push(web_seed.clone());
            }
        }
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
            len,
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

fn is_video(path: &Path) -> bool {
    let Some(name) = file_name(path) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let Some((_, extension)) = lower.rsplit_once('.') else {
        return false;
    };
    matches!(
        extension,
        "mkv" | "mp4" | "m4v" | "avi" | "webm" | "mov" | "ts" | "m2ts"
    )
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
    pub len: ByteLen,
    pub media: MediaType,
    pub pieces: FilePieces,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MediaType(&'static str);

impl MediaType {
    pub fn from_path(path: &Path) -> Self {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase());
        Self(match extension.as_deref() {
            Some("mkv") => "video/x-matroska",
            Some("mp4") => "video/mp4",
            Some("m4v") => "video/x-m4v",
            Some("avi") => "video/x-msvideo",
            Some("webm") => "video/webm",
            Some("mov") => "video/quicktime",
            Some("ts") => "video/mp2t",
            Some("m2ts") => "video/mp2t",
            Some("vtt") => "text/vtt",
            Some("jpg") => "image/jpeg",
            Some("jpeg") => "image/jpeg",
            Some("png") => "image/png",
            Some("mp3") => "audio/mpeg",
            Some("zip") => "application/zip",
            _ => "application/octet-stream",
        })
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
    let mut unique: Vec<String> = Vec::new();
    for bytes in raw {
        let value = text(bytes);
        if !unique.contains(&value) {
            unique.push(value);
        }
    }
    Ok(unique
        .iter()
        .filter_map(|value| Tracker::parse(value))
        .collect())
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
    let mut unique: Vec<String> = Vec::new();
    for bytes in raw {
        let value = text(bytes);
        if !unique.contains(&value) {
            unique.push(value);
        }
    }
    unique
        .iter()
        .filter_map(|value| WebSeed::parse(value))
        .collect()
}

pub fn parse_torrent_file(bytes: &[u8]) -> Result<MetaInfo, TorrentFileError> {
    let root = Decoder::new(bytes).parse(0)?;
    let top = root.as_dict().ok_or(TorrentFileError::InvalidBencode)?;
    let info_node = entry(top, b"info").ok_or(TorrentFileError::MissingInfo)?;
    let info = info_node.as_dict().ok_or(TorrentFileError::MissingInfo)?;
    let raw_info = bytes
        .get(info_node.start..info_node.end)
        .ok_or(TorrentFileError::MissingInfo)?;
    let hash = InfoHash(sha1_bytes(raw_info));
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
    let mut unique_trackers: Vec<String> = Vec::new();
    for tracker in trackers {
        if !unique_trackers.contains(&tracker) {
            unique_trackers.push(tracker);
        }
    }
    let trackers = unique_trackers
        .iter()
        .filter_map(|value| Tracker::parse(value))
        .collect();
    let mut raw_seeds = sources;
    raw_seeds.extend(seeds);
    let mut unique_seeds: Vec<String> = Vec::new();
    for seed in raw_seeds {
        if !unique_seeds.contains(&seed) {
            unique_seeds.push(seed);
        }
    }
    let web_seeds = unique_seeds
        .iter()
        .filter_map(|value| WebSeed::parse(value))
        .collect();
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
    #[error("unsafe path")]
    UnsafePath,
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

    fn file_pieces(piece_len: u64, offset: u64, len: u64) -> FilePieces {
        FilePieces {
            piece_len: NonZeroU64::new(piece_len).unwrap(),
            offset,
            len: byte_len(len),
        }
    }

    #[test]
    fn s_range_table() {
        let cases: &[(Option<&str>, u64, Option<RangeRequest>)] = &[
            (None, 100, Some(RangeRequest::Whole(range(0, 99)))),
            (Some(""), 100, Some(RangeRequest::Whole(range(0, 99)))),
            (Some(" "), 100, None),
            (
                Some("bytes=0-0"),
                100,
                Some(RangeRequest::Partial(range(0, 0))),
            ),
            (
                Some("bytes=0-"),
                100,
                Some(RangeRequest::Partial(range(0, 99))),
            ),
            (
                Some("bytes=-5"),
                100,
                Some(RangeRequest::Partial(range(95, 99))),
            ),
            (
                Some("bytes=95-200"),
                100,
                Some(RangeRequest::Partial(range(95, 99))),
            ),
            (Some("bytes=100-"), 100, None),
            (Some("bytes=-0"), 100, None),
            (Some("bytes=-"), 100, None),
            (
                Some("bytes=-101"),
                100,
                Some(RangeRequest::Partial(range(0, 99))),
            ),
            (Some("bytes=10-1"), 100, None),
            (Some("bytes=0-1,2-3"), 100, None),
            (Some("invalid"), 100, None),
            (Some("Bytes=0-1"), 100, None),
            (Some("bytes=0 -1"), 100, None),
            (Some("bytes=0-1 "), 100, None),
            (Some("bytes=0-1\n"), 100, None),
            (
                Some("bytes=00-01"),
                100,
                Some(RangeRequest::Partial(range(0, 1))),
            ),
            (
                Some("bytes=000-000"),
                100,
                Some(RangeRequest::Partial(range(0, 0))),
            ),
            (
                Some("bytes=99-99"),
                100,
                Some(RangeRequest::Partial(range(99, 99))),
            ),
            (
                Some("bytes=99-"),
                100,
                Some(RangeRequest::Partial(range(99, 99))),
            ),
            (
                Some("bytes=0-18446744073709551615"),
                100,
                Some(RangeRequest::Partial(range(0, 99))),
            ),
            (
                Some("bytes=0-9007199254740992"),
                100,
                Some(RangeRequest::Partial(range(0, 99))),
            ),
            (Some("bytes=9007199254740992-"), 100, None),
            (Some("bytes=9007199254740991-"), 100, None),
            (
                Some("bytes=-999999999999999999999999"),
                100,
                Some(RangeRequest::Partial(range(0, 99))),
            ),
            (Some("bytes=999999999999999999999999-"), 100, None),
            (
                Some("bytes=0-0"),
                1,
                Some(RangeRequest::Partial(range(0, 0))),
            ),
            (
                Some("bytes=-2"),
                1,
                Some(RangeRequest::Partial(range(0, 0))),
            ),
            (Some("bytes=1-"), 1, None),
            (Some("bytes=+0-1"), 100, None),
        ];
        for (index, (header, len, expected)) in cases.iter().enumerate() {
            let actual = RangeRequest::parse(*header, byte_len(*len));
            assert_eq!(actual.ok(), *expected, "row {}", index + 1);
        }
    }

    #[test]
    fn s_file_pieces_table() {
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
            let geometry = file_pieces(*piece_len, *offset, *len);
            let pieces = geometry.pieces_for(range(*start, *end));
            assert_eq!(pieces, *first..=*last, "row {}", index + 1);
        }
    }

    type PieceMapRow<'a> = (u64, u64, u64, &'a [bool], u64, u64, u64);

    #[test]
    fn s_piece_map_table() {
        let cases: &[(u64, u64, u64, usize, bool)] = &[
            (10, 0, 25, 2, false),
            (10, 0, 25, 3, true),
            (10, 0, 25, 8, true),
            (10, 5, 20, 3, true),
        ];
        for (index, (piece_len, offset, len, have_len, expected)) in cases.iter().enumerate() {
            let geometry = file_pieces(*piece_len, *offset, *len);
            let map = PieceMap::new(geometry, vec![true; *have_len]);
            assert_eq!(map.is_ok(), *expected, "row M{}", index + 1);
        }
        let cases: &[PieceMapRow<'_>] = &[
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
        ];
        for (index, (piece_len, offset, len, have, start, end, expected)) in
            cases.iter().enumerate()
        {
            let geometry = file_pieces(*piece_len, *offset, *len);
            let map = PieceMap::new(geometry, have.to_vec()).unwrap();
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
            let geometry = file_pieces(piece_len, offset, len);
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
            let map = PieceMap::new(geometry, have.clone()).unwrap();
            let available = map.readable_from(start, end);
            prop_assert!(available <= end - start + 1);
            prop_assert!(available <= len - start);
            let first_available = have
                .get(((offset + start) / piece_len) as usize)
                .copied()
                .unwrap_or(false);
            prop_assert_eq!(available > 0, first_available);
            let all = PieceMap::new(geometry, vec![true; covered]).unwrap();
            prop_assert_eq!(all.readable_from(start, end), end - start + 1);
        }
    }

    #[test]
    fn s_rel_path_table() {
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
        let layout = TorrentLayout::new(
            16384,
            vec![(path("a"), 10), (path("b"), 20), (path("c"), 5)],
        )
        .unwrap();
        assert_eq!(
            (0..3)
                .map(|index| {
                    let file = layout.file(FileIdx::new(index)).unwrap();
                    (file.len, file.offset)
                })
                .collect::<Vec<_>>(),
            vec![(10, 0), (20, 10), (5, 30)]
        );
        let layout =
            TorrentLayout::new(16384, vec![(path("a"), 10), (path("b"), 0), (path("c"), 5)])
                .unwrap();
        assert_eq!(
            (0..3)
                .map(|index| {
                    let file = layout.file(FileIdx::new(index)).unwrap();
                    (file.len, file.offset)
                })
                .collect::<Vec<_>>(),
            vec![(10, 0), (0, 10), (5, 10)]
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
        let layout = TorrentLayout::new(1, vec![(path("a"), 1)]).unwrap();
        assert_eq!(layout.file(FileIdx::new(0)).unwrap().offset, 0);
    }

    #[test]
    fn s_choose_table() {
        let layout = TorrentLayout::new(
            16384,
            vec![
                (path("a.txt"), 100),
                (path("b.mp4"), 200),
                (path("sample.mp4"), 500),
                (path("c.mkv"), 200),
                (path("d.MP4"), 0),
            ],
        )
        .unwrap();
        let chosen = layout.choose(&FileChoice::LargestVideo).unwrap();
        assert_eq!(chosen.idx, FileIdx::new(1));
        assert_eq!(chosen.path.as_path(), Path::new("b.mp4"));
        assert_eq!(chosen.len.get(), 200);
        assert_eq!(chosen.media.as_str(), "video/mp4");
        let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
        assert_eq!(chosen.idx, FileIdx::new(0));
        assert_eq!(chosen.media.as_str(), "application/octet-stream");
        let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(2))).unwrap();
        assert_eq!(chosen.idx, FileIdx::new(2));
        assert!(matches!(
            layout.choose(&FileChoice::Exact(FileIdx::new(4))),
            Err(ChooseError::NoVideo)
        ));
        assert!(matches!(
            layout.choose(&FileChoice::Exact(FileIdx::new(9))),
            Err(ChooseError::UnknownFile)
        ));
        let text_only = TorrentLayout::new(16384, vec![(path("x.txt"), 10)]).unwrap();
        assert!(matches!(
            text_only.choose(&FileChoice::LargestVideo),
            Err(ChooseError::NoVideo)
        ));
        let sample_only = TorrentLayout::new(16384, vec![(path("sample.mp4"), 10)]).unwrap();
        assert!(matches!(
            sample_only.choose(&FileChoice::LargestVideo),
            Err(ChooseError::NoVideo)
        ));
        let tie =
            TorrentLayout::new(16384, vec![(path("s.mp4"), 10), (path("t.mp4"), 10)]).unwrap();
        assert_eq!(
            tie.choose(&FileChoice::LargestVideo).unwrap().idx,
            FileIdx::new(0)
        );
        let case = TorrentLayout::new(
            16384,
            vec![(path("SAMPLE.MKV"), 10), (path("movie.mkv"), 5)],
        )
        .unwrap();
        assert_eq!(
            case.choose(&FileChoice::LargestVideo).unwrap().idx,
            FileIdx::new(1)
        );
        let boundaries = TorrentLayout::new(
            16384,
            vec![(path("movie_sample.mkv"), 10), (path("_sample.mkv"), 5)],
        )
        .unwrap();
        assert_eq!(
            boundaries.choose(&FileChoice::LargestVideo).unwrap().idx,
            FileIdx::new(0)
        );
        let boundaries = TorrentLayout::new(
            16384,
            vec![
                (path("movie_sample.mkv"), 10),
                (path("_sample.mkv"), 5),
                (path("x_sample_y.mkv"), 20),
            ],
        )
        .unwrap();
        assert_eq!(
            boundaries.choose(&FileChoice::LargestVideo).unwrap().idx,
            FileIdx::new(2)
        );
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
        for (name, expected) in media_cases {
            let layout = TorrentLayout::new(16384, vec![(path(name), 10)]).unwrap();
            let chosen = layout.choose(&FileChoice::Exact(FileIdx::new(0))).unwrap();
            assert_eq!(chosen.media.as_str(), *expected, "{name}");
        }
    }

    type SingleVideoRow<'a> = (&'a [(&'a str, u64)], Option<u32>);

    #[test]
    fn s_single_video_table() {
        let cases: &[SingleVideoRow<'_>] = &[
            (&[("a.mp4", 1)], Some(0)),
            (&[("a.mp4", 1), ("b.mkv", 2)], None),
            (&[("a.txt", 1)], None),
            (&[("movie.mp4", 1), ("sample.mp4", 2)], Some(0)),
            (&[("movie.mp4", 0)], Some(0)),
            (&[("x-sample-y.mp4", 1)], None),
        ];
        for (index, (files, expected)) in cases.iter().enumerate() {
            let layout = TorrentLayout::new(
                16384,
                files.iter().map(|(name, len)| (path(name), *len)).collect(),
            )
            .unwrap();
            assert_eq!(
                layout.single_video().map(|file| file.idx.get()),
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
        let mut empty = torrent_ref(&[], &[], false, "e.mkv");
        empty.merge_peers(&b);
        assert_eq!(empty.trackers, b.trackers);
        assert_eq!(empty.web_seeds, b.web_seeds);
        assert!(empty.private);
    }

    #[derive(Debug)]
    enum MagnetExpectation {
        Ok {
            hash: InfoHash,
            trackers: Vec<Tracker>,
            seeds: Vec<WebSeed>,
            hint: Option<&'static str>,
        },
        Missing,
        InvalidHash,
        BadEncoding,
    }

    #[test]
    fn s_magnet_table() {
        let h = hash(HEX);
        let other = hash("ffffffffffffffffffffffffffffffffffffffff");
        let ok = |hash: InfoHash,
                  trackers: Vec<Tracker>,
                  seeds: Vec<WebSeed>,
                  hint: Option<&'static str>| MagnetExpectation::Ok {
            hash,
            trackers,
            seeds,
            hint,
        };
        let cases: Vec<(String, MagnetExpectation)> = vec![
            (
                format!("magnet:?xt=urn:btih:{HEX}"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{}", HEX.to_ascii_uppercase()),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{BASE32}"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{}", BASE32.to_ascii_lowercase()),
                ok(h, vec![], vec![], None),
            ),
            (
                format!(
                    "magnet:?xt=urn:btih:{HEX}&tr=http%3A%2F%2Fa.example%2Fann&tr=udp%3A%2F%2Fb.example%3A80"
                ),
                ok(
                    h,
                    vec![
                        tracker("http://a.example/ann"),
                        tracker("udp://b.example:80"),
                    ],
                    vec![],
                    None,
                ),
            ),
            (
                format!(
                    "magnet:?xt=urn:btih:{HEX}&tr=http%3A%2F%2Fa.example%2Fann&tr=http%3A%2F%2Fa.example%2Fann"
                ),
                ok(h, vec![tracker("http://a.example/ann")], vec![], None),
            ),
            (
                format!(
                    "magnet:?xt=urn:btih:{HEX}&ws=https%3A%2F%2Fw.example%2Ff&ws=https%3A%2F%2Fw.example%2Ff"
                ),
                ok(h, vec![], vec![seed("https://w.example/f")], None),
            ),
            (
                format!(
                    "magnet:?xt=urn:btih:{HEX}&as=https%3A%2F%2Fs.example%2Ff&ws=https%3A%2F%2Fw.example%2Ff"
                ),
                ok(
                    h,
                    vec![],
                    vec![seed("https://s.example/f"), seed("https://w.example/f")],
                    None,
                ),
            ),
            (
                format!("stream-magnet:?xt=urn:btih:{HEX}"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("MAGNET:?xt=urn:btih:{HEX}"),
                MagnetExpectation::Missing,
            ),
            (
                format!("STREAM-MAGNET:?xt=urn:btih:{HEX}"),
                MagnetExpectation::Missing,
            ),
            (
                format!("magnet:xt=urn:btih:{HEX}"),
                MagnetExpectation::Missing,
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&dn=My%20Show%2BEP1"),
                ok(h, vec![], vec![], Some("My Show EP1")),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&dn=My+Show"),
                ok(h, vec![], vec![], Some("My Show")),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&dn=%E7%94%B5%E5%BD%B1"),
                ok(h, vec![], vec![], Some("电影")),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&ix=3"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}00"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{}", "0".repeat(32)),
                MagnetExpectation::InvalidHash,
            ),
            (
                format!(
                    "magnet:?xt=urn:btmh:1220{}",
                    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                ),
                MagnetExpectation::Missing,
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&xt=urn:btih:{}", "f".repeat(40)),
                ok(other, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{}&xt=urn:btih:{HEX}", "f".repeat(40)),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn%3Abtih%3A{HEX}"),
                MagnetExpectation::Missing,
            ),
            (
                "magnet:?xt=urn:btih:".to_string(),
                MagnetExpectation::Missing,
            ),
            ("magnet:?".to_string(), MagnetExpectation::Missing),
            ("magnet:".to_string(), MagnetExpectation::Missing),
            (
                format!("magnet:?xt=urn:btih:{HEX}#fragment"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&tr=not-a-url"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&tr=ftp%3A%2F%2Fx%2Fa"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&ws=ftp%3A%2F%2Fx%2Ff"),
                ok(h, vec![], vec![], None),
            ),
            (
                format!("magnet:?xt=urn:btih:{HEX}&tr=http%3A%2F%2Fa%2F%zz"),
                MagnetExpectation::BadEncoding,
            ),
        ];
        for (index, (uri, expected)) in cases.iter().enumerate() {
            match expected {
                MagnetExpectation::Ok {
                    hash,
                    trackers,
                    seeds,
                    hint,
                } => {
                    let actual = parse_magnet(uri).unwrap();
                    assert_eq!(actual.hash, *hash, "row MG{}", index + 1);
                    assert_eq!(actual.trackers, *trackers, "row MG{}", index + 1);
                    assert_eq!(actual.web_seeds, *seeds, "row MG{}", index + 1);
                    assert_eq!(
                        actual.filename_hint.as_deref(),
                        *hint,
                        "row MG{}",
                        index + 1
                    );
                    assert!(!actual.private, "row MG{}", index + 1);
                }
                MagnetExpectation::Missing => assert!(
                    matches!(parse_magnet(uri), Err(MagnetError::MissingInfoHash)),
                    "row MG{}",
                    index + 1
                ),
                MagnetExpectation::InvalidHash => assert!(
                    matches!(parse_magnet(uri), Err(MagnetError::InvalidInfoHash)),
                    "row MG{}",
                    index + 1
                ),
                MagnetExpectation::BadEncoding => assert!(
                    matches!(parse_magnet(uri), Err(MagnetError::InvalidPercentEncoding)),
                    "row MG{}",
                    index + 1
                ),
            }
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
    fn s_torrent_file_table() {
        struct Row {
            bytes: Vec<u8>,
            hash: &'static str,
            name: &'static str,
            private: bool,
            spans: Vec<(&'static str, u64, u64)>,
        }
        let rows = vec![
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "1135dccb9cb60516eadae61ea752a47f4c5fbde2",
                name: "test",
                private: false,
                spans: vec![("test", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("name", B::Str(b"test")),
                        ("length", B::Int(100)),
                        ("pieces", B::Str(&PIECES)),
                        ("piece length", B::Int(16384)),
                    ]),
                    vec![],
                ),
                hash: "2a1e646a1cf1a8724190dc681d245050f54fcdaf",
                name: "test",
                private: false,
                spans: vec![("test", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                        ("x-custom", B::Str(b"hello")),
                    ]),
                    vec![],
                ),
                hash: "85fa8a6fb75fe1d0e53b440fadf68a6ebfef5bc0",
                name: "test",
                private: false,
                spans: vec![("test", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("x-custom", B::Str(b"hello")),
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "cae92c7c4f6a69d4da05627cbf21c3fe0529ac51",
                name: "test",
                private: false,
                spans: vec![("test", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("file tree", B::Dict(vec![])),
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(100)),
                                ("path", B::List(vec![B::Str(b"a.mp4")])),
                            ])]),
                        ),
                        ("meta version", B::Int(2)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "7b12bf987eb05dfd2c34a3329125e3041341ac11",
                name: "test",
                private: false,
                spans: vec![("test/a.mp4", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(10)),
                                ("path", B::List(vec![B::Str(b"plain.mp4")])),
                                ("path.utf-8", B::List(vec![B::Str(b"utf8.mp4")])),
                            ])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "d7cacd681320c29c2989d77c1f51f477327c4656",
                name: "test",
                private: false,
                spans: vec![("test/utf8.mp4", 10, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(10)),
                                ("path", B::List(vec![B::Str(b"plain.mp4")])),
                                ("path.utf-8", B::List(vec![])),
                            ])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "71c669605f667feac971121cc4ee8d035dab5d65",
                name: "test",
                private: false,
                spans: vec![("test", 10, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("name.utf-8", B::Str(b"utftest")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "a9e8b8ce3bf83b8a0b0fce01ca6503b6322bfa6d",
                name: "utftest",
                private: false,
                spans: vec![("utftest", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                        ("private", B::Int(1)),
                    ]),
                    vec![],
                ),
                hash: "0f35b0f56fdf9894320ffaa89cd4332837f36307",
                name: "test",
                private: true,
                spans: vec![("test", 100, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![
                                B::Dict(vec![
                                    ("length", B::Int(0)),
                                    ("path", B::List(vec![B::Str(b"empty.mp4")])),
                                ]),
                                B::Dict(vec![
                                    ("length", B::Int(16384)),
                                    ("path", B::List(vec![B::Str(b".pad"), B::Str(b"16384")])),
                                ]),
                                B::Dict(vec![
                                    ("length", B::Int(5)),
                                    ("path", B::List(vec![B::Str(b"movie.mp4")])),
                                ]),
                            ]),
                        ),
                        ("name", B::Str(b"root")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "b22ccc934b7c9fea7f33f07678c0efa39254a554",
                name: "root",
                private: false,
                spans: vec![
                    ("root/empty.mp4", 0, 0),
                    ("root/.pad/16384", 16384, 0),
                    ("root/movie.mp4", 5, 16384),
                ],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(10)),
                                ("path", B::Str(b"plain.mp4")),
                            ])]),
                        ),
                        ("name", B::Str(b"root")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "22c3dc870174b21b6a1fa693eab37ed315cdebf5",
                name: "root",
                private: false,
                spans: vec![("root/plain.mp4", 10, 0)],
            },
            Row {
                bytes: torrent(
                    B::Dict(vec![
                        ("length", B::Int(999)),
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(10)),
                                ("path", B::List(vec![B::Str(b"a.mp4")])),
                            ])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![],
                ),
                hash: "c1c37aeb96cb8a54eb333e578579547b68aa8edb",
                name: "test",
                private: false,
                spans: vec![("test/a.mp4", 10, 0)],
            },
        ];
        for (index, row) in rows.iter().enumerate() {
            let meta = parse_torrent_file(&row.bytes).unwrap();
            assert_eq!(meta.hash.to_string(), row.hash, "row T{}", index + 1);
            assert_eq!(meta.name, row.name, "row T{}", index + 1);
            assert_eq!(meta.private, row.private, "row T{}", index + 1);
            assert_eq!(spans(&meta.layout), row.spans, "row T{}", index + 1);
        }
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![("announce", B::Str(b"http://top.example/a"))],
        ))
        .unwrap();
        assert_eq!(meta.trackers, vec![tracker("http://top.example/a")]);
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![
                ("announce", B::Str(b"http://top.example/a")),
                (
                    "announce-list",
                    B::List(vec![
                        B::List(vec![
                            B::Str(b"http://t1.example/a"),
                            B::Str(b"http://t1.example/a"),
                        ]),
                        B::List(vec![B::Str(b"udp://t2.example:80")]),
                    ]),
                ),
            ],
        ))
        .unwrap();
        assert_eq!(
            meta.trackers,
            vec![
                tracker("http://t1.example/a"),
                tracker("udp://t2.example:80")
            ]
        );
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![
                ("announce", B::Str(b"http://top.example/a")),
                ("announce-list", B::List(vec![])),
            ],
        ))
        .unwrap();
        assert_eq!(meta.trackers, vec![tracker("http://top.example/a")]);
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![
                ("announce", B::Str(b"http://top.example/a")),
                (
                    "announce-list",
                    B::List(vec![B::List(vec![]), B::List(vec![])]),
                ),
            ],
        ))
        .unwrap();
        assert!(meta.trackers.is_empty());
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![("url-list", B::Str(b"https://a.example/f"))],
        ))
        .unwrap();
        assert_eq!(meta.web_seeds, vec![seed("https://a.example/f")]);
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![("url-list", B::Str(b""))],
        ))
        .unwrap();
        assert!(meta.web_seeds.is_empty());
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![(
                "url-list",
                B::List(vec![
                    B::Str(b"https://a.example/f"),
                    B::Str(b"https://a.example/f"),
                    B::Str(b"https://b.example/g"),
                ]),
            )],
        ))
        .unwrap();
        assert_eq!(
            meta.web_seeds,
            vec![seed("https://a.example/f"), seed("https://b.example/g")]
        );
        for (value, expected) in [
            (B::Int(0), false),
            (B::Int(2), true),
            (B::Int(-1), true),
            (B::Str(b"0"), true),
        ] {
            let meta = parse_torrent_file(&torrent(
                B::Dict(vec![
                    ("length", B::Int(100)),
                    ("name", B::Str(b"test")),
                    ("piece length", B::Int(16384)),
                    ("pieces", B::Str(&PIECES)),
                    ("private", value),
                ]),
                vec![],
            ))
            .unwrap();
            assert_eq!(meta.private, expected);
        }
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name.utf-8", B::Str(b"utftest")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![],
        ))
        .unwrap();
        assert_eq!(meta.name, "utftest");
        assert_eq!(spans(&meta.layout), vec![("utftest", 100, 0)]);
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"a/b.mp4")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            vec![],
        ))
        .unwrap();
        assert_eq!(spans(&meta.layout), vec![("a/b.mp4", 100, 0)]);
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
        let base_top = || -> Vec<(&str, B<'_>)> { vec![] };
        let rows: Vec<(Vec<u8>, FileError)> = vec![
            (b"not bencode".to_vec(), FileError::Bencode),
            (b"i1e".to_vec(), FileError::Bencode),
            (b"d4:name4:teste".to_vec(), FileError::Missing),
            (b"d4:info4:teste".to_vec(), FileError::Missing),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("file tree", B::Dict(vec![])),
                        ("meta version", B::Int(2)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(0)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(-4)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("files", B::List(vec![])),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(-5)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(18446744073709551616)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![
                                B::Dict(vec![
                                    ("length", B::Int(1 << 63)),
                                    ("path", B::List(vec![B::Str(b"a")])),
                                ]),
                                B::Dict(vec![
                                    ("length", B::Int(1 << 63)),
                                    ("path", B::List(vec![B::Str(b"b")])),
                                ]),
                            ]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(10)),
                                ("path", B::List(vec![B::Str(b".."), B::Str(b"evil.mp4")])),
                            ])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"../evil.mp4")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![
                                ("length", B::Int(10)),
                                ("path", B::List(vec![B::Str(b"a\0b.mp4")])),
                            ])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Name,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("name.utf-8", B::Str(b"")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Name,
            ),
            (
                torrent(
                    B::Dict(vec![
                        ("length", B::Int(100)),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    vec![(
                        "announce-list",
                        B::List(vec![B::Str(b"http://t1.example/a")]),
                    )],
                ),
                FileError::TrackerList,
            ),
            (
                torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![(
                                "path",
                                B::List(vec![B::Str(b"a.mp4")]),
                            )])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
            (
                torrent(
                    B::Dict(vec![
                        (
                            "files",
                            B::List(vec![B::Dict(vec![("length", B::Int(10))])]),
                        ),
                        ("name", B::Str(b"test")),
                        ("piece length", B::Int(16384)),
                        ("pieces", B::Str(&PIECES)),
                    ]),
                    base_top(),
                ),
                FileError::Layout,
            ),
        ];
        for (index, (bytes, expected)) in rows.iter().enumerate() {
            assert_eq!(
                file_error(parse_torrent_file(bytes)),
                *expected,
                "row E{}",
                index + 1
            );
        }
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                (
                    "files",
                    B::List(vec![B::Dict(vec![
                        ("length", B::Int(10)),
                        ("path", B::List(vec![B::Str(b"/abs.mp4")])),
                    ])]),
                ),
                ("name", B::Str(b"root")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            base_top(),
        ))
        .unwrap();
        assert_eq!(spans(&meta.layout), vec![("root/abs.mp4", 10, 0)]);
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(0)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&PIECES)),
            ]),
            base_top(),
        ))
        .unwrap();
        assert_eq!(spans(&meta.layout), vec![("test", 0, 0)]);
        assert!(matches!(
            meta.layout.choose(&FileChoice::LargestVideo),
            Err(ChooseError::NoVideo)
        ));
        let meta = parse_torrent_file(&torrent(
            B::Dict(vec![
                ("length", B::Int(100)),
                ("name", B::Str(b"test")),
                ("piece length", B::Int(16384)),
                ("pieces", B::Str(&[0xab; 25])),
            ]),
            base_top(),
        ))
        .unwrap();
        assert_eq!(meta.name, "test");
    }
}
