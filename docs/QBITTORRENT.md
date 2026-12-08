# qBittorrent backend (MVP)

`QbitBackend` implements `DownloadBackend` (ARCHITECTURE §5.2) over the
qBittorrent WebUI API v2. Target: **qBittorrent 5.x** (the version on the
target host). Version 4.x support is optional and only needs the
pause/resume aliases noted below.

> **Verify before you rely on it.** The endpoint and field names below come
> from the design author's knowledge, not from a check against the installed
> version. Before writing the adapter, confirm each one against the official
> WebUI API documentation for the installed version and against a live
> `qbittorrent-nox` in the dev shell (`/api/v2/app/webapiVersion`). Record any
> difference in this file.

## 1. Ownership and safety rules

1. **Only touch torrents we own.** Add every torrent with
   `category=stremio-debrief`, and the tag `stremio-debrief` as well. Every
   list, status and delete call filters on that category. Never stop, delete or
   change a torrent outside it. The same qBittorrent instance serves the *arr
   stack.
2. **Save path per torrent:** `savepath=<cacheDir>/<infohash>`,
   `autoTMM=false`, `contentLayout=Original`. That reproduces the Node layout
   `<cacheDir>/<hash>/<torrent path>` (CONTEXT P3), and `locate()` becomes
   `cacheDir/hash/RelPath`.
3. **Deleting data:** use `/torrents/delete?deleteFiles=true` and let
   qBittorrent remove the files, since it owns them. Afterwards, if
   `<cacheDir>/<hash>` still exists, remove it with `remove_dir_all`. Only do
   that after the path has been checked to be a direct child of `cacheDir`
   (with `realpath`).
4. **Permissions (deployment):** qBittorrent writes into `cacheDir` and
   stremio-debrief reads (and deletes) from it. On NixOS both services share a
   group (`media` on the target host). The directory is `2770` with that group,
   and qBittorrent's unit gets `ReadWritePaths=cacheDir` if it is sandboxed.
   The NixOS module exposes `cacheDir`, `group` and `qbittorrent.*` options and
   asserts the group matches.
5. **Credentials:** URL, username and `passwordFile` (a runtime secret, never
   in the Nix store). If qBittorrent has localhost authentication bypass
   enabled, login can be skipped (`username = null`).

## 2. Session

- `POST /api/v2/auth/login` (form: `username`, `password`) → `SID` cookie. Send
  a `Referer`/`Origin` equal to the qBittorrent base URL; CSRF protection
  rejects mismatches.
- On a `403` from any endpoint: log in again once and retry the call once.
- `GET /api/v2/app/webapiVersion` at startup. Store it and use it to choose
  `start`/`stop` (5.x) or `resume`/`pause` (4.x).

## 3. Mapping the trait

| Trait method | qBittorrent calls | Notes |
|---|---|---|
| `ensure(t, src)` | `GET /torrents/info?hashes=<h>`. If absent: `POST /torrents/add` (multipart) with `urls=<magnet>` or `torrents=<file bytes>`, `savepath`, `category`, `tags`, `autoTMM=false`, `contentLayout=Original`, **`stopped=true`** (4.x: `paused=true`), **`stopCondition=MetadataReceived`**, `sequentialDownload=true`, `firstLastPiecePrio=true`. Then `POST /torrents/addTrackers` with any trackers and web seeds not already present (`/torrents/addWebSeeds` if available) | Idempotent. The magnet is built from `TorrentRef` (`xt`, `tr`, `ws`). `private` torrents get no extra trackers (Node parity). Default trackers from config are added for non-private torrents. |
| `metadata(r)` | `GET /torrents/files?hash=` (empty or 404 → `Pending`) and `GET /torrents/properties?hash=` (`piece_size`) | Build `TorrentLayout` from files in `index` order (`name` is the torrent-relative path, `size`). Offsets are computed by `TorrentLayout::new`, not trusted from the API. Any `RelPath` parse failure → `unsafePath`. |
| `select(r, files)` | `POST /torrents/filePrio` with `id=<all others joined by \|>`, `priority=0`; then `id=<selected>`, `priority=7`; make sure sequential download and first/last-piece priority are on (`/torrents/info` exposes `seq_dl` and `f_l_piece_prio`; the toggle endpoints flip them, so read first); then `POST /torrents/start` | Selecting a file that is already selected is a no-op. A file that was selected stays selected: only ever widen the set (Node never deselects a playing file). |
| `availability(r, f)` | `GET /torrents/pieceStates?hash=` (array: 0 missing, 1 downloading, 2 have) | `have = (state == 2)`. Build the `PieceMap` with `f.pieces`. If `/torrents/files` reports `progress == 1` for the file, return `Complete` and skip the piece call. |
| `locate(r, f)` | — | `LocalPath(cacheDir/hash/f.path)`. Re-check `realpath` containment before opening. |
| `status()` | `GET /torrents/info?category=stremio-debrief`, plus `/torrents/files` for torrents that are not finished | `peers = num_seeds + num_leechs`, `speed = dlspeed`, `stopped` from `state` (`stoppedDL`/`stoppedUP`, or `pausedDL`/`pausedUP` on 4.x). |
| `stop(r)` | `POST /torrents/stop` (4.x: `/torrents/pause`) | Used for user pause and for the "complete and idle" park. |
| `remove(r, delete)` | `POST /torrents/delete` with `hashes`, `deleteFiles` | See §1.3. |

## 4. Behaviour differences to keep in mind

- **Seeding:** the Node app stops sharing a torrent once all its selected files
  are complete and it has been idle for 60 s. Reproduce this with
  `Action::Park` → `stop`. If the user wants seeding, that's a later config
  option, not MVP.
- **Metadata timeout:** the 90 s timeout is measured by the service. On timeout
  the torrent is **removed without deleting data** and `504 metadataTimeout` is
  returned (Node parity: partial files are kept).
- **Hash checking:** qBittorrent checks existing data itself after an add with
  existing files (`checkingDL`). Treat checking states as "not readable yet",
  the equivalent of Node's `verifying` dashboard status.
- **Upload limits and connection caps** belong to qBittorrent's own settings.
  The Node `maxConns`/`uploadLimit` knobs are not ported.

## 5. Testing the adapter

- Unit level: JSON fixtures for `files`, `properties`, `pieceStates` and
  `info` → parsed core types (no network).
- Integration level (`tests/it/qbit.rs`, `#[ignore]`, needs `qbittorrent-nox`
  in `PATH`): start a throwaway `qbittorrent-nox --profile=<tmp> --webui-port=<free>`
  with a preconfigured profile (localhost auth bypass, DHT/LSD/PeX/UPnP off,
  only the listen interface `lo`). Add a test torrent built by
  `support::TorrentBuilder` whose web seed is `support::WebSeed` on
  127.0.0.1. Check `ensure` → `metadata` → `select` → `availability`
  progressing → file bytes equal the source → `stop` → `remove`. See PARITY §7
  for content rules.
