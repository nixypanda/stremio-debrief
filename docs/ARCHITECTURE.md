# Architecture

This document describes how `stremio-debrief` is structured. Read
[CONTEXT.md](CONTEXT.md) first for what is already decided. The behaviour the
code must match is specified in [PARITY.md](PARITY.md), the qBittorrent
backend contract in [QBITTORRENT.md](QBITTORRENT.md), and the native
backend contract in [NATIVE.md](NATIVE.md).

## 1. Principles (mandatory, in priority order)

1. **Functional core, imperative shell.** Every decision (what to evict, which
   stream to offer first, what prefetch does next, whether a request is
   admitted) is made by a **pure, synchronous function in `src/core/`**. It
   receives snapshots and the current time as arguments and returns values or
   lists of `Action`s. The shell (`service.rs`, `http.rs`, adapters) gathers
   inputs, calls the core and executes the result. The core never performs IO,
   never reads a clock and never spawns tasks.
2. **Parse, don't validate.** Untrusted input (config, HTTP paths and headers,
   addon JSON, qBittorrent JSON, SQLite rows, `.torrent` bytes) is converted
   into core types **once, at the boundary**. Code past the boundary never
   re-checks a `String`; it receives types that cannot hold bad values. A
   function that checks something and returns `bool`/`()` is a code smell.
   Write `fn parse(x) -> Result<T, E>` instead.
3. **Make invalid states unrepresentable, pragmatically.** Use enums with data
   instead of `bool`s plus `Option`s. Use newtypes with private fields and
   checked constructors, and transitions that consume `self`. Stop when the
   types become harder to use than the bug they prevent. If an invariant can
   only be enforced by convention, prefer restructuring over explaining it.
4. **Cohesion over granularity.** One module per concept, not per type. Keep a
   type next to the functions that use it.
5. **Code speaks; comments are rationed.** The **whole codebase** (`src/`,
   `tests/`, `migrations/`, scripts, `flake.nix`) has a **quota of 10
   comments**. Every `//`, `/* */`, `///` and `//!` counts, and so do SQL `--`
   and shell or Nix `#` comments. Spend one only when the code can't say it: a
   non-obvious external constraint (a qBittorrent quirk, a Stremio protocol
   oddity) or a concurrency subtlety. Names, types and tests carry everything
   else. Each comment is recorded in the ledger in `docs/STATUS.md` (file:line +
   why). Exceeding 10 means deleting a weaker one first.
6. **Judicious tests.** A test exists only if it can catch a plausible
   regression in **behaviour**. No tests that restate the implementation, check
   constructors, getters, derives or the compiler, or cover the same rule a
   second time at another level. Prefer one table-driven test per rule family
   over many single-case tests. Use property tests only for real invariants.
   See PARITY §7.0.

### Enforced rules

- `src/core/**` passes the allowlist in `scripts/check-core.sh`. The check runs
  on whitespace-stripped source and rejects `tokio`, `reqwest`, `sqlx`,
  `sea_query`, `axum` and `rustix` in any spelling (including aliases such as
  `use tokio as t`), `std as` aliases, grouped `std::{...}` imports, and every
  std module except `collections`, `fmt`, `num`, `ops`, `path`, `str`, `sync`,
  `cmp`, `convert`, `error`, `hash`, `iter`, `borrow` and `time::Duration`.
  `std::time::Instant`, `std::time::SystemTime`, `std::net`, and the IO methods
  of `std::path::Path` (`canonicalize`, `metadata`, `exists`, `read_dir`,
  `read_link`, `symlink_metadata`, `try_exists`, `is_file`, `is_dir`) are
  rejected too. The core never reads a clock and never touches the filesystem.
- No `unwrap()`/`expect()` outside tests and `main.rs` startup. Where an
  invariant proven by construction makes it unreachable, use `expect("<reason>")`.
  The message is the explanation, so it costs no comment.
- `scripts/check.sh` counts comments with a fail-closed grep (over-counting is
  acceptable, under-counting is not) and fails above 10.
- Constructors of invariant-carrying types are the only way to build them:
  private fields, no `pub` tuple fields, and `serde` via `#[serde(try_from = ...)]`.
- No `async-trait` crate. Traits that need async use
  `fn x(&self) -> impl Future<Output = T> + Send`.
- `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` must
  pass.

## 2. Layout

```
stremio-debrief/
├─ Cargo.toml            # [lib] doctest = false ; [[test]] name = "it", path = "tests/it/main.rs"
├─ flake.nix             # package, NixOS module, devShell (rust, sqlite, qbittorrent-nox, nodejs_24)
├─ migrations/           # sqlx::migrate!  0001_init.sql …
├─ templates/            # askama: dashboard.html, guide.html
├─ assets/               # logo, icon, css (copied from the Node repo)
├─ scripts/check-core.sh
├─ src/
│  ├─ main.rs            # parse CLI/env → load Config → build store/backend/addons → Debrief::start → serve
│  ├─ lib.rs             # pub mod declarations only
│  ├─ core/
│  │  ├─ mod.rs          # Timestamp, Duration helpers, re-exports
│  │  ├─ torrent.rs      # torrent identity, layout, pieces, ranges, .torrent/magnet parsing
│  │  ├─ stremio.rs      # content ids, addons, stream candidates, offers, signed play links
│  │  ├─ cache.rs        # persisted cache model, admission, eviction, maintenance, startup actions
│  │  └─ prefetch.rs     # playback cursor, episode ordering, prefetch state machine
│  ├─ config.rs          # RawConfig (serde) → Config
│  ├─ backend/
│  │  ├─ mod.rs          # DownloadBackend trait + shared types + AnyBackend
│  │  ├─ qbittorrent.rs  # QbitBackend
│  │  └─ native.rs       # NativeBackend (librqbit)
│  ├─ addons.rs          # HTTP: manifests, /stream, /meta, .torrent download; DTO → core parse
│  ├─ store.rs           # SQLite: TorrentEntry & PlaybackCursor persistence
│  ├─ service/
│  │  ├─ mod.rs          # Debrief<B>: live state, serialized mutations, executes core actions
│  │  ├─ streaming.rs    # playback path: ensure, piece waits, chunk delivery
│  │  └─ maintenance.rs  # maintenance loop, eviction, idle release
│  ├─ ui.rs              # askama dashboard and guide rendering
│  └─ http.rs            # axum router, DTOs, range responses, dashboard
└─ tests/it/
   ├─ main.rs            # mod support; mod streams; mod playback; mod admin; mod prefetch; mod cache; mod parity;
   ├─ support/           # FakeBackend, MockAddon, WebSeed, TorrentBuilder, TestServer, Qbit/Node process harness
   └─ *.rs
```

Size: about 10.6k lines of Rust excluding tests.

## 3. Dependencies

| Crate | Use | Notes |
|---|---|---|
| `tokio` (rt-multi-thread, macros, fs, time, sync, signal, net, io-util) | runtime | shell only |
| `axum` | HTTP server | shell only |
| `http-body` 1 | `PlayStream` implements `Body` for the streaming response | shell only; already in axum's graph (CONTEXT decision 17) |
| `reqwest` (rustls, json, multipart, cookies, stream, gzip) | addons and qBittorrent | shell only |
| `librqbit` 9.1.0 (`rust-tls`) | native backend (`backend/native.rs`) | shell only; SHA-1 via `aws-lc-rs`, not the `ring` crate |
| `librqbit-core` 9.1.0 | `Id20` for `TorrentIdOrHash::Hash` | not re-exported by `librqbit`; the trait exposes `tokio::io::AsyncRead` via `BackendStream` (§5.2) |
| `sqlx` 0.9.x (`runtime-tokio`, `sqlite-unbundled`, `migrate`, `macros`) | SQLite executor and migrations | `default-features = false` |
| `sea-query` 1.x (`backend-sqlite`, `derive`, `thread-safe`) | query building | `default-features = false` |
| `sea-query-sqlx` 0.9.x (`sqlx-sqlite`, `runtime-tokio`) | bridge | **not** `sea-query-binder` |
| `serde`, `serde_json` | DTOs, config | core may derive `Serialize` for snapshots but parses through `try_from` |
| `url` | URLs | core OK |
| `thiserror` | error enums | core OK |
| `tracing`, `tracing-subscriber` (env-filter) | logging: `RUST_LOG`, default `info` | |
| `askama` | dashboard templates | |
| `hmac`, `sha2`, `sha1`, `subtle`, `base64`, `data-encoding` | play-link signing, info hashes, base32 | pure, core OK |
| `rustix` (fs) | `statvfs` for free space | shell only |
| `clap` (derive) | CLI | `main.rs` only |
| dev: `tempfile`, `proptest` | tests | |

There is **no bencode crate**. `core/torrent.rs` contains a small lenient
bencode reader that accepts unsorted dictionary keys and exposes the raw
`info` byte span (the info hash is SHA-1 of those bytes, never a re-encoding).
See CONTEXT decision 16.

The flake links the nixpkgs `aws-lc` as a system library for `aws-lc-sys`
(both the devShell and the package), so the bundled AWS-LC C sources are not
compiled.


Do not add a crate outside this table without recording why in the PR
description and in `docs/CONTEXT.md`.

## 4. Functional core (`src/core/`)

The types below are the contract. Names may be refined. The invariants, and
where they are enforced, may not be weakened.

### 4.1 `core/mod.rs`

```rust
pub struct Timestamp(i64);          // unix milliseconds; persisted as INTEGER
impl Timestamp { pub fn plus(self, d: Duration) -> Self; pub fn since(self, earlier: Self) -> Duration; }
pub const IDLE_GRACE: Duration = 60 s;   // eviction "recently used" window; fixed (Node prefetch.mjs)
pub const PREFETCH_RETRY: Duration = 60 s;
```

The metadata timeout is **not** a constant: it is `metadataTimeoutMs` (default
90 s) from config, used by the shell while waiting for metadata. Idle park and
direct-view expiry use `idleReleaseMs` (default 60 s), passed to `maintain` as
`idle_release`. The 60 s eviction grace above stays fixed and is unaffected by
config. The shell passes `now: Timestamp` into every core function that needs
time.

### 4.2 `core/torrent.rs` — torrents, files, bytes

```rust
pub struct InfoHash([u8; 20]);
// FromStr accepts 40 hex chars (any case) or 32 base32 chars; Display is lowercase hex.
// serde: try_from String / into String.

pub struct FileIdx(u32);
impl FileIdx { pub fn new(v: u32) -> Self; pub fn get(self) -> u32; }
pub struct FileKey { pub hash: InfoHash, pub idx: FileIdx }

pub struct Tracker(Url);            // scheme ∈ {http, https, udp, ws, wss}
pub struct WebSeed(Url);            // http/https
impl Tracker { pub fn parse(raw: &str) -> Option<Self>; pub fn url(&self) -> &Url; }
impl WebSeed { pub fn parse(raw: &str) -> Option<Self>; pub fn url(&self) -> &Url; }

pub enum FileChoice { Exact(FileIdx), LargestVideo }

/// Everything needed to (re)add a torrent and pick a file. Comes from a stream
/// candidate or a decoded play link.
pub struct TorrentRef {
    pub hash: InfoHash,
    pub choice: FileChoice,
    pub trackers: Vec<Tracker>,     // deduplicated, order kept
    pub web_seeds: Vec<WebSeed>,
    pub private: bool,
    pub filename_hint: Option<String>,
}
impl TorrentRef { pub fn merge_peers(&mut self, other: &TorrentRef); } // union of trackers and web seeds, private OR private

/// Relative path inside a torrent: non-empty components, no `..`, no root, no NUL.
pub struct RelPath(PathBuf);
impl RelPath {
    pub fn parse(raw: &str) -> Result<Self, RelPathError>;          // '/'-separated
    pub fn from_components<I, S>(components: I) -> Result<Self, RelPathError>
    where I: IntoIterator<Item = S>, S: AsRef<str>;
    pub fn as_path(&self) -> &Path;
}

pub struct ByteLen(NonZeroU64);     // length of a playable file (0-byte files are rejected at parse time)
impl ByteLen { pub fn new(v: u64) -> Option<Self>; pub fn get(self) -> u64; }

pub struct TorrentLayout {          // from backend metadata or a parsed .torrent
    piece_len: NonZeroU64,
    files: Vec<FileSpan>,           // in torrent order; offsets are cumulative (computed, not trusted)
}
pub struct FileSpan { pub idx: FileIdx, pub path: RelPath, pub len: u64, pub offset: u64 }
impl TorrentLayout {
    pub fn new(piece_len: u64, files: Vec<(RelPath, u64)>) -> Result<Self, LayoutError>;
    pub fn file(&self, idx: FileIdx) -> Option<&FileSpan>;
    pub fn videos(&self) -> impl Iterator<Item = &FileSpan>;  // video extension AND not /\bsample\b/i
    pub fn choose(&self, c: &FileChoice) -> Result<ChosenFile, ChooseError>; // LargestVideo = largest of videos()
    pub fn single_video(&self) -> Option<&FileSpan>;          // prefetch rule: exactly one video
}
pub struct ChosenFile { pub idx: FileIdx, pub path: RelPath, pub media: MediaType, pub pieces: FilePieces }
impl ChosenFile { pub fn len(&self) -> ByteLen; }  // the length lives in `pieces`

pub struct MediaType(&'static str); // the one extension table (PARITY §3.4): mkv, mp4, m4v, avi, webm, mov, ts, m2ts, vtt, jpg, jpeg, png, mp3, zip (+ octet-stream)
impl MediaType { pub fn from_path(path: &Path) -> Self; pub fn as_str(&self) -> &'static str; }

/// A satisfiable range of a specific file. Only constructible by `parse`.
pub struct ByteRange { start: u64, end: u64 }   // inclusive, start ≤ end < len
impl ByteRange { pub fn start(&self) -> u64; pub fn end(&self) -> u64; }
pub enum RangeRequest { Whole(ByteRange), Partial(ByteRange) }  // → 200 vs 206
impl RangeRequest { pub fn parse(header: Option<&str>, len: ByteLen) -> Result<Self, Unsatisfiable>; }

/// The piece geometry of one file.
pub struct FilePieces { piece_len: NonZeroU64, offset: u64, len: ByteLen }
impl FilePieces { pub fn len(&self) -> ByteLen; pub fn pieces_for(&self, r: ByteRange) -> RangeInclusive<u32>; }

pub struct PieceMap { geometry: FilePieces, have: Vec<bool> /* whole torrent */ }
impl PieceMap {
    pub fn new(geometry: FilePieces, have: Vec<bool>) -> Result<Self, PieceMapError>; // length must cover the file's pieces
    pub fn readable_from(&self, start: u64, end: u64) -> u64; // contiguous bytes available from `start` (0 = must wait)
}
pub enum Availability { Complete, Pieces(PieceMap), Opaque { done: bool } }

pub struct MetaInfo { pub hash: InfoHash, pub layout: TorrentLayout, pub trackers: Vec<Tracker>,
                      pub web_seeds: Vec<WebSeed>, pub private: bool, pub name: String }
pub fn parse_torrent_file(bytes: &[u8]) -> Result<MetaInfo, TorrentFileError>;  // ≤ 16 MiB enforced by the shell
pub fn parse_magnet(uri: &str) -> Result<TorrentRefParts, MagnetError>;        // xt=urn:btih, tr=, ws=

pub enum RelPathError { Empty, Unsafe }
pub enum LayoutError { InvalidPieceLength, Empty, TooLarge }
pub enum ChooseError { NoVideo, UnknownFile }
```

**Info hash.** It is SHA-1 of the **raw `info` bytes as they appear in the
file**, taken from the lenient bencode reader's span. Never decode and
re-encode the dictionary.

**Paths.** `RelPath` is the only representation of a path inside a torrent.
`parse` splits on `/`; `from_components` takes already-split components. Both
drop empty and `.` components, reject any `..` or NUL, and reject a result with
no components, so an "unsafe path" cannot be represented. Duplicate paths are
allowed (two file indices may share one). `PathBuf` IO methods are not
available in the core (check-core rejects them).

**Media and samples.** `MediaType` is the single extension table. A video is a
file whose extension is in the table and whose name does not match
`\bsample\b` with ASCII word boundaries (JS semantics). `choose` returns
`ChooseError::NoVideo` for no video and for an explicitly requested
zero-length file, `UnknownFile` for an index that is not in the layout.
`TorrentLayout::new` computes cumulative offsets; an overflow is
`LayoutError::TooLarge`, no files is `Empty`.

**`PieceMap`** stores `have` as `Vec<bool>` (one flag per whole-torrent piece),
not a bit-vector crate.

**Parsing `.torrent` files** uses the in-module lenient bencode reader: it
accepts unsorted dictionary keys and exposes the raw `info` span. A
non-list `announce-list` tier is `TorrentFileError::InvalidTrackerList`, an
empty `name` is `InvalidName`, and invalid tracker or web-seed URLs are
skipped. The 16 MiB cap is enforced by the shell.

**Magnet parsing** accepts only the case-sensitive prefixes `magnet:` and
`stream-magnet:` (Node parity), reads `xt=urn:btih:...`, repeated `tr=` and
`ws=`, skips invalid tracker/web-seed URLs, and fails on a malformed percent
escape (`MagnetError::InvalidPercentEncoding`).

Unit tests: hex and base32 round trips; `RangeRequest::parse` table (see
PARITY §3.4); `pieces_for` at piece boundaries; `readable_from` with holes;
`RelPath` rejecting `..`, absolute paths and empty paths; `choose` (largest
video, sample exclusion, explicit index, missing index, zero-length file);
`.torrent` parsing including the info-hash calculation against a fixture built
by `tests/it/support`.

### 4.3 `core/stremio.rs` — Stremio-facing concepts

```rust
pub const CACHE_NAME: &str = "Stremio Debrief";
pub const CACHED_LABEL: &str = "Cached";
pub const CACHED_MARK: &str = "✓";
pub const DOWNLOAD_MARK: &str = "↓";
pub const CACHE_BINGE_PREFIX: &str = "debrief-";

pub struct StremioType(String);                  // non-empty, no control characters; "movie", "series", "anime", "TV", …
impl StremioType {
    pub fn parse(raw: &str) -> Option<Self>;
    pub fn as_str(&self) -> &str;
    pub fn is_episodic(&self) -> bool;            // series | anime
}

pub struct ImdbId(String);                       // ^tt\d+$
impl ImdbId { pub fn parse(raw: &str) -> Option<Self>; pub fn as_str(&self) -> &str; }
pub struct Episode { pub series: ImdbId, pub season: u32, pub number: u32 }
pub enum ContentId { Movie(ImdbId), Episode(Episode), Other(String) }
// FromStr: "tt123" → Movie, "tt123:1:4" → Episode, anything else → Other (prefetch disabled).
// Display reproduces the original string exactly.

pub struct ContentRef { pub kind: StremioType, pub id: ContentId }

pub struct SourceId(String);
impl SourceId { pub fn new(raw: impl Into<String>) -> Self; pub fn as_str(&self) -> &str; }
pub struct SourceLabel { pub id: SourceId, pub name: String }   // name = the display name

pub struct ManifestUrl(Url);                     // http(s), path ends with /manifest.json
impl ManifestUrl { pub fn parse(raw: &str) -> Result<Self, AddonUrlError>; pub fn as_url(&self) -> &Url; }
pub enum AddonFlavor { Torrentio { stripped: Vec<String> }, Generic }
pub struct StreamAddonUrl {
    pub url: ManifestUrl,
    pub flavor: AddonFlavor,
    pub manifest: AddonManifest,                 // the configured inline `manifest`, or the default below
}
impl StreamAddonUrl {
    /// Parses a configured URL. For torrentio hosts, removes debrid keys and
    /// `debridoptions` from the config path segment and records what was removed.
    pub fn parse(raw: &str) -> Result<Self, AddonUrlError>;
}

pub struct AddonManifest { pub id: Option<String>, pub name: String, pub stream: Vec<ResourceScope>, pub meta: Vec<ResourceScope>, pub types: Vec<StremioType>, pub id_prefixes: Option<Vec<String>> }
pub struct ResourceScope { pub types: Option<Vec<StremioType>>, pub id_prefixes: Option<Vec<String>> }
impl AddonManifest { pub fn serves_streams(&self, c: &ContentRef) -> bool; pub fn serves_meta(&self, kind: &StremioType, id: &str) -> bool; }
```

**Content ids.** A numeric segment must be canonical decimal (no leading zero,
no overflow); otherwise the whole id is `ContentId::Other` (PARITY
S-CLASSIFY). `Other` disables prefetch but still round-trips through
`Display`.

**Manifests are never fetched.** A configured source uses its inline
`manifest` object, or the default
`{ name: <entry name or "Torrent">, stream: [ResourceScope { types:
["movie","series","anime","other"], id_prefixes: None }], meta: [], types:
["movie","series","anime","other"] }` (no `id`, no `idPrefixes`) when none was
given. In a manifest, **string-form resources** (`"stream"`, `"meta"`) inherit
the manifest's top-level `types` and `idPrefixes` (Node `addons.mjs`);
object-form resources keep their own. `serves_streams`/`serves_meta`,
`sources.json` and the `/manifest.json` type union all read this manifest. A
source serves `meta` only if its manifest declares a `meta` resource.
`SourceId = manifest.id || the source's display name` (PARITY §2.1). At config
parse, sources are de-duplicated by URL; an entry is dropped if its manifest id
is `local.stremio.cache`, `stremio.debrief` or its URL points back at this server (same port, path
under `/<token>/`), and only URLs ending in `/manifest.json` are accepted. The
`metadataSource` is the synthetic manifest
`{ name: "Metadata", meta: [ResourceScope { types: ["series","anime"],
id_prefixes: None }], types: ["series","anime"] }`, considered first for meta.

**Torrentio URLs.** The flavor applies only when the host is exactly
`torrentio.strem.fun`. The `|`-separated config segment is percent-decoded
first (`%7C` is a separator), then every `key=value` option whose key
(case-insensitive) is one of the debrid keys from CONTEXT decision 6
(`realdebrid`, `alldebrid`, `premiumize`, `debridlink`, `easydebrid`,
`offcloud`, `putio`, `torbox`, `debridoptions`) is removed. `stripped` records
**key names only**, never values (they are credentials). If nothing is left,
the segment is removed. Other hosts are `Generic` and untouched.

```rust
/// What a raw addon stream points at. Produced by `classify` (pure).
pub enum StreamTarget {
    Torrent(TorrentRef),          // infoHash or magnet: complete without IO
    TorrentFile { url: Url, file: FileChoice, extra: StreamExtras }, // shell downloads and calls parse_torrent_file
    Unsupported,                  // plain http(s) video, debrid link, invalid fileIdx, …
}
pub fn classify(raw: &RawStreamFields) -> StreamTarget;  // RawStreamFields = already-deserialized plain fields

pub struct StreamCandidate {
    pub source: SourceId, pub torrent: TorrentRef,
    pub label: String, pub description: String,
    pub binge_group: Option<String>, pub video_hash: Option<String>, pub video_size: Option<u64>,
    pub subtitles: Option<serde_json::Value>,   // opaque pass-through
}

pub enum Freshness { Cached, Downloadable }
pub struct Offer { pub link: PlayDescriptor, pub freshness: Freshness, pub title: String, pub description: String, pub hints: OfferHints, pub subtitles: Option<serde_json::Value> }

/// Exact port of the Node ordering and merge rules (PARITY §3.2).
pub fn present(content: &ContentRef, cached: &[CachedFileView], per_source: Vec<(SourceLabel, Vec<StreamCandidate>)>) -> Vec<Offer>;

/// Signed play link, wire-compatible with the Node app (PARITY §2.3).
pub struct PlayDescriptor { pub torrent: TorrentRef, pub origin: Origin }
pub struct PlayKey(Box<[u8]>);       // the raw token bytes; Debug never prints them
impl PlayKey { pub fn new(bytes: impl Into<Box<[u8]>>) -> Self; }
impl PlayDescriptor {
    pub fn encode(&self, key: &PlayKey) -> String;                    // "<b64url(json)>.<b64url(hmac)>"
    pub fn decode(s: &str, key: &PlayKey) -> Result<Self, LinkError>; // BadSignature → 403, BadTorrent → 400
}
```

`RawStreamFields.file_idx` is `RawFileIdx { Absent, Number(i64), Invalid }`.
`classify` drops non-string entries in `sources`/`webSeeds`, returns
`Unsupported` for `Invalid` before any other branch, and turns a `Number` above
`u32::MAX` into `Unsupported`. A missing or invalid `type`/`id`
in a play link is `LinkError::BadTorrent`. Decoding accepts the standard
alphabet and padding (lenient, like Node) and compares the signature as exact
text in constant time. The URL filename helper uses the `encodeURIComponent`
character set and is shared by play-link building and `Content-Disposition`.

Unit tests: `ContentId` round trips; Torrentio stripping (each debrid key,
`debridoptions`, keys mixed with preferences, a URL without config, non-Torrentio
hosts left untouched); `classify` table (PARITY §3.3); `present` ordering,
deduplication and tracker merging; encoding and decoding a play link, including
**a fixture link produced by the Node app** (golden string).

### 4.4 `core/cache.rs` — the persisted cache model and its policies

**Model.** Persistence is per **file**. Pause and eviction apply to a whole
**torrent**. Resolving metadata is in-flight work in the shell and is never
persisted (Node parity: a job exists only after its file is selected).

```rust
pub struct ByteSize(u64);
impl ByteSize { pub fn new(bytes: u64) -> Self; pub fn get(self) -> u64; }
pub struct Origin { pub content: ContentRef, pub source: SourceId }
pub enum Intent { Playback, Prefetch { parent: Episode } }   // a prefetch always knows what it was for

pub enum FileProgress { Downloading, Complete, Failed(FileFailure) }
pub enum FileFailure { MetadataTimeout, NoDisk, Backend(String) }

pub struct CachedFile {
    pub idx: FileIdx, pub path: RelPath, pub len: ByteLen, pub media: MediaType,
    pub origin: Origin, pub intent: Intent, pub last_access: Timestamp, pub added_at: Timestamp, pub progress: FileProgress,
    pub paused_downloaded: ByteSize,    // bytes at pause time; shown while paused and not Complete
}

pub enum RunState { Active, Paused }   // user pause, whole torrent; complete files stay playable

pub struct TorrentEntry {
    hash: InfoHash,
    peers: PeerHints,                   // trackers, web seeds, private: needed to re-add after restart
    run: RunState,
    files: NonEmptyMap<FileIdx, CachedFile>, // a torrent with no files does not exist; it is deleted
}
impl TorrentEntry {
    pub fn new(hash, peers, file: CachedFile) -> Self;
    pub fn restore(hash: InfoHash, peers: PeerHints, run: RunState, files: Vec<CachedFile>) -> Option<Self>; // store; None if empty or duplicate idx
    pub fn hash(&self) -> InfoHash;
    pub fn peers(&self) -> &PeerHints;
    pub fn run(&self) -> RunState;
    pub fn files(&self) -> impl Iterator<Item = &CachedFile>;
    pub fn file(&self, idx: FileIdx) -> Option<&CachedFile>;
    pub fn pause(self) -> Self;          // infallible: the shell checks readers under its lock before calling
    pub fn resume(self) -> Self;
    pub fn upsert_file(self, f: CachedFile) -> Self;
    pub fn without_file(self, idx: FileIdx) -> Option<Self>; // None if it was the last file
    pub fn complete(&self) -> bool;                          // all files Complete
    pub fn allocated(&self) -> ByteSize;                     // Σ len (Node "allocated")
}
```

There is no `Busy` state in the core: pausing while a stream is open is
decided by the shell, which owns the reader counts and holds the mutation lock.

**Live snapshot.** The shell builds this for every decision. It is never persisted.

```rust
pub struct Live { pub readers: HashMap<InfoHash, u32>, pub pending: HashMap<InfoHash, u32>,
                  pub live_access: HashMap<InfoHash, Timestamp>,
                  pub direct_access: HashMap<InfoHash, Timestamp>,
                  pub evicting: HashSet<InfoHash> }
pub struct DiskUsage { pub free: ByteSize }               // statvfs bavail*bsize of cacheDir
pub struct CacheLimits { max_cache: ByteSize, min_free: ByteSize }
impl CacheLimits { pub fn new(max_cache: ByteSize, min_free: ByteSize) -> Result<Self, CacheLimitsError>; pub fn max_cache(&self) -> ByteSize; pub fn min_free(&self) -> ByteSize; } // max_cache > 0
pub enum Purpose { Maintenance, Playback, Prefetch }
```

`readers` counts backend and direct readers together. `live_access` records
backend reads and is the only input to the 60 s eviction grace;
`direct_access` records direct file views, and the idle-park test uses
`max(live_access, direct_access)` (Node parity).

`live_access` has a key for **every** torrent the shell considers live in the
engine: it is set when the torrent becomes live, updated on select and on
reader release, and removed when the torrent is parked or removed. A torrent
absent from it has no eviction grace and is never parked or failed.

**Decisions.**

```rust
pub struct NonEmpty<T>(Vec<T>);
impl<T> NonEmpty<T> { pub fn new(items: Vec<T>) -> Option<Self>; pub fn iter(&self) -> impl Iterator<Item = &T>; pub fn into_vec(self) -> Vec<T>; }

pub struct Protected { pub kind: StremioType, pub ids: HashSet<ContentId> }
impl Protected { pub fn empty() -> Self; pub fn from_cursor(cursor: &PlaybackCursor, window: &[ContentId]) -> Self; } // ids = {cursor episode} ∪ window

pub enum EvictionPlan { NothingNeeded, Evict(NonEmpty<InfoHash>), Insufficient { evict: Vec<InfoHash> } }
pub fn plan_eviction(entries: &[TorrentEntry], live: &Live, protect: &Protected, usage: DiskUsage,
                     limits: &CacheLimits, need: ByteSize, exclude: Option<InfoHash>,
                     purpose: Purpose, now: Timestamp) -> EvictionPlan;

pub enum AdmissionStep { Evict(InfoHash), DropFile(FileKey) }
pub struct Admission { pub steps: Vec<AdmissionStep>, pub outcome: Result<(), AdmissionError> } // 507 / noDisk
pub fn admit(entries, live, protect, usage, limits, key: FileKey, len: ByteLen,
             backend_done: bool, intent: &Intent, now) -> Admission;

pub enum Action {
    MarkComplete(FileKey), Fail(FileKey, FileFailure),
    Park(InfoHash),             // complete + idle: stop in the backend, keep the data (Node "idle release")
    Evict(InfoHash),            // remove from the backend and delete the data
    DropFile(FileKey),          // forget an incomplete prefetch, stop downloading it
    Demote(FileKey) /* Prefetch→Playback */, StopAll(InfoHash),
    Ensure(FileKey),            // (re)add to the backend and download
    WakePrefetch,
}
pub fn maintain(entries, live, backend: &[BackendFileStatus], protect, usage, limits,
                idle_release: Duration, now) -> Vec<Action>;
pub fn on_startup(entries, cursor: Option<&PlaybackCursor>) -> Vec<Action>;

pub enum DownloadStatus { Paused, Complete, Metadata, Verifying, Downloading, Error }
pub struct DownloadInputs<'a> { pub run: RunState, pub progress: &'a FileProgress, pub len: ByteLen,
    pub paused_downloaded: ByteSize, pub phase: TorrentPhase,
    pub backend: Option<&'a BackendTorrentStatus>, pub file: Option<&'a BackendFileStatus> }
pub struct DownloadView { pub status: DownloadStatus, pub downloaded: u64, pub progress: f64,
    pub peers: u32, pub speed: u64, pub error: Option<String> }
pub fn download_view(input: DownloadInputs<'_>) -> DownloadView;

pub fn promoted_intent(current: Option<&Intent>, meaningful: bool) -> Intent;
pub enum OrphanDecision { Tracked, Observe, Wait, Reclaim }
pub fn orphan_decision(tracked: bool, access: Option<Timestamp>, at: Timestamp,
                       idle: Duration) -> OrphanDecision;
```

`download_view` owns the S-DOWNLOADS precedence and byte accounting, so the
shell only gathers inputs and maps the result. `promoted_intent` is the single
Prefetch→Playback promotion rule, used by admission and by direct play.
`orphan_decision` is the eligibility rule for reclaiming backend torrents with
no store entry: an unknown age is `Observe` (start the idle clock), never an
immediate reclaim.

`admit` decides from the snapshot whether the file is already tracked (an
entry with `key` exists) or new. `steps` are in execution order: attempt-1
evictions, then prefetch drops, then attempt-2 evictions. The shell executes
them even when `outcome` is an error, because Node has already performed them
before throwing. `backend_done` is the backend's done flag for a tracked file
(Complete counts as done), so a tracked file needs no `noDisk` refusal when it
is done.

**Eviction order.** It follows Node: per complete file, a stable sort, and the
first hash wins. This is a private helper inside `cache.rs`; a torrent's
position is its earliest complete file, not its last access.

The exact rules (eligibility, ordering, the 60 s grace, speculative
reclamation, the stopping condition, the order of maintenance steps) are in
PARITY §4. Port them literally. They are the part most likely to be subtly
wrong, so cover every rule with a case in a table-driven test (one table per
function, not one test per rule). Use `proptest` to check the invariants: after
an `Evict` plan, `allocated + need ≤ max` or the result was `Insufficient`, and
a plan never contains a paused, read, pending, evicting, excluded or incomplete
torrent; it never contains a protected torrent when `purpose != Playback`; and
it never contains a recently used live torrent unless `purpose == Playback` and
the torrent is speculative.

### 4.5 `core/prefetch.rs` — next-episode prefetch

```rust
pub struct Ahead(NonZeroU8);       // 1..=3; config 0 → prefetch disabled → Option<Prefetch> = None
impl Ahead { pub fn new(value: u8) -> Option<Self>; pub fn get(self) -> u8; }
pub struct PrefetchConfig { pub ahead: Ahead }

pub struct PlaybackCursor {        // persisted (Node playback.json)
    pub kind: StremioType, pub episode: Episode,
    pub hash: InfoHash, pub source: SourceId, pub metadata_source: Option<ManifestUrl>,
}
pub fn meaningful(range: &RangeRequest, len: ByteLen) -> bool; // GET only (the shell never calls it for HEAD); ≥ min(len, 64 KiB)

pub enum CursorChange { Unchanged, Cleared, Moved(PlaybackCursor) }
pub fn on_play(cursor: Option<&PlaybackCursor>, played: &PlayDescriptor, config: Option<PrefetchConfig>) -> CursorChange; // disabled → Unchanged; metadata_source carry-over rule
pub fn obsolete_prefetches(entries: &[TorrentEntry], cursor: Option<&PlaybackCursor>, backend: &[BackendFileStatus]) -> Vec<Action>;

pub struct MetaVideo { pub id: String, pub season: Option<i64>, pub episode: Option<i64> }
pub struct Meta { pub id: Option<String>, pub videos: Vec<MetaVideo> }
pub fn following_episodes(videos: &[MetaVideo], current: &Episode, n: Ahead) -> Vec<ContentId>;

pub struct Prefetch {
    cursor: PlaybackCursor, ahead: Ahead, window: Vec<ContentId>,
    retry_at: Option<Timestamp>, wake_pending: bool, cursor_update: bool, run: Run,
}
enum Run { Ready,
           Meta { pending: VecDeque<ManifestUrl> },
           Episodes { queue: VecDeque<ContentId> },
           Candidates { queue: VecDeque<ContentId>, pending: VecDeque<PlayDescriptor>, layout_needed: bool, selected: bool } }
pub enum PrefetchStep {
    RetryAt(Timestamp),
    NeedMeta { source: ManifestUrl },
    NeedStreams { episode: ContentId },
    NeedLayout { candidate: PlayDescriptor },
    Try { candidate: PlayDescriptor, parent: Episode }, // the shell ensures it with Intent::Prefetch { parent }
}
impl Prefetch {
    pub fn new(cursor: PlaybackCursor, ahead: Ahead) -> Self;
    pub fn cursor(&self) -> &PlaybackCursor;
    pub fn take_cursor_update(&mut self) -> Option<PlaybackCursor>; // Some once per change; the shell persists it
    pub fn window(&self) -> &[ContentId];       // feeds cache protection
    pub fn step(&mut self, entries: &[TorrentEntry], meta_sources: &[ManifestUrl], now: Timestamp) -> PrefetchStep;
    pub fn on_meta(&mut self, source: &ManifestUrl, meta: Option<&Meta>);                 // None = fetch failed
    pub fn on_streams(&mut self, episode: &ContentId, found: Option<Vec<PlayDescriptor>>); // ranks them; None = listing failed
    pub fn on_layout(&mut self, candidate: &PlayDescriptor, layout: Option<&TorrentLayout>); // exactly one video, else drop candidate
    pub fn on_selected(&mut self, candidate: &PlayDescriptor, ok: bool); // false → next candidate; true → re-check the same episode
    pub fn wake(&mut self);                    // Node: retryAt = 0, plus the wake flag when a run is in progress
}
```

Each reply carries the request it answers and is ignored unless that request
is the outstanding one: a duplicate meta reply must not consume the next
source, a stream listing is only accepted for the episode at the head of the
run, a layout only for the candidate awaiting it, and a select result only for
the candidate that was offered. `Candidates.selected` marks the id whose file
was selected and is re-checked on the next step: Complete advances to the next
id, anything else retries instead of selecting again.

Invalid states are unrepresentable: a run is exactly one `Run` variant, and
"disabled or no cursor" is `Option<Prefetch> = None` in the shell. A cursor
move creates a new `Prefetch` (empty window, no retry time); clearing the
cursor drops it. `step` is idempotent while waiting: calling it again without
a reply returns the same request. There is no `Idle` or `Done`: every end of a
run is `RetryAt(now + PREFETCH_RETRY)`, or an immediate new run when
`wake_pending`.

The shell owns the **generation counter**. Each cursor change increments it,
every IO result is discarded if the generation moved while it was in flight
(Node `stalePrefetch`), and the core stores no generation.

## 5. Imperative shell

### 5.1 `config.rs`

`RawConfig` mirrors the JSON keys the NixOS module already produces (PARITY
§6), so the existing config file can be reused. Each `RawSource` is
`{ name?, manifestUrl, manifest? }` and `RawConfig` also carries
`addonRefreshMs`. `Config: TryFrom<RawConfig>` yields private fields exposed by
read accessors (`listen()`, `base_url()`, `token()`, `play_key()`,
`cache_dir()`, `state_dir()`, `limits()`, `prefetch()`, `metadata_source()`,
`sources()`, `default_trackers()`, `metadata_timeout()`, `idle_release()`,
`maintenance_interval()`, `addon_refresh()`, `backend()`): `Listen { host:
String, port }` (Node accepts hostnames; `main` resolves it when binding),
`BaseUrl` (http(s), no trailing slash, `as_str()`), `Token`
(`[A-Za-z0-9_-]{24,128}`, `as_str()`, `matches()` in constant time, redacting
`Debug`), the derived
`PlayKey`, `CacheDir`/`StateDir`, `CacheLimits`,
`Option<PrefetchConfig>`, `metadata_source: Option<ManifestUrl>` (paired with
the synthetic metadata manifest from §4.3), `sources: Vec<StreamAddonUrl>`
(each carrying its inline or default manifest), `default_trackers:
Vec<Tracker>`, the parsed timing `Duration`s (`metadata_timeout`,
`idle_release`, `maintenance_interval`, `addon_refresh`), and
`backend: BackendConfig::QBittorrent { url, username, password_file, … }`.
Parsing de-duplicates sources by URL, drops one whose manifest id is
`local.stremio.cache` or whose URL points back at this server, and accepts only
http(s) URLs whose path ends in `/manifest.json`. Unknown keys that belonged to
the Node app (`autoDiscoverAddons`, `preventSleep`, `language`,
`stremioProfileDir`) are accepted and ignored with a warning; `addonRefreshMs`
is accepted only for the reported `sources.json.refreshSeconds`.

### 5.2 `backend/` — the pluggable seam

```rust
pub struct Capabilities { pub piece_map: bool, pub local_files: bool, pub sequential: bool }
pub struct BackendRef(InfoHash);              // opaque; every backend hash parameter and cache path is built from it
impl BackendRef { pub fn new(hash: InfoHash) -> Self; pub fn hash(&self) -> InfoHash; }
pub enum Locator { LocalPath(PathBuf), Http(Url), Redirect(Url) }
pub enum Metadata { Pending, Ready(TorrentLayout) }
pub struct BackendFileStatus { pub key: FileKey, pub done: bool, pub selected: bool, pub downloaded: u64 }
pub enum TorrentPhase { Metadata, Verifying, Ready }
pub struct BackendTorrentStatus { pub hash: InfoHash, pub peers: u32, pub speed: u64, pub stopped: bool, pub phase: TorrentPhase, pub files: Vec<BackendFileStatus> }
pub type BackendStream = Pin<Box<dyn tokio::io::AsyncRead + Send>>;

pub trait DownloadBackend: Send + Sync + 'static {
    fn capabilities(&self) -> Capabilities;
    fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> impl Future<Output = Result<BackendRef, BackendError>> + Send; // idempotent; starts stopped until a file is selected
    fn metadata(&self, r: &BackendRef) -> impl Future<Output = Result<Metadata, BackendError>> + Send;
    fn export(&self, r: &BackendRef) -> impl Future<Output = Result<Vec<u8>, BackendError>> + Send; // current .torrent bytes, saved under stateDir/torrents/<hash>.torrent
    fn select(&self, r: &BackendRef, files: &[FileIdx]) -> impl Future<Output = Result<(), BackendError>> + Send; // widen only; sequential; first/last piece; start
    fn deselect(&self, r: &BackendRef, files: &[FileIdx]) -> impl Future<Output = Result<(), BackendError>> + Send; // never a file with a live reader
    fn availability(&self, r: &BackendRef, f: &ChosenFile) -> impl Future<Output = Result<Availability, BackendError>> + Send;
    fn locate(&self, r: &BackendRef, f: &ChosenFile) -> impl Future<Output = Result<Locator, BackendError>> + Send;
    fn open_stream(&self, r: &BackendRef, f: &ChosenFile, start: u64) -> impl Future<Output = Result<Option<BackendStream>, BackendError>> + Send; // None = backend doesn't stream; use the piece-map loop
    fn status(&self) -> impl Future<Output = Result<Vec<BackendTorrentStatus>, BackendError>> + Send; // only torrents we own
    fn stop(&self, r: &BackendRef) -> impl Future<Output = Result<(), BackendError>> + Send;
    fn remove(&self, r: &BackendRef, delete_data: bool) -> impl Future<Output = Result<(), BackendError>> + Send;
}
pub enum TorrentSource { Magnet, File(Vec<u8>) }  // a downloaded .torrent is uploaded as-is
pub enum AnyBackend { QBittorrent(QbitBackend), Native(NativeBackend) }
impl DownloadBackend for AnyBackend { /* every method delegates to the inner backend */ }
impl AnyBackend { pub async fn shutdown(&self); } // no-op for qBittorrent; `session.stop()` for native
impl QbitBackend { pub fn new(url: Url, username: Option<String>, password: String, category: Option<String>, cache_dir: PathBuf) -> Self; }
```

`BackendFileStatus::selected` is what `maintain` uses to park over selected
files only. `AnyBackend` implements the trait by delegation, so the service is
generic over one backend type. `QbitBackend::new` takes the already-read
password, the configured category (default `stremio-debrief`) and the cache
directory (`savepath`, `locate` and `remove(true)` all use it).
`BackendTorrentStatus::phase` is the qBittorrent state mapped to `Metadata`,
`Verifying` or `Ready`; `deselect` lowers a file's priority and is never called
for a file with a live reader.

`open_stream` returns `Ok(None)` when a backend doesn't stream (qBittorrent and
the default `FakeBackend`), so the service falls back to the piece-map loop;
that is the single source of truth, so `Capabilities` gains no streaming flag.
`Ok(Some(s))` is positioned at `start` and waits inside the backend for missing
data (S-STREAM). `AnyBackend::shutdown` is a no-op for qBittorrent and stops
the librqbit session for native.

Tests use `FakeBackend` (in `tests/it/support`). It implements the trait
over an in-memory torrent table and real files in a temp directory, and it can
be scripted: metadata delay, piece arrival rate, failures.

### 5.3 `addons.rs`

**Never fetches manifests.** It keeps each configured source's inline
`manifest` (§4.3) or its default, and answers stream/meta compatibility and
`sources.json` from it. Fetches `/stream/{type}/{id}.json` (15 s timeout,
8 MiB cap) and `/meta/{type}/{id}.json` (15 s, 4 MiB), and `.torrent` URLs
(8 s timeout, 16 MiB cap, `proxyHeaders.request` forwarded after dropping
hop-by-hop and `proxy-*` headers). Bodies are capped while streaming. It
deserializes into permissive DTOs, then calls `core::stremio::classify` and
`core::torrent::parse_torrent_file`. `Addons::streams` returns
`(SourceLabel, Vec<StreamCandidate>)` for each answering source, in
configuration order: already classified and converted, with the `.torrent`
downloads done inside `addons` (URLs deduplicated, at most 64 per source,
8 at a time, 30 s overall deadline). Failures from one source are logged and
skipped (Node parity: `Promise.allSettled`); dropping the future aborts the
source tasks. A `.torrent` downloaded for a stream is kept under
`stateDir/torrents/<hash>.torrent` (directory 0700, file 0600, written as a
unique temporary file, fsynced and renamed); after metadata resolves, the
service also exports and stores the torrent for **every** torrent, including
magnets (§5.5), so a later play can add it without peers for metadata.

### 5.4 `store.rs`

Tables: `torrents(hash PK, run, peers_json)`, `files(hash FK, idx, path, len,
kind, content_id, source_id, intent, prefetch_parent, last_access, added_at,
progress, failure, paused_downloaded, PK(hash, idx))`, `playback_cursor(singleton)`.
There is no `media` column: on load it is `MediaType::from_path(&path)`. The
listing order is `(added_at, hash, idx)` and the shell passes entries to the
core in that order. The store loads rows into core types via `TryFrom`, so a
corrupt row is an error. Writes go through `Store::save_torrent(&TorrentEntry)` (replaces the
torrent row and all its file rows inside one `BEGIN IMMEDIATE` transaction) and
`Store::delete_torrent(hash)`. Pragmas: WAL, `synchronous=NORMAL`,
`busy_timeout=5s`, `foreign_keys=ON`.

### 5.5 `service.rs` — `Debrief<B: DownloadBackend>`

- Holds `Config`, `Store`, `Addons`, `B`, and `Mutex<LiveState>`. `LiveState`
  is one `Slot` per info hash with readers and pending counts, `live_access`
  (backend reads), `direct_access` (direct file views), an in-flight `ensure`
  (single-flight per hash), the eviction gate (`Notify`), and a `SlotPhase`
  (`Unknown`, `Verifying(layout)` or `Ready(layout)`) that replaces the former
  `layout: Option` + `verifying: bool` pair, so a contradictory phase cannot be
  built. The prefetch generation and `Option<Prefetch>` live beside the slots.
  `Debrief::config()` and `Debrief::play_key()` expose the parsed configuration
  to `http.rs`.
- `downloads()` gathers the slot phase, the persisted file and the backend
  status and maps `core::cache::download_view` into `DownloadItem`. Intent
  promotion after a meaningful play is `core::cache::promoted_intent` on both
  the admission path and the direct-play touch. Backend status types
  (`BackendFileStatus`, `TorrentPhase`, `BackendTorrentStatus`) are core types
  re-exported by `backend`.
- `evict` answers immediately - 409 `evictBusy` while maintenance is running, an
  eviction of that hash is in progress, metadata is still resolving, or readers
  or pending requests exist - instead of queueing behind the mutation lock.
  `EvictionGate::close` refuses to overwrite an existing gate.
- **One mutation lock** (`tokio::sync::Mutex<()>`) serializes every operation
  that changes cache state: select, pause, resume, evict, maintenance and
  obsolete-prefetch cancellation. This mirrors the Node `selection` promise
  chain and is what makes the core's snapshot-based decisions safe. Pause
  checks the reader counts under this lock before calling the infallible
  `TorrentEntry::pause`.
- Readers are RAII guards (`ReadGuard`). Dropping one decrements the count and
  records `live_access` (backend) or `direct_access` (direct file view).
- Order of effects for each `Action`: **state-only actions** (`MarkComplete`,
  `Fail`, `Demote`) persist first. **Destructive actions** (`Evict`, `DropFile`,
  `StopAll`, `Park`, pause) call the backend first and persist the resulting
  state. **`Ensure`/`select`** persist the intended state before starting the
  backend. `maintain` reconciles drift on the next tick (every 5 s).
- Background tasks: maintenance tick (5 s) and the prefetch driver (woken by
  file completion, playback changes and `RetryAt`).
- **Stream producer:** `spawn_backend_producer` calls
  `backend.open_stream(..)` first. `None` → the existing piece-map
  `backend_producer` loop. `Some(stream)` → `stream_producer` reads
  `CHUNK`-sized buffers until `end` (exactly `end - start + 1` bytes), with the
  same `send_chunk`, `closing()`/`sender.closed()` exits and final
  `mark_complete_if_backend_done`. Watchdog: the read runs in
  `tokio::select!` against `sender.closed()` and a `MAX_BACKOFF` ticker; on
  each tick with no progress since the last one, it runs the same status check
  as the piece loop — hash gone → `clear_ready` + "torrent stopped"; stopped
  for `STOPPED_GRACE` → the same — extracted into one helper used by both
  producers. A read error → `send_chunk(Err(..))`; EOF before `end` → "stream
  ended early". The direct-file path is untouched.
- Startup: load the store, apply `on_startup`, start the tasks.
  `Debrief::start` uses the production `Statvfs` free-space probe;
  `Debrief::start_with_disk(..., disk: Arc<dyn FreeSpace>)` injects another one
  (`FreeSpace { fn free(&self, path: &Path) -> io::Result<u64> }`, `Statvfs =
  rustix::fs::statvfs(path).f_bavail * f_bsize`). `Debrief::shutdown()` is
  idempotent: it signals the loops, drains the spawned tasks and takes the
  mutation lock.

Use cases exposed to `http.rs`: `streams(ContentRef)`,
`open(PlayDescriptor, Option<&str> range, Method) -> PlayResponse`, `pause`,
`resume`, `evict`, `downloads()`, `sources()`. `SourceInfo.id` is
`Option<SourceId>`: absent when the manifest has no `id`. `PlayBody` is
deliberately minimal in the skeleton; T5.1/T6.1 define a `'static` body holding
an RAII read guard over the `Arc`-shared live state and backend.

`open` flow (PARITY §3.5 is authoritative):

1. If the file is `Complete` in the store and a safe local open succeeds, serve
   it directly. qBittorrent is not involved, so this works while qBittorrent is
   down.
2. Otherwise go through the backend: paused → 409, evicting → 409, `ensure`,
   wait for metadata (`metadata_timeout`, default 90 s → 504; then `export` and
   save `stateDir/torrents/<hash>.torrent`), `choose`, parse the range. On GET:
   if meaningful, **record playback first** (PARITY §3.5 step 7 — obsolete
   prefetches are cancelled before space is needed, and the playback stays
   recorded if admission then fails), then admission and `select`, upsert the
   entry, persist, and wake prefetch. Stream with a wait-for-pieces loop: get
   `readable_from`, send it, wait with backoff when it is 0, and stop when the
   client disconnects.

### 5.6 `http.rs`

The routes, headers, status codes and JSON shapes are in PARITY §2–3. Use
axum extractors that **parse**: `TokenPath`, `ContentPath(ContentRef)`,
`PlayPath(PlayDescriptor)`, `RangeHeader`, `TorrentPath(InfoHash)`. A handler
receives typed values only. The dashboard is server-rendered askama. POST
forms reply with 303 to the dashboard, or render the dashboard with the error
and the error status.

## 6. Error mapping

| Error | HTTP | Message key (PARITY §2.5) |
|---|---|---|
| wrong token, unknown route | 404 | notFound |
| method not allowed | 405 | invalidMethod |
| bad play-link signature / foreign Origin on POST | 403 | invalidSource |
| bad info hash or file index | 400 | invalidTorrent |
| path escapes the torrent dir | 400 | unsafePath |
| no video file / bad file index | 404 | missingVideo |
| range not satisfiable | 416 + `Content-Range: bytes */len` | invalidRange |
| paused torrent, incomplete file | 409 | torrentPaused |
| pause while streaming | 409 | torrentBusy |
| evict while in use | 409 | evictBusy |
| torrent removed while resolving | 409 | torrentStopped |
| metadata timeout | 504 | metadataTimeout |
| cache full / no disk | 507 | cacheFull / noDisk |
| info hash already in qBittorrent outside our category | 502 | foreignTorrent (D7) |
| backend or addon failure | 502 | backend message |
| store or IO failure (`ServiceError::Store`/`Io`) | 500 | raw message |

`ServiceError::InvalidRange { len }` carries the file length for the 416
`Content-Range`. `BackendError` maps variant to variant into `ServiceError`: `Unavailable(msg)`
→ `Backend(msg)`, `NotFound` → `NotFound`, `UnsafePath` → `UnsafePath`,
`Stopped` → `Stopped`, `ForeignTorrent` → `ForeignTorrent`.
