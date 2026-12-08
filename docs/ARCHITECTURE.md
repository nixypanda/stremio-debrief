# Architecture

This document describes how `stremio-debrief` is structured. Read
[CONTEXT.md](CONTEXT.md) first for what is already decided. The behaviour the
code must match is specified in [PARITY.md](PARITY.md), and the qBittorrent
backend contract in [QBITTORRENT.md](QBITTORRENT.md).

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

- `src/core/**` must not import `tokio`, `reqwest`, `sqlx`, `sea_query`,
  `axum`, `std::fs`, `std::time::SystemTime`/`Instant::now`, or `std::env`.
  `scripts/check-core.sh` greps for this and CI runs it.
- No `unwrap()`/`expect()` outside tests and `main.rs` startup. Where an
  invariant proven by construction makes it unreachable, use `expect("<reason>")`.
  The message is the explanation, so it costs no comment.
- `scripts/check.sh` counts comments (a simple grep) and fails above 10.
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
│  │  └─ qbittorrent.rs  # QbitBackend
│  ├─ addons.rs          # HTTP: manifests, /stream, /meta, .torrent download; DTO → core parse
│  ├─ store.rs           # SQLite: TorrentEntry & PlaybackCursor persistence
│  ├─ service.rs         # Debrief<B>: live state, serialized mutations, executes core actions, loops
│  └─ http.rs            # axum router, DTOs, range responses, dashboard
└─ tests/it/
   ├─ main.rs            # mod support; mod streams; mod playback; mod admin; mod prefetch; mod cache; mod parity;
   ├─ support/           # FakeBackend, MockAddon, WebSeed, TorrentBuilder, TestServer, Qbit/Node process harness
   └─ *.rs
```

Expected size: about 2.5–3.5k lines of Rust excluding tests.

## 3. Dependencies

| Crate | Use | Notes |
|---|---|---|
| `tokio` (rt-multi-thread, macros, fs, time, sync, signal) | runtime | shell only |
| `axum`, `tower-http` (cors, trace) | HTTP server | shell only |
| `reqwest` (rustls, json, multipart, cookies, stream) | addons and qBittorrent | shell only |
| `sqlx` 0.9.x (`runtime-tokio`, `sqlite-unbundled`, `migrate`, `macros`) | SQLite executor and migrations | `default-features = false` |
| `sea-query` 1.x (`backend-sqlite`, `derive`, `thread-safe`) | query building | `default-features = false` |
| `sea-query-sqlx` 0.9.x (`sqlx-sqlite`, `runtime-tokio`) | bridge | **not** `sea-query-binder` |
| `serde`, `serde_json` | DTOs, config | core may derive `Serialize` for snapshots but parses through `try_from` |
| `url` | URLs | core OK |
| `thiserror` | error enums | core OK |
| `tracing`, `tracing-subscriber` | logging | |
| `askama` | dashboard templates | |
| `hmac`, `sha2`, `sha1`, `subtle`, `base64`, `data-encoding` | play-link signing, info hashes, base32 | pure, core OK |
| a bencode crate (e.g. `bendy` or `serde_bencode`) | parse `.torrent`; info hash = SHA-1 of the raw `info` bytes | pick one that exposes the raw `info` slice; core OK |
| `rustix` (fs) | `statvfs` for free space | shell only |
| `clap` (derive) | CLI | `main.rs` only |
| dev: `tempfile`, `proptest` | tests | |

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
pub struct FileKey { pub hash: InfoHash, pub idx: FileIdx }

pub struct Tracker(Url);            // scheme ∈ {http, https, udp, ws, wss}
pub struct WebSeed(Url);            // http/https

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
pub struct RelPath(PathBuf);        // parse-only constructor → an "unsafe path" can't be represented

pub struct ByteLen(NonZeroU64);     // length of a playable file (0-byte files are rejected at parse time)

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
pub struct ChosenFile { pub idx: FileIdx, pub path: RelPath, pub len: ByteLen, pub media: MediaType, pub pieces: FilePieces }

pub struct MediaType(&'static str); // the one extension table (PARITY §3.4): mkv, mp4, m4v, avi, webm, mov, ts, m2ts, vtt, jpg, jpeg, png, mp3, zip (+ octet-stream)

/// A satisfiable range of a specific file. Only constructible by `parse`.
pub struct ByteRange { start: u64, end: u64 }   // inclusive, start ≤ end < len
pub enum RangeRequest { Whole(ByteRange), Partial(ByteRange) }  // → 200 vs 206
impl RangeRequest { pub fn parse(header: Option<&str>, len: ByteLen) -> Result<Self, Unsatisfiable>; }

/// The piece geometry of one file.
pub struct FilePieces { piece_len: NonZeroU64, offset: u64, len: ByteLen }
impl FilePieces { pub fn pieces_for(&self, r: ByteRange) -> RangeInclusive<u32>; }

pub struct PieceMap { geometry: FilePieces, have: BitVec /* whole torrent */ }
impl PieceMap {
    pub fn new(geometry: FilePieces, have: BitVec) -> Result<Self, PieceMapError>; // length must cover the file's pieces
    pub fn readable_from(&self, start: u64, end: u64) -> u64; // contiguous bytes available from `start` (0 = must wait)
}
pub enum Availability { Complete, Pieces(PieceMap), Opaque { done: bool } }

pub struct MetaInfo { pub hash: InfoHash, pub layout: TorrentLayout, pub trackers: Vec<Tracker>,
                      pub web_seeds: Vec<WebSeed>, pub private: bool, pub name: String }
pub fn parse_torrent_file(bytes: &[u8]) -> Result<MetaInfo, TorrentFileError>;  // ≤ 16 MiB enforced by the shell
pub fn parse_magnet(uri: &str) -> Result<TorrentRefParts, MagnetError>;        // xt=urn:btih, tr=, ws=
```

Unit tests: hex and base32 round trips; `RangeRequest::parse` table (see
PARITY §3.4); `pieces_for` at piece boundaries; `readable_from` with holes;
`RelPath` rejecting `..`, absolute paths and empty paths; `choose` (largest
video, sample exclusion, explicit index, missing index, zero-length file);
`.torrent` parsing including the info-hash calculation against a fixture built
by `tests/it/support`.

### 4.3 `core/stremio.rs` — Stremio-facing concepts

```rust
pub struct StremioType(String);                  // non-empty, [a-z]+ ; "movie", "series", "anime", …
impl StremioType { pub fn is_episodic(&self) -> bool; } // series | anime

pub struct ImdbId(String);                       // ^tt\d+$
pub struct Episode { pub series: ImdbId, pub season: u32, pub number: u32 }
pub enum ContentId { Movie(ImdbId), Episode(Episode), Other(String) }
// FromStr: "tt123" → Movie, "tt123:1:4" → Episode, anything else → Other (prefetch disabled).
// Display reproduces the original string exactly.

pub struct ContentRef { pub kind: StremioType, pub id: ContentId }

pub struct SourceId(String);                     // the source manifest's `id`, or its display name if there is no id (Node parity)

pub struct ManifestUrl(Url);                     // http(s), path ends with /manifest.json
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

pub struct AddonManifest { pub id: Option<String>, pub name: String, pub stream: Vec<ResourceScope>, pub meta: Vec<ResourceScope>, pub types: Vec<StremioType> }
pub struct ResourceScope { pub types: Option<Vec<StremioType>>, pub id_prefixes: Option<Vec<String>> }
impl AddonManifest { pub fn serves_streams(&self, c: &ContentRef) -> bool; pub fn serves_meta(&self, kind: &StremioType, id: &str) -> bool; }
```

**Manifests are never fetched.** A configured source uses its inline
`manifest` object, or the default
`{ name: <entry name or "Torrent">, stream: [ResourceScope { types:
["movie","series","anime","other"], id_prefixes: None }], meta: [], types:
["movie","series","anime","other"] }` (no `id`, no `idPrefixes`) when none was
given. `serves_streams`/`serves_meta`, `sources.json` and the `/manifest.json`
type union all read this manifest. A source serves `meta` only if its manifest
declares a `meta` resource. `SourceId = manifest.id || the source's display
name` (PARITY §2.1). At config parse,
sources are de-duplicated by URL; an entry is dropped if its manifest id is
`local.stremio.cache` or its URL points back at this server (same port, path
under `/<token>/`), and only URLs ending in `/manifest.json` are accepted. The
`metadataSource` is the synthetic manifest
`{ name: "Metadata", meta: [ResourceScope { types: ["series","anime"],
id_prefixes: None }], types: ["series","anime"] }`, considered first for meta.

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
pub struct Offer { pub link: PlayDescriptor, pub freshness: Freshness, pub title: String, pub description: String, pub hints: OfferHints }

/// Exact port of the Node ordering and merge rules (PARITY §3.2).
pub fn present(content: &ContentRef, cached: &[CachedFileView], per_source: Vec<(SourceId, Vec<StreamCandidate>)>) -> Vec<Offer>;

/// Signed play link, wire-compatible with the Node app (PARITY §2.3).
pub struct PlayDescriptor { pub torrent: TorrentRef, pub origin: Origin }
pub struct PlayKey(/* derived from Token */);
impl PlayDescriptor {
    pub fn encode(&self, key: &PlayKey) -> String;                    // "<b64url(json)>.<b64url(hmac)>"
    pub fn decode(s: &str, key: &PlayKey) -> Result<Self, LinkError>; // BadSignature → 403, BadTorrent → 400
}
```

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
pub struct Origin { pub content: ContentRef, pub source: SourceId }
pub enum Intent { Playback, Prefetch { parent: Episode } }   // a prefetch always knows what it was for

pub enum FileProgress { Downloading, Complete, Failed(FileFailure) }
pub enum FileFailure { MetadataTimeout, NoDisk, Backend(String) }

pub struct CachedFile {
    pub idx: FileIdx, pub path: RelPath, pub len: ByteLen, pub media: MediaType,
    pub origin: Origin, pub intent: Intent, pub last_access: Timestamp, pub progress: FileProgress,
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
    pub fn pause(self) -> Result<Self, (Self, Busy)>;       // the shell checks readers first and passes them in
    pub fn resume(self) -> Self;
    pub fn upsert_file(self, f: CachedFile) -> Self;
    pub fn without_file(self, idx: FileIdx) -> Option<Self>; // None if it was the last file
    pub fn complete(&self) -> bool;                          // all files Complete
    pub fn allocated(&self) -> ByteSize;                     // Σ len (Node "allocated")
    pub fn last_access(&self) -> Timestamp;                  // max over files
}
```

**Live snapshot.** The shell builds this for every decision. It is never persisted.

```rust
pub struct Live { pub readers: HashMap<InfoHash, u32>, pub pending: HashMap<InfoHash, u32>,
                  pub live_access: HashMap<InfoHash, Timestamp>, pub evicting: HashSet<InfoHash> }
pub struct DiskUsage { pub free: ByteSize }               // statvfs bavail*bsize of cacheDir
pub struct CacheLimits { max_cache: ByteSize, min_free: ByteSize } // parsed: max_cache > 0
pub enum Purpose { Maintenance, Playback, Prefetch }
```

**Decisions.**

```rust
pub enum EvictionPlan { NothingNeeded, Evict(NonEmpty<InfoHash>), Insufficient { evict: Vec<InfoHash> } }
pub fn plan_eviction(entries: &[TorrentEntry], live: &Live, protect: &Protected, usage: DiskUsage,
                     limits: &CacheLimits, need: ByteSize, exclude: Option<InfoHash>,
                     purpose: Purpose, now: Timestamp) -> EvictionPlan;

pub enum Admission { Admit { evict: Vec<InfoHash> },
                     AdmitAfterDroppingPrefetch { drop: NonEmpty<FileKey>, evict: Vec<InfoHash> },
                     Refuse(AdmissionError) }        // CacheFull (507) | NoDisk (507)
pub fn admit(new_file: Option<ByteLen> /* None = already tracked */, ..., intent: &Intent, ...) -> Admission;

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
pub fn on_startup(entries, cursor: Option<&PlaybackCursor>, prefetch_enabled: bool) -> Vec<Action>;
```

The exact rules (eligibility, ordering, the 60 s grace, speculative
reclamation, the stopping condition, the order of maintenance steps) are in
PARITY §4. Port them literally. They are the part most likely to be subtly
wrong, so cover every rule with a case in a table-driven test (one table per
function, not one test per rule). Use `proptest` to check the invariants: after an `Evict` plan, `allocated + need ≤ max` or the result was
`Insufficient`, and the plan never contains a protected, paused, read or
incomplete torrent.

### 4.5 `core/prefetch.rs` — next-episode prefetch

```rust
pub struct Ahead(NonZeroU8);       // 1..=3; config 0 → prefetch disabled → Option<PrefetchConfig> = None
pub struct PrefetchConfig { pub ahead: Ahead }

pub struct PlaybackCursor {        // persisted (Node playback.json)
    pub kind: StremioType, pub episode: Episode,
    pub hash: InfoHash, pub source: SourceId, pub metadata_source: Option<ManifestUrl>,
}
pub fn meaningful(range: &RangeRequest, len: ByteLen) -> bool; // GET only (the shell never calls it for HEAD); ≥ min(len, 64 KiB)

pub enum CursorChange { Unchanged, Cleared, Moved(PlaybackCursor) }
pub fn on_play(cursor: Option<&PlaybackCursor>, played: &PlayDescriptor) -> CursorChange; // metadata_source carry-over rule
pub fn obsolete_prefetches(entries: &[TorrentEntry], cursor: Option<&PlaybackCursor>) -> Vec<Action>;

pub struct MetaVideo { pub id: String, pub season: Option<i64>, pub episode: Option<i64> }
pub fn following_episodes(videos: &[MetaVideo], current: &Episode, n: Ahead) -> Vec<ContentId>;

/// One step of the prefetch loop. The shell performs the requested IO and calls again.
pub enum PrefetchStep {
    Idle,                                      // disabled or no cursor
    RetryAt(Timestamp),
    NeedMeta { sources: Vec<ManifestUrl> },
    NeedStreams { episode: ContentId },
    Try { candidate: PlayDescriptor },         // the shell ensures it with Intent::Prefetch
    Done { retry_at: Timestamp },
}
pub struct PrefetchState { /* cursor snapshot, window, known meta, candidates queue, generation */ }
pub fn step(state: &PrefetchState, entries: &[TorrentEntry], now: Timestamp) -> PrefetchStep;
pub fn rank_candidates(c: Vec<PlayDescriptor>, cursor: &PlaybackCursor) -> Vec<PlayDescriptor>; // same hash, then same source (stable)
```

The shell owns the **generation counter**. Each cursor change increments it,
and every IO result is discarded if the generation moved while it was in
flight (Node `stalePrefetch`).

## 5. Imperative shell

### 5.1 `config.rs`

`RawConfig` mirrors the JSON keys the NixOS module already produces (PARITY
§6), so the existing config file can be reused. `Config: TryFrom<RawConfig>`
yields: `Listen { host, port }`, `BaseUrl` (http(s), no trailing slash),
`Token` (`[A-Za-z0-9_-]{24,128}`, constant-time compare), `CacheDir`/`StateDir`,
`CacheLimits`, `Option<PrefetchConfig>`, `metadata_source: Option<ManifestUrl>`
(paired with the synthetic metadata manifest from §4.3), `sources:
Vec<StreamAddonUrl>` (each carrying its inline or default manifest),
`default_trackers: Vec<Tracker>`, the parsed timing `Duration`s
(`metadata_timeout`, `idle_release`, `maintenance_interval`), and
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
pub struct BackendRef(String);                 // opaque (qBittorrent: lowercase info hash)
pub enum Locator { LocalPath(PathBuf), Http(Url), Redirect(Url) }
pub enum Metadata { Pending, Ready(TorrentLayout) }
pub struct BackendFileStatus { pub key: FileKey, pub done: bool, pub downloaded: u64 }
pub struct BackendTorrentStatus { pub hash: InfoHash, pub peers: u32, pub speed: u64, pub stopped: bool, pub files: Vec<BackendFileStatus> }

pub trait DownloadBackend: Send + Sync + 'static {
    fn capabilities(&self) -> Capabilities;
    fn ensure(&self, t: &TorrentRef, src: TorrentSource) -> impl Future<Output = Result<BackendRef, BackendError>> + Send; // idempotent; starts stopped until a file is selected
    fn metadata(&self, r: &BackendRef) -> impl Future<Output = Result<Metadata, BackendError>> + Send;
    fn export(&self, r: &BackendRef) -> impl Future<Output = Result<Vec<u8>, BackendError>> + Send; // current .torrent bytes, saved under stateDir/torrents/<hash>.torrent
    fn select(&self, r: &BackendRef, files: &[FileIdx]) -> impl Future<Output = Result<(), BackendError>> + Send; // only these files; sequential; first/last piece; start
    fn availability(&self, r: &BackendRef, f: &ChosenFile) -> impl Future<Output = Result<Availability, BackendError>> + Send;
    fn locate(&self, r: &BackendRef, f: &ChosenFile) -> impl Future<Output = Result<Locator, BackendError>> + Send;
    fn status(&self) -> impl Future<Output = Result<Vec<BackendTorrentStatus>, BackendError>> + Send; // only torrents we own
    fn stop(&self, r: &BackendRef) -> impl Future<Output = Result<(), BackendError>> + Send;
    fn remove(&self, r: &BackendRef, delete_data: bool) -> impl Future<Output = Result<(), BackendError>> + Send;
}
pub enum TorrentSource { Magnet, File(Vec<u8>) }  // a downloaded .torrent is uploaded as-is
pub enum AnyBackend { QBittorrent(QbitBackend) /* , Native(..) later */ }
```

Tests use `FakeBackend` (in `tests/it/support`). It implements the trait
over an in-memory torrent table and real files in a temp directory, and it can
be scripted: metadata delay, piece arrival rate, failures.

### 5.3 `addons.rs`

**Never fetches manifests.** It keeps each configured source's inline
`manifest` (§4.3) or its default, and answers stream/meta compatibility and
`sources.json` from it. Fetches `/stream/{type}/{id}.json` (15 s timeout) and
`/meta/{type}/{id}.json` (15 s), and `.torrent` URLs (8 s timeout, 16 MiB cap,
`proxyHeaders.request` forwarded). It deserializes into permissive DTOs, then
calls `core::stremio::classify` and `core::torrent::parse_torrent_file`.
Failures from one source are logged and skipped (Node parity:
`Promise.allSettled`). A `.torrent` downloaded for a stream is kept under
`stateDir/torrents/<hash>.torrent`; after metadata resolves, the service also
exports and stores the torrent for **every** torrent, including magnets
(§5.5), so a later play can add it without peers for metadata.

### 5.4 `store.rs`

Tables: `torrents(hash PK, run, peers_json)`, `files(hash FK, idx, path, len,
media, kind, content_id, source_id, intent, prefetch_parent, last_access,
progress, failure, paused_downloaded, PK(hash, idx))`, `playback_cursor(singleton)`.
The store loads rows into core types via `TryFrom`, so a corrupt row is an
error. Writes go through `Store::save_torrent(&TorrentEntry)` (replaces the
torrent row and all its file rows inside one `BEGIN IMMEDIATE` transaction) and
`Store::delete_torrent(hash)`. Pragmas: WAL, `synchronous=NORMAL`,
`busy_timeout=5s`, `foreign_keys=ON`.

### 5.5 `service.rs` — `Debrief<B: DownloadBackend>`

- Holds `Config`, `Store`, `Addons`, `B`, and `Mutex<LiveState>`. `LiveState`
  contains readers and pending counts, in-flight `ensure`s (single-flight per
  hash), the eviction gate (`hash → Notify`), and the prefetch generation and
  state.
- **One mutation lock** (`tokio::sync::Mutex<()>`) serializes every operation
  that changes cache state: select, pause, resume, evict, maintenance and
  obsolete-prefetch cancellation. This mirrors the Node `selection` promise
  chain and is what makes the core's snapshot-based decisions safe.
- Readers are RAII guards (`ReadGuard`). Dropping one decrements the count and
  records `live_access`.
- Order of effects for each `Action`: **persist first, then call the backend**.
  `maintain` reconciles drift on the next tick (every 5 s).
- Background tasks: maintenance tick (5 s) and the prefetch driver (woken by
  file completion, playback changes and `RetryAt`).
- Startup: load the store, apply `on_startup`, start the tasks.

Use cases exposed to `http.rs`: `streams(ContentRef)`,
`open(PlayDescriptor, Option<&str> range, Method) -> PlayResponse`, `pause`,
`resume`, `evict`, `downloads()`, `sources()`.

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
