# Plan: native streaming backend (librqbit)

Status: **approved by the owner (2026-12-09)**; T10.0 spike done (core claim
confirmed: first byte at 48 MiB after one piece; see docs/NATIVE.md and the
§5 corrections, which override §2 where they differ). Implementer: one
trusted agent working through the tasks in order. Read AGENTS.md first: every
hard rule there still applies (comment quota, judicious tests, check.sh,
localhost-only tests, no copied Node backend code).

## 0. Why

The qBittorrent backend can't match the Node app's responsiveness. Node's
WebTorrent drives the piece picker from the reader: `file.createReadStream`
raises the priority of the range from the read position onward
(`webtorrent/lib/file-iterator.js:32`). It marks the next 1–2 pieces as
critical (`:60`), and critical pieces are requested in "hotswap" mode, which
takes blocks away from slow peers (`webtorrent/lib/torrent.js:1752`). The
qBittorrent Web API only offers file priorities plus `sequentialDownload`
(docs/QBITTORRENT.md §4, "Streaming order is best-effort"). As a result:

- cold start waits on whichever peer holds the head piece,
- a seek waits until the sequential cursor reaches the new position,
- a read far into the file (MKV cues, an MP4 `moov` atom at the end) can wait
  for almost the whole file.

**librqbit** (Rust, crate `librqbit`, latest stable **9.1.0**, 2026-10-29) has
reader-driven streaming: `ManagedTorrent::stream(file_id) -> FileStream`
(`AsyncRead + AsyncSeek`). Each live `FileStream` puts the next 32 MiB from
its position at the front of the piece picker
(`src/torrent_state/streaming.rs`, `PER_STREAM_BUF_DEFAULT`,
`iter_next_pieces`, used as `priority_pieces` in `live/mod.rs`). Seeking moves
that window, and dropping the stream releases it. This is the behaviour we
lost.

We add librqbit as a second backend, `backend.kind = "native"`, embedded in
the process. qBittorrent stays as a supported backend.

## 1. Facts already checked (librqbit 9.1.0 source)

Re-verify each one in T10.0; the source was read, not run.

| Topic | Fact |
|---|---|
| Versions | `edition = 2024`; depends on `reqwest 0.13`, `tokio 1`, `axum 0.8` (optional), `sqlx 0.9` (optional, `postgres` feature only). Compatible with our graph. |
| Features | default = `default-tls` (native-tls) + `http-api-client`. Use `default-features = false, features = ["rust-tls"]`. That pulls in `aws-lc-rs` for SHA-1 (via `sha1-ring`), not the `ring` crate. Recorded in CONTEXT decision 19. |
| Session | `Session::new_with_opts(default_output_folder, SessionOptions) -> Arc<Session>` (async). Relevant `SessionOptions` fields: `dht: Option<DhtSessionConfig>` (None disables), `disable_trackers`, `fastresume`, `persistence: Option<SessionPersistenceConfig>`, `listen: Option<ListenerOptions>` (`listen_addr`, `enable_upnp_port_forwarding`, `mode` TcpOnly by default), `disable_local_service_discovery`, `peer_limit`, `ratelimits`, `trackers: HashSet<Url>`, `runtime_worker_threads`, `client_name_and_version`, `cancellation_token`. `Session::stop().await` shuts down. |
| Add | `session.add_torrent(AddTorrent::from_url(magnet) / AddTorrent::from_bytes(bytes), Some(AddTorrentOptions))`. **A magnet add blocks until metadata is resolved** (`resolve_magnet` inside `add_torrent_internal`) and fails right away with "no known way to resolve peers" when there is no DHT, no trackers and no `initial_peers`. Options: `paused`, `only_files: Option<Vec<usize>>`, `overwrite`, `list_only`, `output_folder`, `trackers`, `initial_peers`, `peer_opts`. `list_only = true` returns `AddTorrentResponse::ListOnly(ListOnlyResponse { info_hash, info, torrent_bytes, seen_peers, .. })` without adding anything. |
| Layout | With `output_folder` unset, a multi-file torrent goes into `<default>/<info.name>/…` and a single-file torrent into `<default>/<file>`. Files sit at `output_folder/<path inside the torrent>`, **without** the root name. |
| Control | `session.get(TorrentIdOrHash::Hash(id20))`, `session.pause(&h)`, `session.unpause(&h)`, `session.update_only_files(&h, &HashSet<usize>)` (fails while `Initializing`), `session.delete(TorrentIdOrHash, delete_files)`. |
| Status | `handle.stats() -> TorrentStats { state: Initializing{..}\|Live\|Paused\|Error, file_progress: Vec<u64>, error, progress_bytes, total_bytes, finished, live: Option<LiveStats { snapshot.peer_stats, download_speed, .. }> }`. `handle.with_metadata(\|m\| m.torrent_bytes.clone())` gives the export bytes. |
| Piece map | `with_chunk_tracker` is `pub(crate)`, so **no public piece bitmap**. Readability comes from the stream itself. |
| Streaming | `handle.clone().stream(file_id).await -> anyhow::Result<FileStream>` waits for initialization, then works in Live or Paused state. A `poll_read` on a missing piece registers a waker and returns `Pending`; it is woken when that piece completes. Seek is `AsyncSeek`. **Each `FileStream` holds one permit of a session-wide semaphore** sized by `runtime_worker_threads` (default 8). With 8 open streams, a 9th `stream()` waits forever. |
| Web seeds | **Not supported** (no BEP 19 / `url-list` code). |

## 2. Design

### 2.1 Trait change (backend/mod.rs)

Add one method to `DownloadBackend`:

```rust
pub type BackendStream = Pin<Box<dyn tokio::io::AsyncRead + Send>>;

fn open_stream(
    &self,
    r: &BackendRef,
    f: &ChosenFile,
    start: u64,
) -> impl Future<Output = Result<Option<BackendStream>, BackendError>> + Send;
```

- `Ok(None)` means "this backend doesn't stream; use the piece-map loop".
  qBittorrent and the default `FakeBackend` return `Ok(None)`. That keeps a
  single source of truth, so **don't** add a matching `Capabilities` flag.
- `Ok(Some(s))` is positioned at `start` and yields bytes in order, waiting
  inside the backend for missing data.
- `AnyBackend` delegates as usual. `Capabilities` is unchanged.

### 2.2 Service (service/streaming.rs)

In `spawn_backend_producer`, call `backend.open_stream(..)` first:

- `None` → the existing `backend_producer` loop, unchanged.
- `Some(stream)` → a new `stream_producer` that reads `CHUNK`-sized buffers
  until `end` (send exactly `end - start + 1` bytes, then stop), using the
  same `send_chunk`, the same `closing()` and `sender.closed()` exits, and the
  same final `mark_complete_if_backend_done`.
- **Watchdog:** a pending read can last forever (torrent removed or stopped
  underneath it). Run the read inside `tokio::select!` against
  `sender.closed()` and a `MAX_BACKOFF` ticker. On each tick with no progress
  since the last one, run the same status check the piece loop does:
  hash gone → `clear_ready` + "torrent stopped"; stopped for
  `STOPPED_GRACE` → the same. **Extract that block from `backend_producer`
  into one helper used by both producers.** Don't duplicate it.
- A read error → `send_chunk(Err(..))` as today. EOF before `end` → error
  "stream ended early" (the `PlayStream` length check also catches it).
- The direct-file path (`spawn_direct_producer`, complete files) is
  untouched.

Don't change anything about ensure, metadata wait, select, admission, the
mutation lock, eviction or prefetch. The new backend has to fit the existing
contract.

### 2.3 `backend/native.rs`: `NativeBackend`

One new file, which is justified: it's a new backend, like `qbittorrent.rs`.

```rust
pub struct NativeBackend { session: Arc<Session>, cache_dir: PathBuf, default_trackers: Vec<Url>, resolving: Mutex<HashMap<InfoHash, Resolving>> }
pub struct NativeOptions { listen_port: u16, dht: bool, upnp: bool, max_streams: NonZeroUsize, state_dir: PathBuf, cache_dir: PathBuf }
impl NativeBackend {
    pub async fn start(opts: NativeOptions) -> Result<Self, BackendError>;
    pub async fn shutdown(&self);   // session.stop()
}
```

`Resolving` is an enum over a magnet-resolution task (`JoinHandle`) and its
failure (`Failed(String)`). Don't use `Option` + `bool`.

Session setup:
- default output folder `cache_dir`, `fastresume = true`, JSON persistence
  under `<state_dir>/rqbit/`, and DHT persistence under the same directory
  (check the `DhtSessionConfig` fields in T10.0).
- `listen_addr = 0.0.0.0:<listen_port>` (tests: `127.0.0.1:0`), UPnP from
  config, LSD disabled.
- `runtime_worker_threads = max_streams` (default 64) because of the
  semaphore fact in §1.
- `client_name_and_version = "stremio-debrief <version>"`.

Trait mapping:

| Method | Behaviour |
|---|---|
| `ensure(t, File(bytes))` | If `session.get(hash)` exists → Ok. Otherwise `add_torrent(from_bytes, { paused: true, overwrite: true, output_folder: folder_for(layout), trackers: t.trackers + default trackers unless private })`. `folder_for`: single file → `cache_dir/<hash>`, multi-file → `cache_dir/<hash>/<root name from our parsed layout>`, which keeps the P3 layout `<cacheDir>/<hash>/<RelPath>`. Parse the bytes with our `core::torrent::parse_torrent_file` to get the layout; don't trust librqbit's view of paths. |
| `ensure(t, Magnet)` | If added or resolving → Ok. Otherwise spawn a task: `add_torrent(magnet built from TorrentRef, { list_only: true, trackers })` → `torrent_bytes` + `seen_peers` → the same add as above with `initial_peers = seen_peers`. On failure, store `Resolving::Failed`. Return Ok right away (the service's 90 s metadata timeout keeps working). |
| `metadata(r)` | Resolving → `Pending`. Failed → `Unavailable(msg)`. Added → `Ready(layout)` parsed from `torrent_bytes` with our parser; a `RelPath` failure → `UnsafePath`. While `Initializing` (hash check of existing data) also return `Ready`; the phase shows up through `status()`. Unknown → `NotFound`. |
| `export(r)` | `with_metadata(torrent_bytes)`. |
| `select(r, files)` | Wait out `Initializing` (`wait_until_initialized`, bounded at 10 s → `Unavailable`). `only_files := current ∪ files` (widen only; current = `handle.only_files()`, treat `None` as "nothing selected" because we always add paused and select explicitly; **verify** in T10.0). Then `update_only_files` and `unpause` if paused. |
| `deselect(r, files)` | `only_files := current \ files`; `update_only_files`. |
| `availability(r, f)` | `file_progress[idx] == len` → `Complete`, else `Opaque { done: false }`. Unknown → `NotFound`. |
| `locate(r, f)` | `LocalPath(cache_dir/<hash>/<f.path>)`. |
| `open_stream(r, f, start)` | `handle.stream(idx)` with a bounded wait (10 s; the semaphore is the risk) → `seek(Start(start))` → `Some(Box::pin(stream))`. Map anyhow errors to `Unavailable`; unknown hash → `NotFound`. |
| `status()` | One `BackendTorrentStatus` per torrent in the session (all of them are ours). Phase: resolving → `Metadata`, `Initializing` → `Verifying`, otherwise `Ready`. `stopped = state == Paused`. Peers from `live.snapshot.peer_stats` (connected peers), speed from `live.download_speed` converted to bytes/s. Files: `selected = only_files contains idx`, `downloaded = file_progress[idx]`, `done = downloaded == len`. Resolving magnets also get an entry with `phase: Metadata` and no files. |
| `stop(r)` | `session.pause`. Already paused → Ok. |
| `remove(r, delete)` | Abort and forget a resolving task. Then `session.delete(hash, delete)` (absent → still continue). Then the same safe `<cacheDir>/<hash>` cleanup as QBITTORRENT.md §1.3. **Move that cleanup function from `qbittorrent.rs` into `backend/mod.rs`** and call it from both backends. |

Ownership rules (category, `ForeignTorrent`) don't apply: the session holds
only our torrents. `ForeignTorrent` is never returned by this backend.

### 2.4 Config (config.rs)

- `RawBackend.url` becomes `Option<String>`. Add `listen_port: Option<u16>`,
  `dht: Option<bool>`, `upnp: Option<bool>`, `max_streams: Option<u32>`.
- `BackendConfig` gains `Native { listen_port: u16 (default 4240), dht: bool
  (default true), upnp: bool (default false), max_streams: NonZeroUsize
  (default 64) }`.
- `kind = "qbittorrent"` requires `url` and rejects native-only keys (they go
  through the existing "ignored key" warning). `kind = "native"` warns on
  `url`/`username`/`passwordFile`/`category` and ignores them. Any other kind
  → `Invalid("backend.kind")`.
- Make the warning logic one match over the parsed kind, not two code paths
  that check keys again.

### 2.5 main.rs

Build `AnyBackend::Native(NativeBackend::start(..).await?)` for the native
kind. On graceful shutdown, after `Debrief::shutdown()`, call
`backend.shutdown()` if native. Give `AnyBackend` an inherent
`async fn shutdown(&self)` that is a no-op for qBittorrent.

### 2.6 Known behaviour differences (record them in PARITY §1.2)

- **D13** The native backend ignores web seeds (`ws=` / `url-list`); librqbit
  doesn't support BEP 19. Node did. Log the ignored web seeds once per add at
  `debug`.
- **D5** Extend it: with the native backend, peers, speed and the
  metadata/verifying states come from librqbit.
- **D7** Applies only to qBittorrent.

## 3. Tasks (in order)

Each task ends with `nix develop -c scripts/check.sh` green and a STATUS.md
update.

### T10.0 Spike: verify §1 (no repo changes except docs)

In a scratch crate **outside the repo** (`/tmp/rqbit-spike`, deleted
afterwards), depending on `librqbit = { version = "=9.1.0", default-features =
false, features = ["rust-tls"] }`, with only self-generated data on
127.0.0.1, DHT off, LSD off, UPnP off:

1. It builds inside `nix develop` (ring + aws-lc side by side; note anything
   the flake needs, such as `cmake`/`perl` or `bindgenHook`).
2. Seeder session A has the data and the `.torrent`; leecher session B adds
   the **magnet** with `list_only` and `initial_peers = [A]`. Confirm
   `torrent_bytes` round-trips through our `parse_torrent_file` with the same
   info hash. Also try it through a local tracker URL (T10.3 needs this).
3. Add with `paused: true` and an explicit `output_folder`. Check the
   single-file and multi-file paths on disk match §2.3 `folder_for`. Check
   `only_files()` after a paused add with `only_files: None` (is it `None` =
   all?). If a paused torrent with `None` downloads everything on unpause, add
   with `only_files: Some(vec![])` instead, or with the first selected file at
   select time; record which one works.
4. `update_only_files` while Live, widening and narrowing.
5. Throttle A's upload (session `ratelimits`) to ~1 MiB/s on a 64 MiB file
   with 256 KiB pieces. Open a `FileStream` at 48 MiB and measure the time to
   the first byte and how much was downloaded by then. Do the same at 0. This
   is the core claim; if it fails, **stop and report**.
6. What a pending `poll_read` does when the torrent is paused, and when it is
   deleted (error or hang?). Confirm the semaphore behaviour with
   `runtime_worker_threads = 2` and 3 streams.
7. `session.delete(.., true)` leaves which directories behind; fastresume and
   persistence across a session restart (stop, start, torrent back, no full
   re-hash).

Output: `docs/NATIVE.md` in the style of `docs/QBITTORRENT.md`: "Verified
against librqbit 9.1.0 on <date>", with every fact from §1 confirmed or
corrected, and the measurements from step 5. If any finding contradicts §2,
**stop and report to the orchestrator/owner before coding.**

### T10.1 Docs and dependency (orchestrator approval already given)

- `Cargo.toml`: `librqbit = { version = "=9.1.0", default-features = false,
  features = ["rust-tls"] }` and `librqbit-core = "=9.1.0"` (for `Id20`, which
  `librqbit` does not re-export).
- CONTEXT.md: decision 19 (native backend via librqbit, the reason from §0,
  qBittorrent kept, D7 is qBittorrent-only) and an update to decision 4's
  "MVP: qBittorrent only".
- ARCHITECTURE.md: §2 layout (`backend/native.rs`), §3 dependency rows (note
  `aws-lc-rs` for SHA-1, not the `ring` crate, and that the trait now exposes a
  `tokio::io::AsyncRead`), §5.2 the `open_stream` method and
  `AnyBackend::Native`, §5.5 the stream producer.
- PARITY.md: D5/D7/D13 as in §2.6. Add a new rule anchor **`S-STREAM`** in §3.5:
  "With a streaming backend, a read at offset X is served as soon as the
  pieces covering X arrive; it doesn't wait for earlier pieces." Add catalogue
  rows for the tests in T10.3.
- flake.nix: whatever T10.0 found necessary.

### T10.2 Trait and service

- `backend/mod.rs`: `BackendStream`, `open_stream`, the `AnyBackend`
  delegation, the shared `<cacheDir>/<hash>` cleanup moved from
  `qbittorrent.rs`.
- `qbittorrent.rs`: `open_stream` → `Ok(None)`; use the moved cleanup.
- `service/streaming.rs`: §2.2 (shared status-check helper, `stream_producer`).
- `tests/it/support/fake_backend.rs`: a scriptable **streaming mode** where
  `open_stream` returns a reader over the temp file that waits (with a
  `Notify`) for the same scripted piece arrival the piece-map mode uses, so
  the two modes are driven identically.
- L2 tests in `tests/it/playback.rs` (names carry anchors; each must catch a
  plausible regression):
  - `s_stream_range_bytes_exact`: ranged GETs (start, middle, last byte)
    return exactly the requested bytes in streaming mode. Catches off-by-one
    and over-read past `end`.
  - `s_stream_client_disconnect_releases_reader`: dropping the response
    releases the read guard (pause succeeds afterwards). Catches a leaked
    guard or stream.
  - `s_stream_torrent_removed_mid_read`: removing the torrent while the read
    is pending ends the body with an error within ~`MAX_BACKOFF` +
    `STOPPED_GRACE`. Catches a missing watchdog (hang).
  - `s_stream_shutdown_ends_pending_read`: `Debrief::shutdown` finishes while
    a read is pending. Catches a shutdown hang.
  Don't duplicate the existing piece-map tests; these only cover what's new.

### T10.3 `NativeBackend`

- `src/backend/native.rs` per §2.3.
- Unit tests (inline, only where logic is ours): `folder_for` single versus
  multi-file, and the stats → `BackendTorrentStatus` mapping if it's a pure
  function (make it one: `fn status_of(stats, only_files, layout, resolving) ->
  BackendTorrentStatus`).
- `tests/it/support/tracker.rs`: a minimal HTTP tracker on 127.0.0.1 (axum,
  `/announce` → bencoded `interval` + compact `peers` from a shared list).
  Use it so the backend under test finds the seeder **without** any test hook
  in production code. Seeder: a second in-process librqbit `Session` (DHT
  off, LSD off, listen on 127.0.0.1:0, optional upload limit) built by
  `tests/it/support/native.rs`. Keep both in the existing `support/` module.
  New files: tracker and seeder harness, the same pattern as `web_seed.rs` /
  `qbit.rs`.
- `tests/it/native.rs` (add `mod native;` to `tests/it/main.rs`). Use the
  multi-thread tokio flavour. Mark tests `#[ignore]` only if they take more
  than about 5 s:
  - `l3_native_round_trip`: `.torrent` add → metadata → select → bytes via
    `open_stream` equal the source → `status` shows done → `stop` → `remove(true)`
    leaves no `<cacheDir>/<hash>`. The qBittorrent L3 analogue.
  - `l3_native_magnet_metadata`: magnet with a tracker → `Pending` → `Ready`,
    `export` parses to the same hash. Plus `remove` while resolving aborts it.
  - `s_stream_native_seek_first_byte`: **the regression test for the user's
    complaint.** Seeder throttled; a read at ~75% of a 64 MiB file gets its
    first byte before the leecher has downloaded more than a small fraction
    (for example, under 25% of the file), with a generous wall-clock bound.
    Use the numbers measured in T10.0 to set thresholds that aren't flaky.
  - `l3_native_restart_resumes`: stop the backend, start a new one on the
    same state directory, and the torrent is back with its progress and no
    re-download.
- Service-level check: run the existing L2 playback flow once over
  `NativeBackend` (`l3_native_play_through_service`): a signed play link →
  200/206 with correct bytes through the full HTTP stack.

### T10.4 Config, main, Nix

- `config.rs` per §2.4. Tests: native defaults; a native kind with a qbit key
  → warning (extend the existing ignored-key test style), an unknown kind
  rejected, qbittorrent without `url` rejected. Only add a test if no existing
  one already covers it.
- `main.rs` per §2.5.
- `nix/module.nix`: `backend = mkOption { type = enum ["native"
  "qbittorrent"]; default = "native"; }`, `native.listenPort` (default 4240),
  `native.dht` (true), `native.upnp` (false). `openFirewall` opens
  `listenPort` (TCP, and UDP if DHT is on and uses the same port; check in
  T10.0). The qbittorrent assertions, credentials and `After=` apply only when
  `backend = "qbittorrent"`. The shared-group requirement is qbittorrent-only.
  Update `nix/module-check.nix` to evaluate both.
- README: the native backend becomes the recommended setup; qBittorrent stays
  documented as an alternative with the streaming caveat.

### T10.5 Review and wrap-up

- AGENTS.md §6 checklist over the whole diff.
- `cargo test --test it -- --ignored` in `nix develop` (the qBittorrent L3 and
  parity suites must still pass; the known L3 flake is in STATUS).
- STATUS.md: T10.0–T10.5 rows; move the "Head-of-file pieces …" known issue to
  "qBittorrent backend only".
- Report: what was measured (T10.0 step 5 numbers, before and after), the
  deviations from this plan, and any open questions.

## 4. Out of scope and open questions for the owner

- **Manual check on the TV** (PARITY §7.6): only with Creative Commons media
  and the owner's consent. Ask; don't run it.
- Memory: an embedded engine raises RSS above the ~10–20 MB CONTEXT
  estimate. Measure the idle RSS and the RSS while streaming one file in
  T10.3, and report it; no target.
- Seeding/upload limits: keep Node parity (park = pause after idle). Upload
  rate limits are possible later through `SessionOptions.ratelimits`; not now.
- Importing an existing qBittorrent-backed cache into the native session isn't
  needed: the on-disk layout is the same, so a native `ensure` with
  `overwrite: true` re-checks existing files. Confirm this in T10.0 step 7.

## 5. Corrections from the T10.0 spike (override §2 where they differ)

Verified results are in docs/NATIVE.md. Where this section and §2 differ, this
section wins.

a. **Session permits.** `runtime_worker_threads` must be `max_streams + 8`
   (headroom), not `max_streams`: the spawner semaphore is shared with piece
   writes, adds and hash checks, and if open streams hold every permit all
   downloads stall (NATIVE.md §7).

b. **`ensure()` file selection.** Add with `paused: true, only_files:
   Some(vec![])`: `None` means all files and downloads everything on unpause.
   `select`/`deselect` treat `only_files() == None` as "all files".

c. **DHT.** Set `port = Some(listen_port)` (one number for TCP and UDP) and
   `persistence.config_filename = <state_dir>/rqbit/dht.json`; never use
   `bootstrap_addrs: Some(vec![])` (dead DHT); disabled DHT is `dht: None`.
   Firewall: open `listenPort` on both TCP and UDP when DHT is on.

d. **Test seeders.** Test seeder sessions must set
   `ListenerOptions.announce_port = Some(actual port)`, or trackers hand out
   4240.

e. **Dependencies.** Also depend on `librqbit-core = { version = "=9.1.0",
   default-features = false, features = ["sha1-ring"] }` (for `Id20`; the
   default feature clashes with librqbit's `sha1-ring`).
   `rust-tls` pulls `aws-lc-rs` for SHA-1, **not** the `ring` crate; the §1
   "ring" sentence and the T10.1 text above are corrected accordingly.

f. **`status()`.** Peers = `live.snapshot.peer_stats.live`; download speed in
   bytes/s = `live.download_speed.as_bytes()` (the `mbps` field is MiB/s).

g. **`deselect` is not instant-stop.** Up to ~1 MiB already requested for a
   deselected file still arrives; tests must not assert an instant freeze.

h. **Restart.** Restart does not restore peers or `initial_peers`;
   `l3_native_restart_resumes` must run against the tracker harness so peers
   return via the tracker. Persistence keeps
   trackers/output/`only_files`/`is_paused`. `Session::delete(true)` leaves an
   empty `<cacheDir>/<hash>` for multi-file torrents, so the shared cleanup is
   still needed.

i. **Pending reads.** A pending `poll_read` never wakes on pause or delete
   (confirmed), so the watchdog in §2.2 is required and abandons a read by
   dropping the stream.

j. **T10.0 status.** T10.0 is done: the core claim is confirmed (first byte at
   48 MiB after one piece). The header status is updated accordingly.
