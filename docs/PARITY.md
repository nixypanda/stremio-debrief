# Behaviour specification and parity test plan

This file has two jobs:

1. **Specification (§1–6):** the observable behaviour of the Node app
   (`../stremio-local-debrid` at commit `ab6e3f5`) that `stremio-debrief` must
   reproduce on its main flows. Where this text and the Node code disagree,
   **the Node code wins**: fix this document and record the fix in the PR.
2. **Test plan (§7):** how we establish parity. There are three levels: pure
   unit tests, in-process integration tests, and a black-box differential suite
   that runs the same scenarios against both apps.

Tests reference anchors such as `S-RANGE` and `P-07` **through their names**,
not through comments (the codebase has a 10-comment quota): for example
`fn p07_cold_play_head_and_ranges()` or `fn s_range_table()`.

---

## 1. Scope

### 1.1 In parity (must match)

Manifest, stream listing and stream conversion, signed play links, HTTP range
serving (GET and HEAD), cached direct playback, cold playback through the
backend, pause, resume and evict controls, `downloads.json`, cache admission
and eviction, maintenance (completion, idle park, low-disk handling), restart
recovery, next-episode prefetch, token auth, CORS headers, and error status
codes and messages.

### 1.2 Intentionally different (tests assert the new behaviour)

| ID | Node | stremio-debrief |
|---|---|---|
| D1 | Embedded WebTorrent engine | Pluggable backend; qBittorrent or the embedded native backend (librqbit) |
| D2 | Debrid Torrentio URLs yield nothing (url-only streams are dropped) | Debrid keys are removed from Torrentio URLs during config parsing, with a warning, so torrent streams come back |
| D3 | `downloads.json` and `playback.json` state files | SQLite. **Optional** one-time import of `downloads.json` and `playback.json` (Phase 9) |
| D4 | Dashboard and guide | Copied (CONTEXT P1), minus the macOS and wizard text. Not compared in parity tests |
| D5 | `peers`, `speed`, the `metadata`/`verifying` statuses come from WebTorrent | They come from the configured backend: qBittorrent (checking states map to `verifying`), or, with the native backend, librqbit (with the native backend a librqbit Error state counts as stopped so a pending read ends) |
| D6 | The macOS `caffeinate` sleep prevention | Removed |
| D7 | Own torrent engine; no external store to collide with | Applies only to qBittorrent. If the info hash already exists in qBittorrent **outside** the `stremio-debrief` category (e.g. added by the *arr stack), stremio-debrief refuses with 502 and a clear error and never starts, stops, modifies or deletes that torrent. Prefetch moves on to the next candidate |
| D8 | `Content-Type: application/octet-stream` for mkv, m4v, avi and m2ts | The proper video type from the §3.4 table |
| D9 | Config values are taken as JS coerces them: any token string, `maxCacheBytes: 0` allowed, an unparseable `metadataSource` silently dropped, numbers may be fractional | Strict parsing: an invalid `metadataSource` is an error, the token must be 24–128 URL-safe characters, `maxCacheBytes` must be non-zero, and numeric fields must be JSON integers |
| D10 | A torrent engine error marks every entry of that torrent as `error` | A backend error during playback or maintenance is reported on the request or logged, and the entry keeps its state, because a qBittorrent outage is usually temporary |
| D11 | Play-link payloads are decoded by `Buffer.from(payload, 'base64url')`, which silently ignores stray characters | Play-link payloads must be valid base64: padding and either alphabet are accepted, stray characters are rejected |
| D12 | A direct play that arrives while an eviction is removing the torrent from the engine aborts the eviction | The play waits for the eviction to finish and then takes the backend path (S-PLAY-1: wait, then re-check). The window is only the backend removal call |
| D13 | Web seeds (`ws=` / `url-list`) are supported | The native backend ignores web seeds; librqbit doesn't support BEP 19. Ignored web seeds are logged once per add at `debug` (not covered by a test: the behaviour is the absence of web-seed support) |

### 1.3 Dropped (not implemented; parity tests skip them)

Legacy `/stremio/v1` addons; Stremio account and WebKit-profile auto-discovery
(`autoDiscoverAddons`, `/sources.json` modes other than `manual`); the setup
wizard; launchd and systemd user-service installers; the public installation
portal.

---

## 2. External contract

### 2.1 Routes (all under `/<token>/`; anything else → 404 `notFound`)

| Method | Path | Response |
|---|---|---|
| OPTIONS | any | 204, CORS headers only |
| GET/HEAD | `manifest.json` | JSON manifest (§3.1) |
| GET/HEAD | `stream/<type>/<id>.json` | `{ streams, cacheMaxAge: 30, staleRevalidate: 0, staleError: 0 }` (§3.2). `<type>` and `<id>` are percent-decoded |
| GET/HEAD | `play/<link>/<filename>` | the video bytes (§3.5). `<filename>` is ignored |
| GET/HEAD | `downloads.json` | `{ downloads: [...], cacheBytes, cacheLimitBytes }` (§3.7) |
| GET/HEAD | `sources.json` | the addon manager's `status()`: `{ mode: "manual", refreshedAt: null, refreshSeconds, sources: [{ id, name, types }] }` (see below) |
| GET/HEAD | `` (bare `/<token>/`), `configure`, `guide` | HTML dashboard or guide |
| GET/HEAD | `assets/<logo.png\|icon.svg\|style.css>` | static, `Cache-Control: private, max-age=3600` |
| POST | `torrents/<hash>/<pause\|resume\|evict>` | 303 `Location: /<token>/` on success; on error, the dashboard HTML with the error status |

- Any other method on the GET routes → 405 `invalidMethod`. A non-POST on a
  control route → 405.
- On control routes, an `Origin` header that differs from the origin of
  `baseUrl` → 403 `invalidSource`. `<hash>` must be 40 **lowercase** hex
  characters, otherwise 400 `invalidTorrent`.
- Path-length checks are loose. Only `manifest.json` (exactly 2 segments),
  `stream` (exactly 4, last ending `.json`) and `assets` (exactly 3, known
  name) are strict. `downloads.json`, `sources.json`, `configure` and `guide`
  match on the segment alone, so extra trailing segments are ignored; `play`
  only requires a link as the third segment, so the filename and anything after
  it are ignored. The bare `/<token>/` route is a single segment.
- `sources.json` is exactly the addon manager's `status()`. `mode` is always
  `"manual"` and `refreshedAt` always `null` (auto-discovery is dropped).
  `refreshSeconds = (addonRefreshMs || 60000) / 1000`. Each `sources[]` entry is
  `{ id, name, types }` where `id` is the inline manifest's `id` (the field is
  absent when the manifest has none), `name` is
  `manifest.name || entry name || manifest.id || "Torrent"`, and `types` is the
  de-duplicated union of the `types` of the manifest's `stream` and `meta`
  resources. The synthetic `metadataSource` is **not** listed here.

### 2.2 Headers on every response

```
Access-Control-Allow-Origin: *
Access-Control-Allow-Methods: GET, HEAD, OPTIONS
Access-Control-Allow-Headers: Range, Content-Type
Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges
Access-Control-Allow-Private-Network: true
```

JSON responses also send `Content-Type: application/json` and
`Cache-Control: no-store`.

### 2.3 Signed play link (`S-LINK`): wire compatible

`<link> = <payload>.<sig>` where:

- `payload = base64url_nopad(JSON descriptor)`
- `sig = base64url_nopad(HMAC-SHA256(key = token bytes, msg = payload ASCII))`
- The whole `<link>` must be at most 16384 characters, otherwise 400 `invalidSource`.
- Signature mismatch, or a missing `.` → 403 `invalidSource` (constant-time compare).
  The signature must be the canonical unpadded base64url text of the HMAC; the lenient decoding of the payload does not extend to the signature.
- The descriptor JSON has these fields: `infoHash` (40 hex), `fileIdx`
  (non-negative integer, or absent/null), `sources` (strings; trackers prefixed
  `tracker:`), `webSeeds` (URLs, optional), `private` (true or absent),
  `filename`, `sourceId`, `type`, `id`. Decoding ignores unknown fields.
  A bad `infoHash` or `fileIdx` → 400 `invalidTorrent`. A `fileIdx` above
  `u32::MAX` is rejected as a bad link.
- Full URL: `<baseUrl>/<token>/play/<link>/<percent-encoded filename or "video">`.

A golden test decodes a link generated by the Node app with a known token
(fixture committed under `tests/it/fixtures/`). That proves URLs already stored
by Stremio keep working.

### 2.4 Manifest

`id: "stremio.debrief"`, name "Stremio Debrief" (deliberate change from the Node id `local.stremio.cache`, so both can be installed side by side; CONTEXT P2 now applies to URLs only),
`resources: ["stream"]`, `catalogs: []`,
`behaviorHints: { configurable: true, p2p: true }`, `logo:
<baseUrl>/<token>/assets/logo.png`. `types` is the union of
`["movie","series","anime","other"]` and the `types` of every entry in
`sources.json` (the configured stream sources; the synthetic `metadataSource`
does not contribute). `name`, `description` and `version` are the new project's
own values.

### 2.5 Errors

On every non-dashboard route, `json(status, { error: <message> })`. Message
keys: `notFound, invalidMethod, invalidSource, invalidTorrent, unsafePath,
missingVideo, invalidRange, torrentPaused, torrentBusy, evictBusy,
torrentStopped, metadataTimeout, cacheFull, noDisk`, plus `foreignTorrent`
(new, D7). Unknown errors → 502 with the error text. The message wording is
copied from the Node `messages.json`, and **status codes, keys and messages
must match** (except the new `foreignTorrent`).
If the headers were already sent when an error occurs, the connection is
destroyed.

---

## 3. Main flows

### 3.1 `S-MANIFEST`

See §2.4. Source types come from the configured sources' **inline** manifests
(§6); manifests are never fetched. A source without an inline manifest uses the
default manifest, whose types are `["movie","series","anime","other"]`. The
synthetic `metadataSource` contributes no types.

### 3.2 `S-STREAMS`: listing streams for `(type, id)`

1. **Stored first.** Every file entry with `origin.content == (type, id)` and
   status `Complete` becomes a stream:
   `name = "<Name> ✓\n<Cached>"`, `description = filename`,
   `behaviorHints = { notWebReady: true, filename, videoSize: len, bingeGroup: "debrief-stored" }`.
   Its descriptor carries the stored peers, filename, sourceId, type and id.
2. **Sources.** Manifests are never fetched: use each configured source's
   inline `manifest`, or the default when none was configured (§6). Ask every
   source whose manifest serves `stream` for this `type` and `id`:
   (`resource.types` absent or contains the type) AND (`idPrefixes` absent or one
   of them prefixes the id). Ask them in parallel. A failure in one source is
   logged and skipped.
3. Each source stream goes through `S-CLASSIFY` (§3.3). Unsupported streams are
   dropped. Each surviving stream becomes:
   `name = "<Name> <✓ if any Complete entry has this hash (and fileIdx, if given) else ↓>\n<stream.name or source name>"`,
   `description = stream.description || stream.title || source name`,
   `subtitles = stream.subtitles`,
   `behaviorHints = { notWebReady: true, filename: descriptor.filename, videoHash: stream.behaviorHints.videoHash, videoSize: stream.behaviorHints.videoSize, bingeGroup: "debrief-" + (stream.behaviorHints.bingeGroup || source name) }`,
   `sourceId = manifest.id || the source's display name` (§2.1). A source
   serves `meta` only when its inline manifest declares a `meta` resource.
4. **Deduplication** by key `(infoHash, fileIdx ?? -1)`, in the order: stored
   first, then sources in configuration order, then each source's stream
   order. On a duplicate, the **first** stream stays where it is, and its link
   is re-signed with the union of `sources`, the union of `webSeeds`, and
   `private = a || b`.
5. Output order = first-seen order. No re-sorting (this preserves Torrentio's sort).

### 3.3 `S-CLASSIFY`: addon stream → torrent

Applied in this order:

| Input | Result |
|---|---|
| `fileIdx` present and not a non-negative integer | dropped |
| `infoHash` is 40 hex or 32 base32 characters | torrent with that hash |
| `url` matches `^(stream-)?magnet:` (case-insensitive) | parse the magnet |
| `torrentUrl`, or `url` with a path ending `.torrent`, http(s) only | fetch (8 s, ≤ 16 MiB, `behaviorHints.proxyHeaders.request` as headers), parse, store bytes at `stateDir/torrents/<hash>.torrent`. Any failure → dropped |
| anything else (plain http video, debrid link, …) | dropped |

Descriptor: `infoHash` lowercased; `fileIdx` as given; `sources` = string
entries of `stream.sources`, plus `tracker:<announce>` for each tracker from the
magnet or torrent, deduplicated; `webSeeds` from the torrent's url-list;
`private` if the torrent is private; `filename = behaviorHints.filename ||
torrent name`.

### 3.4 `S-RANGE`: Range header parsing

| Header (file length N) | Result |
|---|---|
| absent | 200, bytes 0..N-1 |
| `bytes=a-b` | 206, a..min(b, N-1) |
| `bytes=a-` | 206, a..N-1 |
| `bytes=-k`, k > 0 | 206, max(0, N-k)..N-1 |
| `bytes=-0` | 416 (start computes to N) |
| `bytes=-` or not matching `^bytes=(\d*)-(\d*)$` (including multi-range) | 416 |
| a ≥ N, or b < a | 416 |

A 416 response carries `Content-Range: bytes */N`.

Success headers: `Content-Type`, `Accept-Ranges: bytes`, `Content-Length`,
`Content-Disposition: inline; filename*=UTF-8''<pct-encoded name>`,
`Cache-Control: private, max-age=0`, plus `Content-Range: bytes a-b/N` on 206.
HEAD sends the same headers and no body.

`Content-Type` comes from one extension table (case-insensitive) on both paths:
mkv `video/x-matroska`, mp4 `video/mp4`, m4v `video/x-m4v`, avi
`video/x-msvideo`, webm `video/webm`, mov `video/quicktime`, ts and m2ts
`video/mp2t`, vtt `text/vtt`, jpg/jpeg `image/jpeg`, png `image/png`, mp3
`audio/mpeg`, zip `application/zip`, otherwise `application/octet-stream`.
Node sends `application/octet-stream` for mkv, m4v, avi and m2ts (a limit of
WebTorrent's `mime` database); this is difference D8.

### 3.5 `S-PLAY`: GET/HEAD `/play/<link>`

**S-PLAY-1: direct cached path.** Taken when the descriptor has an explicit
`fileIdx`, exactly one entry matches `(hash, fileIdx)`, and it is `Complete`.
If an eviction of the hash is in progress, wait for it, then re-check. Register
a direct reader, which protects the whole torrent from eviction. Open the file
safely: the path must resolve (realpath) under `cacheDir/<hash>`, the open uses
`O_NOFOLLOW`, the file must be a regular file, and its size must equal the
stored length. **Any failure → fall through to S-PLAY-2** (not an error). The
backend is never contacted, so cached files play while the backend is down and
while the torrent is paused. On GET: if meaningful (§5.1), record playback; set
`last_access`, keep the status `Complete`, and if meaningful set the intent
to Playback (clears the prefetch flag); persist; if meaningful, wake prefetch.

**S-PLAY-2: backend path.**

1. An eviction in progress for the hash → 409 `evictBusy`. Torrent paused →
   409 `torrentPaused`.
2. Ensure the torrent in the backend (single-flight per hash). Prefer the stored
   `stateDir/torrents/<hash>.torrent`, otherwise a magnet built from the
   descriptor. Trackers = the configured default trackers (unless private) plus
   the descriptor's valid `tracker:` sources.
3. Wait for metadata (timeout `metadataTimeoutMs`, default 90 s → 504
   `metadataTimeout`; the torrent is removed from the backend **without deleting
   data**). If the torrent was removed while waiting → 409 `torrentStopped`.
   The timeout applies **only** when the torrent was added from a magnet: with a
   stored `.torrent` (a byte buffer), already-present metadata, or an already
   ready torrent, there is no metadata timeout. Hash checking of existing data
   has no timeout either. Once metadata is ready,
   export the torrent (`Backend::export`) and write it to
   `stateDir/torrents/<hash>.torrent` (mode 0600) for **every** torrent,
   including magnets.
4. Any file path that is not a safe relative path → 400 `unsafePath`.
5. Choose the file: an explicit `fileIdx`, or otherwise the largest file with a
   video extension whose name doesn't match `/\bsample\b/i`. None, or a
   0-length file → 404 `missingVideo`.
6. Parse the Range (§3.4) **before** creating any entry. A HEAD or 416 creates
   no entry, though the torrent may already have been added to the backend to
   read metadata.
7. On GET: if meaningful (§5.1), **record playback first** (§5.2) — this
   cancels obsolete prefetches and persists the cursor *before* admission, so
   their space is reclaimed first and the playback stays recorded even if
   admission then fails. Then **admission** (§4.2). Then select the file in the
   backend, upsert the entry (status `Complete` if the backend already has it,
   otherwise `Downloading`), set `last_access`, set the intent (Prefetch→Playback
   only if meaningful), persist. If meaningful: wake prefetch. A non-meaningful
   GET (for example `bytes=0-0`) **does** create the entry and starts the
   download.
8. Stream bytes as pieces become available. The reader count protects the
   torrent from pause and eviction until the response ends. **The download
   continues after the client disconnects.**

**S-STREAM:** With a streaming backend, a read at offset X is served as soon as the pieces covering X arrive; it doesn't wait for earlier pieces.

### 3.6 `S-CTRL`: pause, resume, evict (whole torrent)

All three run under the mutation lock. Unknown hash (no entries) → 404.

- **pause:** if the torrent has readers or pending requests (backend path or
  direct) → 409 `torrentBusy`. Stop it in the backend, keep the data, mark
  files already finished as Complete, record each file's `paused_downloaded`
  (the bytes it had downloaded at pause time), set `Paused`, persist. Playing a
  Complete file still works (S-PLAY-1). Playing an incomplete file → 409.
  Paused is persistent across restarts. Prefetch never resumes a paused
  torrent.
- **resume:** set `Active`, persist, re-select every non-Complete file (with
  intent Prefetch if it was a prefetch), and wake prefetch.
- **evict:** if maintenance is running, an eviction is in progress, the torrent
  is still resolving metadata, or it has readers, pending requests or direct
  readers → 409 `evictBusy`, answered immediately rather than queued behind
  the mutation lock. Otherwise remove it from the backend, delete
  `cacheDir/<hash>` and `stateDir/torrents/<hash>.torrent`, delete the entries,
  persist. Partial data is deleted too.

### 3.7 `S-DOWNLOADS`: `downloads.json` item

`{ infoHash, paused, filename, status, prefetch, bytes, downloaded, progress,
peers, speed, path, error }`. One item per file entry, in insertion order.
For an entry whose backend file is `file` (possibly absent) and whose job status
is `job.status`:

- `status`, first match wins: `paused` if the torrent is paused; else
  `complete` if `job.status == "complete"`; else `metadata` if the live
  entry's phase is metadata; else `verifying` if its phase is verifying; else
  `complete` if `file.done`; else `job.status` (`downloading` or `error`).
- `downloaded`: `bytes` (the full length) if `file.done` or
  `job.status == "complete"`, otherwise `max(0, file.downloaded ?? 0)`.
  For a paused torrent whose job is not complete, it is instead the recorded
  `paused_downloaded` (bytes at pause time, `0` if never recorded).
- `progress = bytes ? downloaded / bytes : 0`.
- `error` is omitted while `status` is `metadata` or `verifying`, otherwise it
  is the job's error.

`cacheBytes` = Σ lengths of all entries; `cacheLimitBytes = maxCacheBytes`.

---

## 4. Cache policy (`core/cache.rs`)

### 4.1 Definitions

- `allocated` = Σ `len` over all file entries, whatever their status.
- `free` = `statvfs(cacheDir).bavail × bsize`.
- **Fits** when `allocated + need ≤ maxCacheBytes` AND `free ≥ need + minFreeBytes`.
- **Protected episode:** an entry whose `origin.kind == cursor.kind` and whose
  `origin.id` is the cursor's id or one of the current prefetch window ids.

### 4.2 `S-EVICT`: eviction for a `need`, an `exclude` hash and a `purpose`

1. Candidates = distinct hashes that have at least one `Complete` entry,
   excluding `exclude`. The complete file entries are sorted first, then
   de-duplicated by hash keeping the first occurrence, so a hash is positioned
   by its first entry in this order:
   - purpose Playback: prefetch entries before non-prefetch, then ascending
     `last_access` (per entry);
   - otherwise: ascending `last_access` (per entry).

   In other words: in Maintenance a hash sorts by its least recently accessed
   complete entry; in Playback by its best prefetch entry, and among equals by
   least recently accessed. Entries that are not Complete are not candidates
   even when another entry of the same hash is.
2. Walk the candidates and stop as soon as it **fits**. Skip a hash if it is
   being evicted, has direct readers, or is paused, or if it is **not
   eligible**:
   - it has readers or pending requests on the backend path → not eligible;
   - it is **live in the backend** (an `entry` exists, or a direct reader) and
     the torrent-level `last_access` (`entry.last_access`, updated by selection,
     playback and streaming, **not** the per-entry value used for ordering) is
     less than 60 s old, unless it is *speculative* (purpose Playback and
     **all** its entries are Complete prefetches) → not eligible. A hash with
     no live backend entry has no grace and is eligible on age alone. This
     grace is fixed at 60 s; `idleReleaseMs` does not change it;
   - any entry is not Complete → not eligible;
   - purpose ≠ Playback and any entry is a protected episode → not eligible.
3. Evicting a hash removes it from the backend (aborting if a direct reader
   appeared meanwhile), deletes its directory and its entries, persists, and
   re-measures `free`.
4. If it still doesn't fit → 507 `cacheFull`.

**Admission of a new file** (no entry yet for `(hash, idx)`): run `S-EVICT`
with `need = len`, `exclude = hash`, and purpose = Prefetch or Playback.
If it fails with 507 **and** the request is Playback: drop every incomplete,
non-paused prefetch entry other than this key (deselect it in the backend and
delete the entry). If at least one was dropped, persist and run `S-EVICT`
again with purpose Playback. Otherwise → 507.
**An existing incomplete entry** when `free < minFreeBytes` → 507 `noDisk`.

### 4.3 `S-MAINT`: maintenance tick (every 5 s; never concurrent; under the mutation lock)

1. For every live torrent: mark finished selected files `Complete`.
2. A torrent whose selected files are all complete, with no readers, pending
   requests or direct readers, idle for more than `idleReleaseMs` (default
   60 s) → **park** (stop in the backend, keep the data).
3. Forget direct-reader records that have been idle for more than
   `idleReleaseMs`.
4. If anything completed: persist, reset the prefetch retry timer to 0, and
   wake prefetch (if a prefetch run is in progress, flag it to run again).
   Then start prefetch if anything completed, or if a cursor exists and the
   retry timer has elapsed.
5. If `free < minFreeBytes`: run `S-EVICT` with `need = 0` and purpose
   Maintenance. If that fails: mark every non-Complete entry of every live
   torrent `Failed(noDisk)` and stop those torrents.

Shell housekeeping (not part of the pure `maintain`): a backend torrent in our
category that has no store entry, no in-flight ensure, no readers or pending
requests and no eviction in progress, and that has been idle for more than
`idleReleaseMs`, is removed from the backend **without deleting its data**
(`remove(delete_data = false)`); its cached layout and access records are
forgotten. A torrent of unknown age gets a full `idleReleaseMs` from first
sight. Torrents outside our qBittorrent category are never listed, stopped or
removed.

### 4.4 `S-START`: startup

1. Load entries. Remove stale prefetches: an entry that is not paused, has
   intent Prefetch, and (prefetch disabled OR no cursor OR `parent ≠ cursor.id`)
   is demoted to Playback if Complete, otherwise dropped.
2. Re-ensure every non-paused entry that is `Downloading` or
   `Failed(metadataTimeout)`. A failure marks the entry `Failed(<reason>)`,
   unless the torrent was paused meanwhile or the error is `torrentStopped`.
3. Kick prefetch.

---

## 5. Prefetch (`core/prefetch.rs`)

### 5.1 `S-MEANINGFUL`

A GET whose range length is ≥ `min(len, 65536)`. HEAD is never meaningful.

### 5.2 `S-CURSOR`: recording playback

Only when prefetch is enabled (`prefetchEpisodes` 1–3; 0 disables it).
At startup a persisted cursor is still loaded and validated (`series`/`anime`
with a series id), and then, when `prefetchEpisodes = 0`, cleared **in memory
only**: the file on disk is not rewritten while prefetch is disabled.

- If the played item is not `series`/`anime` with an id matching
  `^tt\d+:\d+:\d+$`: if a cursor exists, clear it, bump the generation, clear
  the window, cancel obsolete prefetches and persist.
- Else, if `(kind, id)` differs from the cursor: the new cursor is
  `{ kind, id, hash, sourceId, metadataSource }`. Keep `metadataSource` only
  if it's the same kind and the same series. Bump the generation, clear the
  window, reset the retry timer, cancel obsolete prefetches, persist.
- **Cancel obsolete:** for each prefetch entry that is not paused and not
  Complete, whose `(kind, id)` ≠ the cursor's: if the backend reports it done,
  mark it Complete; otherwise deselect it and drop the entry.

### 5.3 `S-ORDER`: following episodes

From the meta `videos`: keep those with a string `id`, `season > 0` and
`episode > 0` (integers). A **duplicate id or a duplicate (season, episode)**
→ no prefetch (empty list). Sort by (season, episode). Take the `n` entries
after the current id. If the current id isn't found → empty.

### 5.4 `S-PREFETCH`: the loop (one run at a time; a wake request during a run triggers an immediate re-run)

1. Nothing to do if disabled, there's no cursor, the service is closing, or
   `now < retryAt`.
2. If the current `(kind, id)` has no Complete entry → retry in 60 s.
3. Metadata sources = the configured `metadataSource` plus sources whose
   manifest serves `meta` for (kind, series id). If the cursor has a remembered
   `metadataSource`, use only that one. The first source whose meta (`id` equals
   the series id, if present) contains the current id wins; remember it in the
   cursor and persist.
4. Generation changed → abort. If resolved, window = next ids. Empty → retry in 60 s.
5. For each next id, in order:
   - an existing non-Failed entry of `(kind, nextId)`: paused → retry 60 s;
     Complete → continue to the next id; Downloading → retry 60 s;
   - otherwise list streams (S-STREAMS) for `nextId`, decode the links, and
     stable-sort them: same hash as the cursor first, then same sourceId. For
     each candidate: if `fileIdx` is absent, resolve metadata and require
     **exactly one** video file (otherwise skip the candidate); then admit and
     select it with intent `Prefetch { parent: cursor.id }`. Stop at the first
     success. Errors move on to the next candidate. A stale generation aborts.
   - No candidate selected → retry 60 s. Selected but not Complete → retry 60 s
     (episodes are fetched **one at a time**, each must complete before the
     next).
6. Retry in 60 s.

The loop wakes when a file completes (retry reset), after a meaningful
playback, after a resume, and when `retryAt` is reached.

---

## 6. Configuration keys (Node JSON, kept for drop-in)

`host, port, baseUrl, token, cacheDir, stateDir, maxCacheBytes, minFreeBytes,
prefetchEpisodes (0–3, default 1), metadataSource, sources[{name?, manifestUrl,
manifest?}], defaultTrackers, metadataTimeoutMs (90000), idleReleaseMs
(60000), maintenanceIntervalMs (5000), addonRefreshMs (60000)`. New: `backend:
{ kind: "qbittorrent", url, username, passwordFile, category }` or
`{ kind: "native", listenPort (4240), dht (true), upnp (false), maxStreams
(64) }`. Keys for the other backend kind are ignored with a warning, as are
`autoDiscoverAddons, preventSleep, language, stremioProfileDir`. The
environment variable `STREMIO_LOCAL_DEBRID_CONFIG` is accepted as an alias of
`STREMIO_DEBRIEF_CONFIG`.

**Sources are described inline; manifests are never fetched.** Each
`sources[]` entry is `{ manifestUrl, manifest?, name? }`: `manifestUrl` is an
http(s) URL whose path ends with `/manifest.json`; `manifest` is an optional
addon manifest `{ id?, name?, resources?, types?, idPrefixes? }`. With no
`manifest`, the source uses the default
`{ name, resources: ["stream"], types: ["movie","series","anime","other"] }`
(no `id`, no `idPrefixes`). `manifestUrl` is used verbatim as the base URL:
its query string is kept, and stream/meta requests only rewrite the path, so
the query is forwarded unchanged. Sources are de-duplicated by `manifestUrl`; an
entry is skipped when its manifest id is `local.stremio.cache`, when it points
back at this server (same port, path under `/<token>/`), or when its manifest
declares neither a `stream` nor a `meta` resource. A source serves `meta`
only when its manifest declares a `meta` resource. `metadataSource` is a
synthetic source with the manifest
`{ name: "Metadata", resources: ["meta"], types: ["series","anime"] }`, placed
first for metadata lookups. `addonRefreshMs` no longer triggers any refresh
(auto-discovery is dropped) but still sets the reported
`sources.json.refreshSeconds`.

`token`: `[A-Za-z0-9_-]{24,128}`. `baseUrl`: http(s), trailing slashes
stripped. `maxCacheBytes > 0`, `minFreeBytes ≥ 0`. The timing knobs exist so
tests can shrink them.

---

## 7. Test plan

### 7.0 Test quality (non-negotiable)

- **A test must be able to fail for a plausible bug.** Before writing one, name
  the regression it would catch. If there isn't one, don't write it.
- **Forbidden:** tests that restate the implementation (asserting the exact
  calls a function makes, or mirroring its logic); tests of constructors,
  getters, `Display`/`serde` derives, trivial conversions or the type system;
  snapshot tests of whole HTML pages; mocks asserting interaction order when
  the outcome can be observed instead.
- **No duplicate coverage.** Each rule is tested at the **lowest level that can
  observe it**: pure rules in L1, wiring and concurrency in L2, real-backend
  behaviour in L3, Node equivalence in L4. An L2 test doesn't re-check the
  branches of a rule L1 already covers. It checks that the rule is wired in.
- **Table-driven** for rule families (ranges, classification, eviction
  eligibility, episode order): one test function, many rows, each row named.
- **Property tests** only for real invariants (range/piece arithmetic,
  eviction plan safety), with a small, fast case budget.
- **Deterministic:** no sleeps as synchronization. Poll with a timeout, or use
  the FakeBackend and WebSeed gates. No wall-clock dependencies in L1 (time is
  a parameter).
- The catalogue in §7.5 is the **upper bound** for L2/L4. Adding a scenario
  needs the orchestrator's approval.

### 7.1 Content rules (non-negotiable)

- **Automated tests use only data the tests generate themselves**
  (deterministic pseudo-random bytes from a fixed seed, written to temp
  directories). They are delivered by a **local web seed on 127.0.0.1**, or by
  a local seeding client. No test contacts a public tracker, DHT, public swarm,
  Torrentio or any real addon. qBittorrent test profiles disable DHT, LSD, PeX
  and UPnP and bind to loopback only.
- The **optional manual smoke test** (§7.6) is not provided; add these files
  if you run one. It may only use **Creative Commons–licensed media** from an
  official distributor. Examples: Blender Foundation open movies (*Big Buck
  Bunny*, *Sintel*, *Tears of Steel*, CC BY). Use the torrent the rights
  holder publishes. Record the title, licence and source URL in
  `tests/smoke/CONTENT.md`. Never use any other content, never use a real
  Torrentio query, and never commit downloaded media.

### 7.2 Levels

| Level | Where | Runs by default | Purpose |
|---|---|---|---|
| L1 unit | `#[cfg(test)]` in `src/core/*` | yes | Every rule in §3.3, 3.4, 4, 5 as a row in a table-driven test. `proptest` for ranges, pieces and eviction invariants |
| L2 integration | `tests/it/{streams,playback,admin,cache,prefetch,restart}.rs` | yes | Real HTTP server (random port), real SQLite (temp), **FakeBackend**, MockAddon |
| L3 adapter | `tests/it/qbit.rs` | `#[ignore]` | Real `qbittorrent-nox` + local web seed (QBITTORRENT.md §5) |
| L4 differential | `tests/it/parity/*.rs` | `#[ignore]` | The same scenarios against the **Node app** and **stremio-debrief + real qBittorrent**; normalized results compared |

All of these are in **one test binary**: `cargo test --test it` (add
`-- --ignored` for L3/L4). Unit tests live in the library's own test binary.

### 7.3 Test support (`tests/it/support/`)

- `content(seed, len) -> Vec<u8>`: deterministic bytes.
- `TorrentBuilder`: builds single- or multi-file `.torrent` bytes (v1,
  configurable piece length, `url-list`, private flag) **in Rust**. It returns
  `(bytes, InfoHash)` and is cross-checked against `core::parse_torrent_file`.
- `WebSeed`: an axum static server for the content, with Range support and an
  optional **throttle** (bytes/s) and **gate** (block until released), used to
  test stream-while-downloading and waiting for pieces.
- `MockAddon`: an axum server with a programmable `/manifest.json`,
  `/stream/{type}/{id}.json`, `/meta/{type}/{id}.json` and `.torrent` URLs. It
  records requests, and can fail or delay per route.
- `FakeBackend`: implements `DownloadBackend` (ARCHITECTURE §5.2), writes real
  files under `cacheDir/<hash>/…` as "pieces arrive" (scripted or timed), and
  can inject metadata delay or never-arriving metadata, failures, and
  `stop`/`remove` latency.
- `TestServer`: starts `stremio-debrief` in-process (lib API) with a temp
  config, overridable timings (`maintenanceIntervalMs`, `idleReleaseMs`,
  `metadataTimeoutMs`), and a fake disk-free probe for low-disk scenarios.
- `Target` (L4 only): `trait Target { base_url(); restart(); downloads(); stop(); }`
  with two implementations:
  - `NodeTarget`: runs the wrapper `tests/it/fixtures/node-target.mjs` with
    `STREMIO_LOCAL_DEBRID_CONFIG=<tmp config>` on a free port. The wrapper
    imports `createService` from `<node-repo>/server.mjs` and `WebTorrent` from
    `<node-repo>/node_modules/webtorrent/index.js`, reads the config, and calls
    `createService(config, { client: new WebTorrent({ dht: false, lsd: false,
    tracker: false, natUpnp: false, natPmp: false, utp: false, utPex: false })
    })`, then calls `close()` on `SIGINT`/`SIGTERM`. It must **not** run
    `node server.mjs` directly: the default client enables DHT and LSD, which
    violates §7.1. The Node app's `node_modules` must be installed. The dev
    shell provides `nodejs_24` and the env var `STREMIO_LOCAL_DEBRID_SRC`.
  - `DebriefTarget`: runs the `stremio-debrief` binary plus a throwaway
    `qbittorrent-nox`.

  Both targets get the same `.torrent` pre-placed at
  `stateDir/torrents/<hash>.torrent` (both apps prefer a stored torrent file
  over a magnet). The torrent's `url-list` points at the shared `WebSeed`, so
  neither app needs a peer.

### 7.4 Differential comparison (L4)

Scenarios are written once against `Target` and run once per target. Results
are normalized and compared field by field:

- **Streams JSON:** compare `streams[*]` after decoding each play link to its
  descriptor and replacing `name`/`description` wording with structural
  markers (`cached|downloadable`, the source label). Compare order,
  deduplication, merged trackers, `behaviorHints`, `cacheMaxAge`.
- **Byte responses:** status, the header set from §3.4 (values exact except
  `Content-Type` for octet-stream fallbacks), and the **SHA-256 of the body**,
  which must equal the hash of the generated content slice.
- **Error responses:** status and error key. Map the message to its key using
  each app's message table.
- **`downloads.json`:** compare the **sequence of states** observed by polling
  (with timeouts) and the final snapshot fields `infoHash, filename, status,
  prefetch, paused, bytes`. Ignore `peers`, `speed` and `path`, and allow
  transient `metadata`/`verifying` differences (D5).
- **Filesystem:** the final file set under `cacheDir/<hash>/` (relative paths
  and sizes). Partial files are compared only for existence.

A scenario **passes** when both targets produce equal normalized results. Any
difference is a failure unless the scenario declares it as an expected
difference referencing a `D#` from §1.2.

### 7.5 Scenario catalogue (main flows)

Each row is a test, with an L2 version against FakeBackend and, where marked,
an L4 differential version.

| ID | Scenario | Covers | L4 |
|---|---|---|---|
| P-01 | Manifest shape and types union with a source declaring `anime` (via an inline `manifest`) | S-MANIFEST | ✓ |
| P-02 | Wrong token → 404; OPTIONS → 204 with CORS headers; POST with a foreign Origin → 403; uppercase hash → 400 | §2 | ✓ |
| P-03 | Stream classification: hex, base32, magnet, `torrentUrl`, `.torrent` url, plain http (dropped), invalid fileIdx (dropped), oversized `.torrent` (dropped) | S-CLASSIFY | ✓ |
| P-04 | Two sources (with inline manifests) return the same hash and fileIdx with different trackers → one stream, merged trackers, first-source position kept; one failing source is tolerated | S-STREAMS 4 | ✓ |
| P-05 | A Complete entry appears first as stored with ✓; a downloadable one gets ↓; Torrentio order preserved | S-STREAMS 1,5 | ✓ |
| P-06 | Forged link → 403; tampered payload → 403; bad hash inside a validly signed payload → 400; a **Node-issued golden link** decodes | S-LINK | partial (golden: L2) |
| P-07 | Cold play: HEAD → 200 and length, no entry; invalid range → 416 with `bytes */N`, no entry; `bytes=0-0` → 206 with the right byte, entry created and downloading; only the selected file is downloaded (the other file in a multi-file torrent stays absent or zero) | S-PLAY-2, S-RANGE | ✓ |
| P-08 | Stream while downloading: throttled web seed, a full GET returns the exact bytes (SHA-256) | S-PLAY-2.8 | ✓ |
| P-09 | Disconnect mid-stream → the download continues to Complete | S-PLAY-2.8 | ✓ |
| P-10 | Cached play with the backend **stopped** (qBittorrent killed / FakeBackend failing): GET, HEAD, ranges, suffix range all served | S-PLAY-1 | ✓ |
| P-11 | Cached file missing, truncated, swapped for a symlink, or outside the torrent dir → falls back to the backend path (no 500) | S-PLAY-1 | L2 only |
| P-12 | Untargeted descriptor (no fileIdx) picks the largest non-sample video; an explicit fileIdx is honoured | S-PLAY-2.5 | ✓ |
| P-13 | Pause: during an active stream → 409 `torrentBusy`; idle → 303, the backend is stopped, data kept, survives restart; play incomplete → 409; play complete file → 200; resume → finishes | S-CTRL | ✓ |
| P-14 | Evict: busy → 409; idle → 303, directory and stored torrent file gone, stream shows ↓ again | S-CTRL | ✓ |
| P-15 | Restart while downloading → resumes and completes; paused stays paused | S-START | ✓ |
| P-16 | Metadata never arrives (magnet without a stored torrent, no peers; shrunk timeout) → 504, partial data kept; retried once at startup | S-PLAY-2.3, S-START | ✓ |
| P-17 | Cache limit: a new playback evicts the least recently used Complete torrent; one accessed < 60 s ago is kept; a protected episode is kept for Maintenance but not for Playback; a paused one is never evicted | S-EVICT | L2 (+ one L4 smoke) |
| P-18 | Playback admission drops an incomplete prefetch to make room; prefetch admission never evicts recent or protected data → 507 | S-EVICT admission | L2 |
| P-19 | Low disk (fake free-space probe): maintenance evicts, otherwise marks `noDisk` and stops | S-MAINT 5 | L2 |
| P-20 | Prefetch happy path (a port of the Node `prefetch-service` test): play E1 meaningfully → after Complete, E2 is prefetched (`prefetch: true`); no E3 until E2 is played; playing E2 clears its prefetch flag and fetches E3 | S-PREFETCH | ✓ |
| P-21 | Prefetch respects pause: a season pack paused → playing cached E2 does not resume it or prefetch E3; resume → E3 prefetched | S-PREFETCH, S-CTRL | ✓ |
| P-22 | Prefetch ordering: duplicate positions → none; specials (season 0) skipped; crosses a season boundary; probes (`bytes=0-0`, HEAD) don't move the cursor | S-ORDER, S-MEANINGFUL | L1/L2 |
| P-23 | Switching shows or movies cancels incomplete obsolete prefetches; restart with `prefetchEpisodes=0` demotes Complete prefetches and drops incomplete ones | S-CURSOR, S-START | ✓ |
| P-24 | Candidate preference: the same season-pack hash, then the same source | S-PREFETCH 5 | L2 |
| P-25 | Torrentio URL with `realdebrid=…\|sort=qualitysize` → the request goes to the stripped path; a warning is logged | D2 | L2 only |
| P-26 | `downloads.json` shape and status precedence | S-DOWNLOADS | ✓ |
| P-27 | `s_stream_range_bytes_exact` | S-STREAM | L2 only |
| P-28 | `s_stream_client_disconnect_releases_reader` | S-STREAM | L2 only |
| P-29 | `s_stream_torrent_removed_mid_read` | S-STREAM | L2 only |
| P-30 | `s_stream_shutdown_ends_pending_read` | S-STREAM | L2 only |
| P-31 | `l3_native_round_trip` | — | L3 only |
| P-32 | `l3_native_magnet_metadata` | — | L3 only |
| P-33 | `s_stream_native_seek_first_byte` | S-STREAM | L3 only |
| P-34 | `l3_native_restart_resumes` | — | L3 only |
| P-35 | `l3_native_play_through_service` | — | L3 only |
| P-36 | `l3_native_select_widen_narrow` | — | L3 only |
| P-37 | `s_metadata_first_poll_is_prompt` | S-PLAY-2.3 | L2 only |
| P-38 | `s_metadata_wait_does_not_spin_past_deadline` | S-PLAY-2.3 | L2 only |

### 7.6 Manual smoke test (optional, CC content only)

Not provided. If you add one, `tests/smoke/README.md` should describe it:
with the user's consent, on a dev machine (not in CI), add a **Creative
Commons** title (§7.1) through a `MockAddon` stream that points at the rights
holder's official torrent, then play it through the real stack on a TV. This
checks real-swarm behaviour that loopback tests can't cover. It is never
automated and never runs against Torrentio.

### 7.7 Exit criteria for "parity reached"

1. All L1 and L2 tests pass in CI (`cargo test`).
2. `cargo test --test it -- --ignored` passes locally in the dev shell: L3 and
   every ✓ L4 scenario, with no undeclared differences.
3. A one-week side-by-side run on the target host: the old service on its
   port, the new one on a second port, with the same addon list. Only
   declared differences are observed.
4. The documents are updated for every divergence that was found.
