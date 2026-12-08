use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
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
        todo!()
    }
}

impl FromStr for InfoHash {
    type Err = InvalidInfoHash;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        todo!()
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
        todo!()
    }

    pub fn url(&self) -> &Url {
        todo!()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WebSeed(Url);

impl WebSeed {
    pub fn parse(raw: &str) -> Option<Self> {
        todo!()
    }

    pub fn url(&self) -> &Url {
        todo!()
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
        todo!()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(PathBuf);

impl RelPath {
    pub fn parse(raw: &str) -> Result<Self, RelPathError> {
        todo!()
    }

    pub fn from_components<I, S>(components: I) -> Result<Self, RelPathError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        todo!()
    }

    pub fn as_path(&self) -> &Path {
        todo!()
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
        todo!()
    }

    pub fn file(&self, idx: FileIdx) -> Option<&FileSpan> {
        todo!()
    }

    pub fn videos(&self) -> impl Iterator<Item = &FileSpan> {
        self.files.iter().filter(|_| todo!())
    }

    pub fn choose(&self, c: &FileChoice) -> Result<ChosenFile, ChooseError> {
        todo!()
    }

    pub fn single_video(&self) -> Option<&FileSpan> {
        todo!()
    }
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
        todo!()
    }

    pub fn as_str(&self) -> &'static str {
        todo!()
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
        todo!()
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
        todo!()
    }
}

#[derive(Clone, Debug)]
pub struct PieceMap {
    geometry: FilePieces,
    have: Vec<bool>,
}

impl PieceMap {
    pub fn new(geometry: FilePieces, have: Vec<bool>) -> Result<Self, PieceMapError> {
        todo!()
    }

    pub fn readable_from(&self, start: u64, end: u64) -> u64 {
        todo!()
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

pub fn parse_torrent_file(bytes: &[u8]) -> Result<MetaInfo, TorrentFileError> {
    todo!()
}

pub fn parse_magnet(uri: &str) -> Result<TorrentRefParts, MagnetError> {
    todo!()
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
