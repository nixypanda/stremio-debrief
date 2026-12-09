# qBittorrent backend (MVP)

`QbitBackend` implements `DownloadBackend` (ARCHITECTURE §5.2) over the
qBittorrent WebUI API v2. Target: **qBittorrent 5.x** (the version on the
target host). Version 4.x support is optional and only needs the
pause/resume aliases noted below.

**Verified against qBittorrent v5.3.1** (WebAPI **2.16.2**, libtorrent 2.1.3,
Qt 6.12.0, Boost 1.91.0) on macOS aarch64 on **2026-12-09**, with a throwaway
profile, two loopback-only instances and self-generated data. Everything below
was checked live unless a sentence says otherwise; anything not checked is
called out in place.

## 1. Ownership and safety rules

1. **Only touch torrents we own.** Add every torrent with
   `category=stremio-debrief`, and the tag `stremio-debrief` as well. Ownership
   means the category is **exactly** `stremio-debrief` (not a prefix, not
   empty). Before **every** mutation (select, deselect, stop, remove, start or
   force start, addTrackers, addWebSeeds) re-read `GET /torrents/info` for the
   hash and require it; otherwise refuse with `ForeignTorrent` and send no
   request. `status()` also filters the returned list client-side. Never stop,
   delete or change a torrent outside it. The same qBittorrent instance serves
   the *arr stack.
2. **Save path per torrent:** `savepath=<cacheDir>/<infohash>`,
   `autoTMM=false`, `contentLayout=Original`. That reproduces the Node layout
   `<cacheDir>/<hash>/<torrent path>` (CONTEXT P3), and `locate()` becomes
   `cacheDir/hash/RelPath`. With `contentLayout=Original` (also the default when
   the field is omitted, checked on a multi-file add) qBittorrent puts a
   single-file torrent at `<savepath>/<name>` and a multi-file torrent at
   `<savepath>/<root name>/<relative path>`; `content_path` is the file path or
   `<savepath>/<root name>` respectively.
3. **Deleting data:** only when the torrent's `save_path` is
   `<cacheDir>/<infohash>` (compared as paths, canonicalized if they differ):
   use `/torrents/delete?deleteFiles=true` and let qBittorrent remove the
   files, since it owns them. If it is ours but saved elsewhere, delete the
   torrent with `deleteFiles=false`. qBittorrent leaves the (now empty)
   save-path directory behind, so afterwards, if `<cacheDir>/<hash>` still
   exists, remove it: `symlink_metadata` must say it is a real directory (a
   symlink or any other file type is refused), `canonicalize(dir)` must equal
   `canonicalize(cacheDir)/<hash>`, and only then `remove_dir_all` on the
   unresolved path. A cleanup failure is logged and does not fail the
   deletion. Removing an absent torrent still cleans `<cacheDir>/<hash>` and
   succeeds.
4. **Permissions (deployment):** qBittorrent writes into `cacheDir` and
   stremio-debrief reads (and deletes) from it. On NixOS both services share a
   group (`media` on the target host). The directory is `2770` with that group,
   and qBittorrent's unit gets `ReadWritePaths=cacheDir` if it is sandboxed.
   The NixOS module exposes `cacheDir`, `group` and `qbittorrent.*` options and
   asserts the group matches.
5. **Credentials:** URL, username and `passwordFile` (a runtime secret, never
   in the Nix store). If qBittorrent has localhost authentication bypass
   enabled, login can be skipped (`username = null`).
6. **Never adopt a foreign torrent (D7).** Before adding, call
   `GET /torrents/info?hashes=<h>`. If the hash already exists with any category
   other than `stremio-debrief` (or with no category), refuse with
   `foreignTorrent` (HTTP 502) and never add, start, stop, modify or delete it.
   If it exists in our category, `ensure` is an idempotent success, but only
   when its `save_path` is `<cacheDir>/<hash>`; otherwise `ensure` fails with a
   clear `Unavailable` error and touches nothing. A duplicate
   add answers `409 Conflict` and qBittorrent leaves the existing torrent
   untouched (verified: category, tags, save path, trackers and web seeds were
   not merged), but the 409 alone does not say whose torrent it is.
7. **If anything fails after a successful add** (listing, tracker or web-seed
   merge), remove the torrent we just added with `deleteFiles=false` before
   returning the error; a cleanup failure is logged.

## 2. Session

- `GET /api/v2/app/webapiVersion` returns plain text (`2.16.2` on v5.3.1). On
  v5.3.1 the WebUI also re-issues a session cookie on ordinary responses, so
  keep a cookie jar that replaces the value on every `Set-Cookie` instead of
  storing one fixed string.
- `POST /api/v2/auth/login` (form: `username`, `password`) → **204 No Content**
  on success plus a cookie named **`QBT_SID_<webui-port>`** (not `SID`; the
  name depends on the port, so never hardcode it). Bad credentials →
  **401 Unauthorized**. With localhost bypass enabled no login and no cookie
  are needed at all; the login endpoint still works if called.
- `Referer`/`Origin` are **optional** on v5.3.1: requests without them are
  accepted. A *mismatched* `Origin` or `Referer` is rejected with **401
  Unauthorized** (on GET as well as POST), matching values are accepted. The
  adapter simply does not send them.
- `403 Forbidden` means not authenticated: log in once and retry the call once.
  `401 Unauthorized` means failed login or a CSRF/origin mismatch, not an
  expired session.
- `GET /api/v2/app/version` (`v5.3.1`) and `/api/v2/app/buildInfo` (JSON) are
  useful for logging. Use `/app/version` to choose `start`/`stop` (5.x) or
  `resume`/`pause` (4.x): `webapiVersion` is `2.16.2` on 5.3.1 and does not
  identify the app major. In 5.3.1 `/torrents/pause` and `/torrents/resume`
  return `404 Endpoint does not exist`.

## 3. Mapping the trait

| Trait method | qBittorrent calls | Notes |
|---|---|---|
| `ensure(t, src)` | `GET /torrents/info?hashes=<h>`. If absent: `POST /torrents/add` (multipart) with `urls=<magnet>` or `torrents=<file bytes>`, `savepath`, `category=stremio-debrief`, `tags=stremio-debrief`, `autoTMM=false`, `contentLayout=Original`, `sequentialDownload=true`, `firstLastPiecePrio=true`, and **`stopped=false` + `stopCondition=MetadataReceived` for a magnet, `stopped=true` for a `.torrent` upload**. Then `POST /torrents/addTrackers` with any trackers and web seeds not already present (`/torrents/addWebSeeds` if available) | Idempotent. Check the hash first and refuse a foreign category (§1.6). Success is `200` with `{"added_torrent_ids":[...],"failure_count":0,"pending_count":0,"success_count":1}`; a duplicate is `409 Conflict`; invalid `.torrent` bytes are `415` with `Error: '<name>' is not a valid torrent file.`; no `urls`/`torrents` field is `400`. The 5.x add flag is `stopped`; `paused=true` is silently ignored in 5.3.1. The magnet is built from `TorrentRef` (`xt`, `tr`, `ws`). `private` torrents get no extra trackers (Node parity). Default trackers from config are added for non-private torrents. `addTrackers` takes newline-separated URLs; `addWebSeeds` takes `|`-separated URLs (a newline answers `400`, verified live). |
| `metadata(r)` | `GET /torrents/files?hash=<h>` and `GET /torrents/properties?hash=<h>` (`piece_size`) | The parameter is `hash` (singular): `hashes` answers `400 Missing required parameters: hash`. For a known hash without metadata, `/files` is `200 []` and `properties` has `piece_size=-1`, `has_metadata=false`; `404 Not Found` means the hash is unknown. Build `TorrentLayout` from files in `index` order (`name` is the torrent-relative path *including the root folder* for multi-file torrents, `size` is per file). Offsets are computed by `TorrentLayout::new`, not trusted from the API. Any `RelPath` parse failure → `unsafePath`. |
| `select(r, files)` | `POST /torrents/filePrio` with `id=<requested files joined by \|>`, `priority=1`; when the torrent is `fresh` (no file of the torrent has priority `0`), also `id=<unrequested files>`, `priority=0` (pipe-separated); when not fresh, no file is zeroed; requested files not at `1` are set to `1` (this lifts `0` to `1` and rewrites an older state's `7` to `1`), and a selected file is never lowered to `0` by `select` (only `deselect` does that); make sure sequential download and first/last-piece priority are on (`/torrents/info` exposes `seq_dl` and `f_l_piece_prio`; flip with `POST /torrents/toggleSequentialDownload` and `POST /torrents/toggleFirstLastPiecePrio`, **`hashes` in the POST form body**: a query-only parameter answers `400`); then `POST /torrents/start?hashes=<h>` and poll `/torrents/info` until the state is no longer `stopped*`/`paused*` (10 s timeout; qBittorrent keeps reporting `stoppedDL` for up to a second after the call returns, and a reader that sees it would end the response); if the torrent is `queued*` afterwards, `POST /torrents/setForceStart` (`hashes`, `value=true`) | Priority values: `0` skip, `1` normal (our selected priority), `6` high and `7` maximum (never set by us; `7` bypasses libtorrent's sequential order, `6` behaved like `1` in our tests but is unused). A new torrent has every file at `1`, so priority no longer marks selection; `fresh` (no file at priority `0`) does. If several files are selected while fresh and none is zeroed (e.g. every file is selected), a later `select` of a subset sees a fresh torrent and zeroes the rest. The pipe separator works (`id=0\|2`). Only the `toggle*` endpoints exist; `setSequentialDownload` and `setFirstLastPiecePrio` are 404 in 5.3.1, so read the flags first. Selecting a file that is already selected is a no-op. `deselect` is the explicit way to lower a priority; `select` zeroes only unrequested files of a fresh torrent (the edge case above). With `max_active_downloads=1` and a busy slot the torrent sits in `queuedDL` until force-started (verified live). |
| `availability(r, f)` | `GET /torrents/pieceStates?hash=<h>` (array: 0 missing, 1 downloading, 2 have) | All three values were observed. The array is `[]` before metadata and can be `[]` for a stopped torrent: treat empty as unknown, not as "no pieces". `have = (state == 2)`. Build the `PieceMap` with `f.pieces`. If `/torrents/files` reports `progress == 1` for the file, return `Complete` and skip the piece call. |
| `locate(r, f)` | — | `LocalPath(cacheDir/hash/f.path)`. Re-check `realpath` containment before opening. |
| `status()` | `GET /torrents/info?category=stremio-debrief&includeFiles=true` | The category filter works (exact match) and the result is filtered again client-side. `includeFiles=true` adds a `files` array to each entry (same shape as `/torrents/files`; verified live), so no per-torrent request is needed. Fields present: `state`, `seq_dl`, `f_l_piece_prio`, `num_seeds`, `num_leechs`, `num_complete`, `num_incomplete`, `dlspeed`, `category`, `tags`, `auto_tmm`, `content_path`, `save_path`, `download_path`, `has_metadata`, `piece_size`, `pieces_num`, `progress`, `amount_left`, `ratio_limit`, `max_ratio`, `share_limit_action`. `peers = num_seeds + num_leechs` (connected peers; the `num_complete`/`num_incomplete` pair is the swarm count), `speed = dlspeed`, `stopped` from `state` (`stoppedDL`/`stoppedUP`, or `pausedDL`/`pausedUP` on 4.x). Note that torrent-level `progress` counts only *selected* files; it can be 1 while an unselected file is absent. A file's `selected` is `priority != 0` (priority 1 counts). |
| `stop(r)` | `POST /torrents/stop?hashes=<h>` (4.x: `/torrents/pause`) | Complete torrent → `stoppedUP`, incomplete → `stoppedDL`. The transition is asynchronous: poll until the state is `stopped*`; a `checking*`, `allocating` or `moving` state after the accepted request also counts as success. Used for user pause and for the "complete and idle" park. |
| `remove(r, delete)` | `POST /torrents/delete` with `hashes`, `deleteFiles` | See §1.3. `deleteFiles=false` keeps the files; `true` removes them (only when the save path is ours) and leaves the empty save-path directory. |

Add is asynchronous: the `/torrents/add` response arrived after 0.6 ms and the
torrent first appeared in `/torrents/info` 1.2 ms later in a local test. Do not
assume it is listed right away; poll by hash. Right after an add the state is
`checkingResumeData`; use `has_metadata` (and `/torrents/files` being
non-empty) as the readiness signal, not mere presence in `info`. States seen on
v5.3.1: `metaDL`, `checkingResumeData`, `stalledDL`, `stalledUP`, `uploading`,
`stoppedDL`, `stoppedUP` (queueing states were not seen because queueing was
disabled). `GET /torrents/export?hash=<h>` returns the metainfo bytes for a
`.torrent`-added torrent and for a magnet-added one once its metadata is known;
that is how the stored `stateDir/torrents/<hash>.torrent` copy can be produced
(ARCHITECTURE §5.3). `addTrackers` answers `204 No Content`, `addWebSeeds`
answers `200`; `GET /torrents/trackers` also lists the pseudo-entries
`** [DHT] **`, `** [PeX] **` and `** [LSD] **` (tier -1), which must be filtered
out, and `GET /torrents/webseeds` returns `[{"url": ...}]`.

## 4. Behaviour differences to keep in mind

- **Seeding:** the Node app stops sharing a torrent once all its selected files
  are complete and it has been idle for 60 s. Reproduce this with
  `Action::Park` → `stop`. If the user wants seeding, that's a later config
  option, not MVP.
- **Metadata timeout:** the 90 s timeout is measured by the service. On timeout
  the torrent is **removed without deleting data** and `504 metadataTimeout` is
  returned (Node parity: partial files are kept).
- **A stopped magnet never gets metadata.** On v5.3.1 `stopped=true` keeps a
  magnet in `stoppedDL` with `has_metadata=false` forever, even with a connected
  seed peer, and `stopCondition=MetadataReceived` does not change that. Use
  `stopped=false` + `stopCondition=MetadataReceived`: qBittorrent fetches the
  metadata, then stops the torrent itself with no payload downloaded. For a
  `.torrent` upload `stopped=true` is enough (metadata comes from the file), and
  the same `stopCondition` recipe also stops it immediately. A web seed cannot
  supply metadata: a magnet with `ws=` stays `metaDL` until a peer provides it
  (afterwards the web seed does serve the payload).
- **Hash checking:** `checkingResumeData` is observed on add and after a
  restart (before the torrent settles into `stoppedDL` or `stalledUP`/`stalledDL`).
  `checkingDL`/`checkingUP` are part of the API state set but were not observed
  on v5.3.1 even with 128 MiB of existing data (the check finished inside the
  polling window); treat every `checking*`, `allocating` and `moving` state as
  "not readable yet", the equivalent of Node's `verifying` dashboard status.
  Existing complete data is recognized (`progress=1`, `downloaded=0`);
  partial data resumes from the verified part.
- **Partial files on disk:** while pieces are incomplete qBittorrent may leave
  `.<hash>.parts` in the save path (seen for a boundary piece shared by a
  selected and an unselected file), and with `incomplete_files_ext` enabled it
  names incomplete files `<name>.!qB`. Unselected files with priority 0 are not
  created, except for the part of a shared boundary piece.
- **Instance settings that leak into our layout:** `temp_path_enabled`,
  `incomplete_files_ext`, `preallocate_all` and the global share limits apply
  to our torrents too. Per-torrent `useDownloadPath=false` (and
  `downloadPath=<path>`) override the temp path, and `ratioLimit`/
  `seedingTimeLimit` override the share limits, but `incomplete_files_ext` and
  `preallocate_all` have no per-torrent override. A global ratio limit that is
  reached stops the torrent (`max_ratio_act=0`) or removes it
  (`max_ratio_act=1`). The deployment must keep these off on the shared
  instance, or set per-torrent limits on every add.
- **What the adapter does about those settings:** every add sends
  `useDownloadPath=false`, `ratioLimit=-1`, `seedingTimeLimit=-1` and
  `inactiveSeedingTimeLimit=-1` (no limit; L3 asserts qBittorrent reports them
  back). `locate` returns `<path>` if it exists, otherwise `<path>.!qB` if
  that exists, otherwise `<path>` again, and
  the read loop locates again if the file is renamed on completion.
  Preallocation is harmless because readability comes from piece states, never
  from file size.
- **Magnet left without metadata:** if `ensure` finds our own torrent stopped
  with `has_metadata=false`, it starts it again, otherwise it would never
  progress.
- **Upload limits and connection caps** belong to qBittorrent's own settings.
  The Node `maxConns`/`uploadLimit` knobs are not ported.

### Streaming order is best-effort

In-order download is best-effort, not guaranteed. Live tests (qBittorrent
5.3.1, self-generated Creative Commons torrents) showed the difference between
priorities: the same torrent at priority 7 had a contiguous downloaded prefix
of 0 pieces after 66% of the file; at default/normal priority and at priority
6, the prefix grew from piece 0, with the in-flight piece at the frontier.
Before the fix, Stremio stayed on "loading" until most of the file had been
cached. The qBittorrent core is the same in the GUI and `qbittorrent-nox`
builds, so this is not a nox issue.

In libtorrent's piece picker (`src/piece_picker.cpp`, `pick_pieces`, read in
libtorrent 2.0.15; the live tests ran on libtorrent 2.1.3 and showed the same
behaviour), when
`sequential_download` is set, priority-7 pieces are picked first from the
priority bucket, which `update_pieces()` shuffles randomly; the sequential
cursor loop explicitly skips priority-7 pieces. A file at priority 7
(qBittorrent "Maximum") is therefore not downloaded in order even with
`sequentialDownload=true`
([qBittorrent #6532](https://github.com/qbittorrent/qBittorrent/issues/6532),
[#17131](https://github.com/qbittorrent/qBittorrent/issues/17131),
[#19911](https://github.com/qbittorrent/qBittorrent/issues/19911), confirmed
and still reported on 5.3.0,
[#23929](https://github.com/qbittorrent/qBittorrent/issues/23929);
[libtorrent #4408](https://github.com/arvidn/libtorrent/issues/4408),
[#7493](https://github.com/arvidn/libtorrent/issues/7493), where the
maintainer says sequential mode is best-effort and not ideal for streaming).

The fix is selected files at normal priority `1`, plus
`sequentialDownload=true` and `firstLastPiecePrio=true`. `firstLastPiecePrio`
promotes only the first and last 1% of each file to 7, which is fine, and
stays on.

What remains: a slow peer that holds the head piece can still stall the start.
The Web API does not expose `set_piece_deadline` (time-critical pieces),
piece-level priorities, `whole_pieces_threshold`, `request_queue_time` or
`prioritize_partial_pieces`. `request_queue_size` (libtorrent
`max_out_request_queue`) is settable through `/app/setPreferences`, but we do
not change it.

## 5. Testing the adapter

- Unit level: JSON fixtures for `files`, `properties`, `pieceStates` and
  `info` → parsed core types (no network).
- Integration level (`tests/it/qbit.rs`, `#[ignore]`, needs `qbittorrent-nox`
  in `PATH`): start a throwaway
  `qbittorrent-nox --profile=<tmp> --webui-port=<free>` with a preconfigured
  profile, then check `/api/v2/app/preferences` before adding anything. Add a
  test torrent built by `support::TorrentBuilder` whose web seed is
  `support::WebSeed` on 127.0.0.1 (the test server must implement HTTP Range;
  Python's `http.server` does not). Check `ensure` → `metadata` → `select` →
  `availability` progressing → file bytes equal the source → `stop` →
  `remove`. See PARITY §7 for content rules.
- To test magnet metadata without public networks, run a second local instance:
  A has the `.torrent` and is running, B adds the magnet and calls
  `POST /torrents/addPeers` (form: `hashes=<h>`, `peers=127.0.0.1:<A's torrent port>`).
  Metadata then arrives from A. This is also how the `stopped` behaviour above
  was checked.

The profile below worked on v5.3.1 (macOS: write it to
`<profile>/qBittorrent/config/qBittorrent.ini`; Linux uses
`qBittorrent.conf` in the same directory, not checked here). Use random free
ports, `--profile=<tmp>` and a fresh directory for every run:

```ini
[LegalNotice]
Accepted=true

[BitTorrent]
Session\DefaultSavePath=<root>/downloads
Session\TempPath=<root>/temp
Session\TempPathEnabled=false
Session\QueueingSystemEnabled=false
Session\DHTEnabled=false
Session\PeXEnabled=false
Session\LSDEnabled=false
Session\Interface=lo0
Session\InterfaceAddress=127.0.0.1
Session\Port=<torrent port>
Session\UPnPEnabled=false

[Network]
PortForwardingEnabled=false

[WebUI]
Address=127.0.0.1
Port=<webui port>
LocalHostAuth=false
Username=admin
```

`Session\Interface` is `lo0` on macOS and `lo` on Linux. `[Network]
PortForwardingEnabled=false` is what turns the `upnp` preference off;
`LocalHostAuth=false` enables the localhost authentication bypass. After
start, before adding anything, assert via `/api/v2/app/preferences`:
`dht`, `pex`, `lsd`, `upnp` all false, `current_network_interface` = the
loopback name, `current_interface_address` = `127.0.0.1`, `listen_port` = the
torrent port (lsof confirms it listens on 127.0.0.1 only), `temp_path_enabled`
false, `incomplete_files_ext` false, `preallocate_all` false,
`max_ratio_enabled` false and `queueing_enabled` false. Kill the process at the
end (`/api/v2/app/shutdown` or SIGTERM) and verify it is gone.
