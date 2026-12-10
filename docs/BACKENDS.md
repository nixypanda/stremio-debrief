# Backends

`backend.kind` selects an implementation of `DownloadBackend`
(`src/infra/backends/mod.rs`), dispatched statically through `AnyBackend`. The trait
is the contract; this file records what the code can't say.

Both backends keep files at `<cacheDir>/<infohash>/<torrent-relative path>`.

| | `native` (librqbit, in-process) | `qbittorrent` (external WebUI API) |
|---|---|---|
| Bytes reach the player | `open_stream`: reader-driven, no disk polling | `locate` then read the file, waiting on piece states |
| Piece ordering | The reader puts the next 32 MiB from the read position at the front of the picker; seeks move the window | `sequentialDownload` plus file priorities: best-effort, a read far ahead waits for the cursor |
| Web seeds (BEP 19) | not supported (ignored, logged at `debug`) | supported |
| Foreign torrents | none exist (own session) | refused (below) |

## qBittorrent

Targets qBittorrent 5.x (verified on 5.3.1, WebAPI 2.16.2). 4.x needs only the
`pause`/`resume` endpoint names and is best-effort.

### Safety rules

1. **Only touch torrents we own.** Add with `category=stremio-debrief` and the
   same tag; ownership means the category is exactly that. Before every mutation
   (select, deselect, stop, remove, start, addTrackers, addWebSeeds) re-read
   `/torrents/info` for the hash and require ownership, otherwise return
   `ForeignTorrent` (HTTP 502) and send nothing. `status()` also filters
   client-side. The same instance usually serves the *arr stack.
2. **Never adopt a foreign torrent.** If the hash already exists outside our
   category, refuse. If it exists in ours, `ensure` is idempotent only when its
   `save_path` is `<cacheDir>/<hash>`; otherwise it fails with `Unavailable` and
   touches nothing. A `409` on add doesn't say whose torrent it is.
3. **Save path per torrent:** `savepath=<cacheDir>/<hash>`, `autoTMM=false`,
   `contentLayout=Original`.
4. **Deleting data:** `deleteFiles=true` only when `save_path` is
   `<cacheDir>/<hash>`; otherwise `deleteFiles=false`. Afterwards remove the
   leftover `<cacheDir>/<hash>` directory only if it is a real directory (not a
   symlink) whose canonical path equals `canonical(cacheDir)/<hash>`. Cleanup
   failure is logged, not fatal; removing an absent torrent still cleans up.
5. **If anything fails after a successful add**, remove what we added
   (`deleteFiles=false`) before returning the error.
6. **Per-torrent overrides on every add:** `useDownloadPath=false`,
   `ratioLimit=-1`, `seedingTimeLimit=-1`, `inactiveSeedingTimeLimit=-1`.
   `incomplete_files_ext` is tolerated (`locate` also tries `<path>.!qB`).
   `temp_path_enabled`, global share limits and `preallocate_all` are instance
   settings the deployment must keep off (GUIDE §qBittorrent).
7. Credentials: URL, username and a runtime password file (never in the Nix
   store). With localhost auth bypass, login can be skipped.

### API facts that bit us

- **Session:** login is `POST /auth/login` (204 + cookie `QBT_SID_<port>`; the
  name depends on the port). Keep a cookie jar that replaces the value on every
  `Set-Cookie`. Don't send `Origin`/`Referer`: a mismatched one is 401. A 403
  means log in and retry once. Use `/app/version`, not `webapiVersion`, to
  choose `start`/`stop` (5.x) over `resume`/`pause` (4.x).
- **Add:** multipart `/torrents/add`. For a magnet use `stopped=false` plus
  `stopCondition=MetadataReceived`; a stopped magnet never fetches metadata.
  For a `.torrent` upload, `stopped=true`. `paused=true` is silently ignored in
  5.x. Duplicate is 409, invalid bytes 415. The add is async: poll by hash, and
  use `has_metadata`, not presence in `info`, as the readiness signal.
- **Trackers and web seeds:** `addTrackers` takes newline-separated URLs,
  `addWebSeeds` takes `|`-separated ones. `/torrents/trackers` includes
  pseudo-entries (`** [DHT] **`, …) that must be filtered. Private torrents get
  no extra trackers.
- **Files and pieces:** `/torrents/files` and `/pieceStates` take `hash`
  (singular). `pieceStates` is `[]` before metadata and sometimes while stopped:
  treat empty as unknown. Offsets are computed by `TorrentLayout::new`, never
  trusted from the API.
- **Select:** priority `1` for requested files; when the torrent is *fresh* (no
  file at priority 0) also zero the unrequested ones. Never set priority 7: it
  bypasses libtorrent's sequential order (qBittorrent #6532, #17131, libtorrent
  #4408). Turn on `sequentialDownload` and `firstLastPiecePrio` via the
  `toggle*` endpoints (`hashes` in the form body; read the current flags first).
  After `start`, poll until the state leaves `stopped*`; if `queued*`, force-start.
- **Stop:** async; poll until `stopped*` (a `checking*`, `allocating` or
  `moving` state also counts as accepted).
- **Hash checking:** treat every `checking*`, `allocating` and `moving` state as
  not readable yet (dashboard `verifying`).
- **Export:** `/torrents/export` returns the metainfo for stored `.torrent`s,
  also for magnets once metadata is known.
- **Limits:** torrent-level `progress` counts selected files only. The Web API
  has no piece deadlines, so a slow peer holding the head piece can still stall
  a cold start.
- If `ensure` finds our own magnet stopped without metadata, it starts it.

## Native (librqbit 9.1.0)

One embedded session, state under `<stateDir>/rqbit`, with fastresume on. A
marker file in that directory pins the `cacheDir`; startup refuses a different
one (move `<stateDir>/rqbit` away to re-add the torrents).

- **Session options.** `runtime_worker_threads = maxStreams + 8`: the spawner
  semaphore is shared by streams, adds, hash checks and piece writes, so equal
  to `maxStreams` would freeze everything under a full house of streams. DHT
  port equals the listen port and its state is `<stateDir>/rqbit/dht.json`.
  `connect.peer_opts.max_request_window = 32` blocks (512 KiB per peer) at
  session level, which also covers torrents restored after a restart. Without
  it a cold mid-file read queued behind ~2 MiB of natural-order pieces
  (~1.5 s against 113 ms). Throughput on slow, high-latency links is unmeasured.
- **Add with `only_files: Some(vec![])`**, paused, `overwrite: true`. `None`
  selects everything, and a later unpause would download the whole torrent.
  `overwrite` adopts and rechecks existing files, which is how a reused
  `cacheDir` is recognised.
- **Pending reads never wake on pause or delete.** Every read selects against
  the request being closed, a ticker and shutdown, and is abandoned by dropping
  the stream.
- **Status mapping.** Peers are `live.snapshot.peer_stats.live`; speed is
  `live.download_speed.as_bytes()` (`mbps` is MiB/s, not megabits). A librqbit
  `Error` state counts as stopped so a pending read ends.
- **Narrowing `only_files` isn't instant:** a deselected file can gain about
  1 MiB more because a request window is already queued. **Widening takes about
  5 s** before the new file's first piece arrives. `update_only_files` fails
  while a torrent is initializing.
- **Restart doesn't restore peers**, only trackers, folder, `only_files` and the
  paused flag. A restored torrent needs a tracker or the DHT to find peers.
- **Known limitation:** the fastresume bitfield flushes only every 16 MiB or on
  finish, and not on pause or shutdown, so a partial download restarts from zero
  progress while a finished one resumes exactly. There is no public flush API.
  Owner decision pending on `fastresume=false`.
- **Magnet peer dedup:** a magnet whose only known peer fails the first
  metadata read is never retried by librqbit. The test tracker therefore
  excludes the announcing peer from its own peer list.
- **Dependencies:** `librqbit` with `rust-tls` (SHA-1 via `aws-lc-rs`) plus
  `librqbit-core` for `Id20`, which `librqbit` doesn't re-export;
  `librqbit-core` needs `default-features = false, features = ["sha1-ring"]` or
  two SHA-1 backends clash.
- **Memory:** about 16 MiB RSS idle, about 75 MiB 500 ms into streaming a 16 MiB
  file at 1 MiB/s (in-process with a test seeder; an upper bound).
