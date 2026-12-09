# Native backend (librqbit)

`NativeBackend` (NATIVE-PLAN §2.3) would embed librqbit in this process as
`backend.kind = "native"`, next to the qBittorrent backend
(docs/QBITTORRENT.md).

**Verified against librqbit 9.1.0 on 2026-12-09**, on macOS aarch64, with a
throwaway scratch crate outside the repo (`/tmp/rqbit-spike`, since deleted),
depending on `librqbit = { version = "=9.1.0", default-features = false,
features = ["rust-tls"] }` plus `librqbit-core = "=9.1.0"` (for the `Id20`
type, see §8 of the contradictions below), a path dependency on this crate
(only to run `core::torrent::parse_torrent_file` on round-tripped bytes),
tokio (multi-thread), anyhow and rand. All data was self-generated and served
from 127.0.0.1 only. DHT, LSD and UPnP were off in every session except the
explicit DHT probes in step 8, which used a bootstrap address of
`127.0.0.1:9` and a DHT `ping` to 127.0.0.1. Everything below was re-run for
this document unless a sentence says "source" (read in
`~/.cargo/registry/src/*/librqbit-9.1.0`); the previous agent's logs in the
scratch dir were treated as untrusted and every number here is from a fresh
run on 2026-12-09.

## 1. Facts from NATIVE-PLAN §1: verdicts

| Topic | Verdict |
|---|---|
| Versions | **Confirmed (source).** librqbit 9.1.0 declares `edition = 2024`; deps include `reqwest 0.13`, `tokio 1`; `axum 0.8` is optional (`http-api` feature, off by default); `sqlx 0.9` is optional and only under the `postgres` feature. |
| Features / ring | **Corrected.** Default features are `default-tls` (native-tls) + `http-api-client`, and `default-features = false, features = ["rust-tls"]` builds fine (step 1). But `rust-tls` does **not** pull in the `ring` crate next to our aws-lc: the `sha1-ring` feature of `librqbit-sha1-wrapper` 9.1.0 resolves to `aws-lc-rs` (its `Cargo.toml`: `sha1-ring = ["aws-lc-rs"]`), the same provider family this crate already uses. In the scratch build `cargo tree -i ring` prints nothing for this target; the only "ring" match is `ringbuf`. A `ring 0.17.14` entry sits in the scratch `Cargo.lock` but is not compiled for the aarch64-darwin build. |
| Session | **Confirmed (run + source).** `Session::new_with_opts(default_output_folder, SessionOptions)` is async; `Session::stop().await` shuts a session down (used after every step). All fields named in §1 exist. Additional fields not named in §1: `bind_device_name`, `peer_id`, `connect`, `concurrent_init_limit`, `blocklist_url`, `allowlist_url`. `SessionOptions::default()` has `dht = Some(DhtSessionConfig::default())` (DHT **on**, with persistence) — set `dht: None` to disable. |
| Add / magnet / list_only | **Confirmed (run).** Step 2. A magnet add blocks until metadata resolves; with no DHT, no trackers and no `initial_peers` it fails immediately. `list_only: true` returns `ListOnlyResponse { info_hash, info, torrent_bytes, seen_peers, … }` (source) and adds nothing to the session. |
| Layout | **Confirmed (run).** Step 3. With an explicit `output_folder`, files land at `output_folder/<path inside the torrent>` with no root-name prefix (single- and multi-file). With none, a multi-file torrent goes to `<session default>/<root name>/…` and a single-file torrent to `<session default>/<file>`. |
| Control | **Confirmed (run).** `session.get`, `pause`, `unpause`, `delete` used throughout. `session.update_only_files` fails while `Initializing` with `can't update initializing torrent`. |
| Status | **Confirmed (run + source).** `TorrentStats { state, file_progress, error, progress_bytes, total_bytes, finished, live }` with `state` ∈ `Initializing{paused}` / `Live` / `Paused` / `Error` (source, `torrent_state/stats.rs`). `handle.with_metadata(\|m\| m.torrent_bytes.clone())` exports the `.torrent` bytes (step 2: verified, hash matches our parser). `progress_bytes` counts only *selected* have-bytes: after narrowing in step 4 it read `0` while `file_progress[1]` was 7340032. |
| Piece map | **Confirmed (source).** `ManagedTorrent::with_chunk_tracker` is `pub(crate)` (`torrent_state/mod.rs`), so there is no public piece bitmap; readability has to come from `file_progress` or the stream itself. |
| Streaming | **Confirmed with one correction (run + source).** `handle.stream(file_id).await` waits out initialization, then works in both `Live` and `Paused` state. `poll_read` on a missing piece registers a waker and returns `Pending`; the waker is only woken when that piece completes (source, `torrent_state/streaming.rs` + the single call site in `live/mod.rs`). The 32 MiB lookahead window (`PER_STREAM_BUF_DEFAULT`, `queue()` in the same file) is real. **Correction:** the semaphore behind `stream()` is *shared* with piece writes, torrent adds and initial hash checks, all sized by `runtime_worker_threads` (default 8 when `None`). Holding as many streams as there are permits stalls downloads completely — step 6. |
| Web seeds | **Confirmed (source).** No `url-list` / web-seed code exists in librqbit 9.1.0 or librqbit-core 9.1.0 (grep over both sources: no matches). |

## 2. Step 1: build inside `nix develop`

A clean build (`cargo clean` first) of the scratch crate inside the repo's
unmodified dev shell:

- `cargo build --release` → exit 0, finished in 31.44 s. No flake change was
  needed: the existing shell already provides the system aws-lc
  (`AWS_LC_SYS_SYSTEM_DIR`, `aws-lc` in `buildInputs`) and `pkg-config`, and
  the C compiler comes from the shell's stdenv. `cmake`, `perl` and a
  `bindgenHook` in the *dev shell* were not needed (the package in
  `nix/package.nix` already carries `bindgenHook` + system aws-lc for the
  aws-lc-rs we already depend on; a sandboxed package build with librqbit
  added was **not** tested, because that needs the dependency in the repo).
- `ring` and aws-lc side by side: **aws-lc handled both**. The resolved tree
  contains `aws-lc-rs v1.19.0` (via our `stremio-debrief` reqwest/rustls and
  via librqbit's sha1 wrapper) and `aws-lc-sys v0.47.0`; `cargo tree -i ring`
  is empty for this target (see the table above).
- Scratch `Cargo.lock` resolves to 448 packages (includes the path dependency
  on this crate and the spike harness itself).

## 3. Step 2: magnet metadata via `initial_peers` and via a local tracker

Seeder A (session with the data, `.torrent` made by `create_torrent`, 256 KiB
pieces, 8 MiB single file) listens on `127.0.0.1:<ephemeral>`. Leecher B is a
fresh session with DHT off, LSD off, UPnP off. Times are wall-clock for the
`add_torrent(..., list_only: true)` call.

| Path | Result | Time |
|---|---|---|
| magnet + `initial_peers = [A]` | `ListOnly`, `seen_peers = [A]`, `torrent_bytes` 768 B parses with our `parse_torrent_file` to the **same info hash**; B's session still has no such torrent afterwards (`session.get` → none) | 813 µs |
| magnet, no DHT/tracker/initial_peers | fails immediately: `no known way to resolve peers (no DHT, no trackers, no initial_peers)` | < 1 ms |
| magnet with `tr=http://127.0.0.1:<port>/announce` (tiny tracker: `GET /announce` → bencoded `d8:intervali5e5:peers<compact>e`), no `initial_peers` | works: A announces first, B resolves metadata from A via the tracker, hash round-trips through our parser, nothing added to B | 601 µs |

Two tracker details that matter for T10.3's harness:

- The seeder must announce its *real* port. With `listen_addr = 127.0.0.1:0`
  and `announce_port: None`, a loopback session announces **4240** (the
  tracker's log showed `announce port=4240` for leecher B; source:
  `session.rs` falls back to `4240` when `announce_port()` is `None`, and
  `listen.rs` leaves `announce_port` as `None` for loopback binds). The spike
  seeder set `announce_port = Some(actual_port)` and the tracker recorded the
  correct port. A test seeder on `127.0.0.1:0` without this would be
  unreachable via the tracker.
- The export path also round-trips: `with_metadata(|m| m.torrent_bytes)` on
  the seeder gave 773 B parsing to the same hash with our parser.

## 4. Step 3: paused add, `output_folder`, `only_files`

Seeder A holds a 4 MiB single-file torrent and a two-file torrent
(`root/video.bin` 2 MiB + `root/sub/extra.bin` 2 MiB). Leecher adds paused
with an explicit `output_folder`.

Disk layout (explicit `output_folder`, before any download finishes):

- single-file → `output_folder/single.bin` (full length, 4194304 B, already
  preallocated at paused add).
- multi-file → `output_folder/video.bin`, `output_folder/sub/extra.bin` —
  **no `root/` prefix** (full lengths).
- with no `output_folder` (session default): single → `<default>/single.bin`;
  multi → `<default>/root/video.bin`, `<default>/root/sub/extra.bin`.

So NATIVE-PLAN §2.3's `folder_for` (single → `cache_dir/<hash>`, multi →
`cache_dir/<hash>/<root name>`) reproduces `<cacheDir>/<hash>/<RelPath>` with
an explicit `output_folder` on every add.

`only_files` after a paused add with `only_files: None` is **`None`, meaning
all files**, and unpausing downloads everything (both torrents completed in
full; single-file bytes matched the source). With `only_files: Some(vec![])`
the paused add reports `Some([])`, creates the files at **0 length**, and
unpausing downloads **nothing** (`progress = 0`, `finished = true`) until
`update_only_files({0})` selects a file, which then downloads normally while
Live. **The nothing-selected state is `Some(vec![])`, not `None`.**

One more layout fact: torrent file indices follow the order in the `.torrent`
info (librqbit's `create_torrent` walks the directory in filesystem order —
in step 4 the files were `root/b.bin` at index 0 and `root/a.bin` at index 1,
per our parser, and `file_progress` agreed with that order on disk). Index
mapping must come from our parsed layout, never from assumed sorted order.

## 5. Step 4: `update_only_files` while Live

Two 8 MiB files, seeder upload capped at 1 MiB/s, leecher Live with
`only_files = []`, then widened / narrowed via `session.update_only_files`.
`file_progress` sampled every 500 ms; increments of 524288 B per sample ≈ the
1 MiB/s cap.

- **Widen to `{0,1}`:** works, but the picker downloads **one whole file at a
  time, pieces in order**. File 1 (`a.bin`) went 1310720 → 7340032 B over the
  6 s window while file 0 stayed at 0 the entire time.
- **Narrow to `{0}`** at `file_progress = [0, 7340032]`: the deselected file
  kept receiving pieces for ~1 s (`+500 ms: 7864320`, `+1000 ms: 8388608`,
  i.e. +1 MiB / 4 pieces, completing that file), *then* the selected file
  started and progressed at full rate. Mechanism (source): the per-peer
  request window is 128 blocks (`DEFAULT_PEER_REQUEST_WINDOW`), so several
  pieces' block requests are already outstanding when the set narrows; those
  drain before new acquisitions respect the narrowed set
  (`ChunkTracker::update_only_files` removes deselected not-have pieces from
  `queue_pieces`, but cannot un-send requests). So `deselect` is not
  instant-stop: up to roughly a request-window of pieces for the deselected
  file can still arrive.
- While narrowed, `progress_bytes` reported only selected have-bytes (`0`
  while the deselected file already had 7340032 B) — `file_progress` is the
  per-file truth.
- **While `Initializing`:** `update_only_files` returns the error
  `can't update initializing torrent` (verbatim), matching §2.3's
  wait-it-out plan.

## 6. Step 5: the core claim — stream at 48 MiB

Setup exactly as prescribed: one seeder session with upload capped at
1 MiB/s (`SessionOptions.ratelimits`), a 64 MiB single file, 256 KiB pieces.
Each trial is a **fresh leecher session**: paused add with `only_files =
[0]`, wait initialized, unpause, *then* `stream(0)`, seek, read 1 byte. The
timer starts at the unpause call. The byte read is compared against the
source file at the same offset (all matched). `progress` below is
`stats().progress_bytes` sampled immediately after the read returned;
`progress before unpause` was 0 in every trial.

| Trial | Offset | First byte | progress then | peers |
|---|---|---|---|---|
| 48 MiB run 1 | 48 MiB | 1 ms | 262144 / 67108864 | 1 |
| 48 MiB run 2 | 48 MiB | 1 ms | 262144 / 67108864 | 1 |
| 48 MiB run 3 | 48 MiB | 2 ms | 262144 / 67108864 | 1 |
| 0 run 1 | 0 | 2 ms | 262144 / 67108864 | 1 |
| 0 run 2 | 0 | 2 ms | 262144 / 67108864 | 1 |
| 0 run 3 | 0 | 2 ms | 262144 / 67108864 | 1 |
| read at 0, then seek to 48 MiB | 0 → 48 MiB | 2 ms, then **1503 ms** after the seek | 262144, then **2621440** after the seek | 1 |

**YES: a stream opened at 48 MiB gets its first byte after exactly one piece
(262144 B) has downloaded — same as a stream at 0 — instead of waiting for
the preceding 48 MiB.** The seek variant (the rate limiter's burst already
spent on the first window) is the non-burst data point: 1503 ms to the piece
at 48 MiB, with 2.5 MiB downloaded in total.

Caveat on the 1–2 ms numbers: the limiter is governor's
`Quota::per_second(bps)` (`limits.rs`), whose first quota-worth of bytes is
not delayed, so a fresh leecher's first piece arrives in ~1 ms at a nominal
1 MiB/s cap. That inflates the *speed* of the first byte, not its *position*:
`poll_read` only returns data once the piece covering the stream position is
have (source, `streaming.rs`), the byte matched the source at 48 MiB, and
total progress at that moment was exactly the one piece. The seek variant
shows the claim without the burst.

## 7. Step 6: pending reads under pause/delete; the stream semaphore

Seeder upload capped at 128 KiB/s, 64 MiB file. In each sub-test a
`FileStream` is seeked to 48 MiB, unpaused, and a 1-byte read is left pending
in a spawned task.

- **Pause:** `session.pause` returned in 0 ms; the read was **still pending
  3 s after the pause** (no error, no completion). After `unpause`, the same
  pending read completed with 1 byte in 1011 ms once the piece arrived
  (`progress = 262144`). A pending read therefore survives pause/unpause
  unchanged and resumes — but nothing wakes it while paused.
- **Delete:** `session.delete(hash, false)` returned in 0 ms and
  `session.get(hash)` was gone, but the pending read was **still pending 5 s
  later** — no error, no completion. Source explains why: the only wake-up
  path is `wake_streams_on_piece_completed`, and a deleted torrent never
  completes another piece. The read ends only when the stream itself is
  dropped (the §2.2 watchdog must abandon it by dropping, which also releases
  the semaphore permit below). `session.delete` itself never blocks on it.
- **Semaphore:** with `runtime_worker_threads = 2`, streams 1 and 2 open
  immediately; a 3rd `stream()` does not return within 1 s (timeout), and
  succeeds within 5 s after one stream is dropped. Confirmed as §1 says.
- **The correction:** that semaphore is not stream-only. With
  `runtime_worker_threads = 1` and **one** stream held open, a read at
  offset 0 did not complete within 5 s and `progress` stayed 0; dropping the
  stream let the whole 4 MiB file download within 500 ms. With
  `runtime_worker_threads = 2` and **two** streams held open, both reads
  timed out at 5 s with `progress = 0`; dropping both → full download within
  500 ms. Source: the same `BlockingSpawner` semaphore gates stream permits
  (`streaming.rs:351`), `block_in_place_with_semaphore` around the piece
  write-to-disk path (`live/mod.rs`), the initial hash check and file-length
  fixups (`initializing.rs`), and is held for the whole add
  (`session.rs`, `_permit` in `add_torrent_internal`). **If open streams hold
  every permit, no piece can be written, no torrent can finish initializing,
  and no new torrent can be added — everything waits for a stream to drop.**

## 8. Step 7: delete leftovers, fastresume/persistence, overwrite import

- **`session.delete(.., true)` leftovers.** Single-file torrent with explicit
  `output_folder = <work>/delete-out`: after delete, `delete-out` **does not
  exist at all** (files and the folder are gone). Multi-file torrent with
  `output_folder = <cache>/<hash>/root`: after delete, `<cache>/<hash>/root`
  is gone but **`<cache>/<hash>` remains as an empty directory**. With JSON
  persistence on, the state dir went from
  `[<hash>.bitv, <hash>.torrent, session.json]` to just `session.json`
  containing `{"torrents":{}}` — delete removes the per-torrent persistence
  files too, so a deleted torrent does not resurrect on restart. The §2.3
  post-delete `<cacheDir>/<hash>` cleanup is still needed for the empty-dir
  case.
- **Persistence + fastresume.** JSON persistence
  (`SessionPersistenceConfig::Json { folder }`) under a state dir writes
  `session.json`, `<infohash>.torrent`, and (with `fastresume = true`)
  `<infohash>.bitv` (64 B for a 512-piece file). `session.json` content for one
  torrent:
  `{"torrents":{"0":{"info_hash":"…","trackers":[],"output_folder":"…","only_files":[0],"is_paused":true}}}` — note: trackers, output folder, only-files and paused flag persist; **peers and `initial_peers` do not**.
- **Restart.** New session on the same state dir: the torrent is back inside
  the `new_with_opts` call (6 ms), starts `Initializing`, and reaches
  `Paused` with the exact pre-restart progress (25165824 B of 128 MiB) in
  **3 ms with fastresume** vs **86 ms without** (full hash check of the
  128 MiB / 512-piece file, page-cached). Fastresume still validates at
  least one piece per file before trusting the bitfield (source,
  `initializing.rs`), but it is not a full re-hash in practice. A restored
  torrent that was paused stays paused.
- **Restored torrents have no peers.** After restart, unpausing the restored
  torrent (no trackers, DHT off, no initial peers re-supplied) left
  `progress` unchanged after 3 s with `live` peer count 0. Resuming a
  download after restart depends on persisted trackers / DHT; there is no
  `add_peer`-style API on a session or handle (grep: none), so an
  `initial_peers`-only torrent cannot be re-peered without removing and
  re-adding it.
- **Overwrite import (adopting foreign data).** Paused add with
  `overwrite: true` over a complete data folder written by a *different*
  session (32 MiB file): reports `finished = true`, `progress = 33554432 /
  33554432` after initialization — the re-check recognizes the data. With one
  byte flipped in the copy: `progress = 33292288 / 33554432`, exactly one
  256 KiB piece short. This is the §4 "adopt a qBittorrent cache" path; it
  works as hoped.

## 9. Step 8: DHT, listeners, stats

- **`DhtSessionConfig`** fields (source + run): `bootstrap_addrs:
  Option<Vec<String>>`, `port: Option<u16>`, `persistence:
  Option<DhtPersistenceConfig>`. `DhtPersistenceConfig` (in librqbit-dht)
  has `dump_interval: Option<Duration>` (docs say default 60 s) and
  `config_filename: Option<PathBuf>` (docs: OS-specific default if `None`).
- **DHT persistence location.** With `config_filename: None` the default is
  `ProjectDirs::from("com", "rqbit", "dht").cache_dir()/dht.json` via the
  `directories` crate (source, librqbit-dht `persistence.rs` +
  librqbit-core `directories.rs`) — i.e. the OS cache dir, **not** any state
  dir we choose. With an explicit `config_filename` under our control the
  file is honored as-is: a probe with `port: None`, dump every 200 ms,
  wrote `dht.json` whose `addr` field was `"0.0.0.0:62103"`, and a second
  session on the same file reused **the same port 62103** (stable across
  restart). Port priority (source): explicit `port` → port stored in
  `dht.json` → random. The DHT bind IP comes only from
  `SessionOptions::ipv4_only` (`0.0.0.0` if true, `[::]` otherwise), **not**
  from `ListenerOptions.listen_addr`.
- **Empty bootstrap quirk.** `bootstrap_addrs: Some(vec![])` produces a
  session that starts in 1 ms but whose DHT worker exits: no reply to a DHT
  `ping` after 300 ms + 1 s timeout, and the UDP port is free afterwards
  (re-run twice). Production should use `dht: None` (off) or `None`
  bootstrap (built-in defaults), never `Some(vec![])`.
- **DHT and TCP can share the numeric port.** With DHT `port: Some(p)` and
  `ListenerOptions` TCP on `127.0.0.1:p`: session starts, a second TCP bind
  on `p` fails `AddrInUse`, a second UDP bind on `0.0.0.0:p` fails
  `AddrInUse` (i.e. DHT holds the UDP side), and a DHT `ping` to `p` gets a
  59-byte reply. TCP and UDP are distinct sockets, so one firewall port
  number works for both — **but only if the DHT port is set explicitly**;
  left unset it is the persisted/random port above.
- **`ListenerOptions`** fields (source, `listen.rs`): `mode: ListenerMode`
  (`TcpOnly` default, also `UtpOnly` / `TcpAndUtp`), `listen_addr:
  SocketAddr` (default `[::]:0`), `enable_upnp_port_forwarding: bool`
  (default false), `utp_opts: Option<SocketOpts>`, `announce_port:
  Option<u16>`, `ipv4_only: bool` (default false),
  `max_pending_incoming_handshake_checks: usize` (default 256).
- **127.0.0.1 peers need no special options.** Every step above connected
  to and from 127.0.0.1 peers (`initial_peers`, tracker-supplied, and
  incoming loopback connections) with default peer options.
- **`LiveStats.download_speed` unit.** The field is `Speed { mbps: f64 }`
  and, despite the name, the value is **MiB/s**: `as_bytes()` is
  `(mbps * 1024 * 1024) as u64` (source, `stats.rs`; its `Display` even
  prints `MiB/s`). Measured in step 8 at the 1 MiB/s seeder cap:
  `mbps = 0.9804…`, `as_bytes = 1028048` (= 0.9804 × 1048576). Convert to
  bytes/s with `as_bytes()`, never by treating `mbps` as megabits.
- **Connected peer count.** `live.snapshot.peer_stats.live` (also
  `live_tcp`, `live_seeders` were 1 in the same sample). Measured on the
  leecher mid-download: `live = 1, live_tcp = 1, live_seeders = 1`; and 0
  for the peerless restored torrent in step 7.

## Contradictions with NATIVE-PLAN §2

The core claim (§0) holds — step 5 is a clear YES. But §2 needs these changes
before coding:

1. **`runtime_worker_threads = max_streams` (§2.3 session setup) is wrong and
   would stall the backend.** The spawner semaphore is shared between stream
   permits, `add_torrent`, initial hash checks and piece writes (step 6).
   With permits = max_streams, a full house of streams freezes all downloads,
   adds and initializations until a stream drops. It must be
   `max_streams + headroom` (at least +1 so writes can proceed, serializing
   them on the spare permits; more spare permits = more concurrent
   writes/inits). Note the default when the option is `None` is 8, which
   would stall the same way at 8 streams.
2. **`ensure()` must add with `only_files: Some(vec![])`.** The §2.3 table
   lists `paused/overwrite/output_folder/trackers` but omits `only_files`;
   with `None` the paused torrent selects everything and any unpause (before
   an explicit `select`) downloads the whole torrent (step 3). `Some(vec![])`
   is verified to mean nothing-selected (0-length files, no download on
   unpause). §2.3's `select()` treating `None` as nothing-selected then
   becomes only a fallback for torrents restored by other means, and
   `status()` needs a defined meaning for `None` (all files) if it can occur.
3. **DHT session setup (§2.3) must set the port and the persistence file.**
   Set `DhtSessionConfig.port = Some(listen_port)` so DHT and TCP share one
   deterministic numeric port (step 8), and
   `DhtPersistenceConfig.config_filename = <state_dir>/rqbit/dht.json`;
   otherwise the port is random/persisted-in-file and the file lands in the
   OS cache dir outside our state dir. T10.4's firewall rule (open UDP too)
   is only well-defined with the explicit port.
4. **The T10.3 tracker harness needs `announce_port` on the seeder.** A
   loopback seeder on `127.0.0.1:0` with `announce_port: None` announces
   port 4240 to trackers (step 2), so the leecher could never connect to it
   via the tracker. Set `ListenerOptions.announce_port` to the seeder's
   actual listen port (or give the seeder a fixed port).
5. **Dependency list is incomplete.** `Id20` is not re-exported at the
   `librqbit` crate root (lib.rs re-exports `magnet`, `peer_id` and
   `torrent_metainfo`::* from librqbit-core, but not `hash_id::Id20`), and
   constructing `TorrentIdOrHash::Hash` from our hash bytes needs the type.
   The spike therefore depended on `librqbit-core = "=9.1.0"` directly;
   T10.1 should add it (same version) or find an inference-only workaround.
   Also correct the planned CONTEXT note: rust-tls pulls **aws-lc-rs** for
   SHA-1 (feature still named `sha1-ring`), not the `ring` crate (step 1).
6. **`status()` mapping needs the precise fields (§2.3).** Peers =
   `live.snapshot.peer_stats.live`; speed bytes/s =
   `live.download_speed.as_bytes()` (the `mbps` field is MiB/s, step 8).
7. **`deselect()` narrowing is not instant-stop (§2.3 table).** After
   narrowing while Live, the deselected file gained a further ~1 MiB in the
   observed run before the selected file started, because up to a 128-block
   request window of pieces is already acquired/requested (step 4). Tests
   must not assert the deselected file freezes immediately.
8. **Restart does not restore peers (§2.3 `ensure`, T10.3 restart test).**
   Persistence keeps trackers/output/only_files/is_paused but not
   `initial_peers` or connected peers (steps 7–8); a restored Live torrent
   with no reachable tracker/DHT sits at 0 peers, and there is no API to
   inject a peer into an existing torrent. `l3_native_restart_resumes`
   should restart against the tracker harness (or assert peers return via
   tracker), not assume downloads resume unaided.

No contradiction was found with §2.2's watchdog design: step 6 confirms a
pending read never wakes on pause or delete, so the `tokio::select!`
against `sender.closed()`/tickers and abandoning the read by dropping the
stream is required, exactly as §2.2 plans. Likewise §2.3's `folder_for`,
overwrite-import adoption (step 7) and `update_only_files`-fails-while-
`Initializing` (step 4) all match §2 as written.

## Findings during implementation (T10.3)

a. **Bitfield flush threshold.** The fastresume bitfield (`.bitv`) is flushed
to disk only after every 16 MiB of downloaded data
(`FLUSH_BITV_EVERY_BYTES` in `torrent_state/live/mod.rs`) or when the
torrent finishes downloading. Pause and session shutdown do not flush it,
and `flush_have_pieces` is not public. An all-zero bitfield passes
`validate_fastresume` without a recheck, so after a restart a partially
downloaded torrent reports 0 progress and re-downloads the pieces it
already had, while a finished torrent resumes exactly. No code change was
made for this; the owner decides whether to accept it or work around it
(no public flush API exists).
b. **Widening while live.** Widening `only_files` on a live torrent took
~5 s for the newly selected file's first piece to arrive, measured both by
a stream read and by status polling.
c. **Magnet peer dedup.** A magnet whose only known peer fails the first
metadata read is never retried by librqbit (address dedup in
`dht_utils`). The test tracker harness must therefore not hand a seeder
its own address: it excludes the announcing peer (by announced port) from
the returned peer list. Without the exclusion the magnet L3 test failed
6 of 30 runs.
d. **Restart test shape.** Because of (a), `l3_native_restart_resumes`
uses a finished 16 MiB torrent (the finish flush is deterministic) rather
than a partial download.
e. **Peer request window capped at 32 blocks.** librqbit's default reserves
a peer's whole request window (128 blocks of 16 KiB = 2 MiB) from the
natural piece queue in the gap between our unpause and stream registration,
so a cold mid/tail read queues behind the natural-order pieces (~1.5 s at
1 MiB/s in the benchmark; 113 ms with the cap). The cap is set at session
level (`SessionOptions.connect.peer_opts.max_request_window = Some(32)`),
so fresh adds, magnet resolution and torrents restored after a restart
all get it; a per-add cap would miss restored torrents, which librqbit
restores with the session defaults. Tradeoff: per-peer in-flight
data is capped at 512 KiB, so one peer on a 100 ms link tops out near
5 MiB/s; the real-swarm throughput impact is unmeasured (to be checked
with a CC torrent run).

## Memory measurement (T10.3)

Measured in-process (the test binary also hosts a seeder session, so the
streaming figure is an upper bound, not backend-only): idle after start
~16 MiB RSS; ~75 MiB RSS 500 ms into streaming a 16 MiB file at 1 MiB/s.
Not measured with 64 open streams.
