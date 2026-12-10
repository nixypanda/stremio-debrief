# Behaviour

What the service does, observably. Rule anchors (`S-…`) appear in test names
(`s_evict_…`), so keep them stable; `pNN_…` tests are numbered scenarios named
for what they do. Configuration is in [GUIDE.md](GUIDE.md); code structure is
in [ARCHITECTURE.md](ARCHITECTURE.md).

## 1. HTTP contract

All routes live under `/<token>/`; anything else is 404 `notFound`.

| Method | Path | Response |
|---|---|---|
| OPTIONS | any | 204, CORS headers only |
| GET/HEAD | `manifest.json` | addon manifest (§2) |
| GET/HEAD | `stream/<type>/<id>.json` | `{ streams, cacheMaxAge: 30, staleRevalidate: 0, staleError: 0 }` (§3) |
| GET/HEAD | `play/<link>/<filename>` | the video bytes (§5); `<filename>` is ignored |
| GET/HEAD | `downloads.json` | `{ downloads, cacheBytes, cacheLimitBytes }` (§7) |
| GET/HEAD | `sources.json` | `{ mode: "manual", refreshedAt: null, refreshSeconds, sources: [{ id?, name, types }] }` |
| GET/HEAD | `/`, `configure`, `guide` | HTML dashboard or guide |
| GET/HEAD | `assets/<logo.png\|icon.svg\|style.css>` | static, `Cache-Control: private, max-age=3600` |
| POST | `torrents/<hash>/<pause\|resume\|evict>` | 303 to `/<token>/`; on error, the dashboard with the error status |

- Other methods on GET routes: 405 `invalidMethod`. Non-POST on a control route: 405.
- Control routes: an `Origin` that differs from the origin of `baseUrl` is 403
  `invalidSource`. `<hash>` must be 40 lowercase hex characters, else 400 `invalidTorrent`.
- Only `manifest.json`, `stream` and `assets` are strict about segment count.
  The rest match on the leading segment and ignore trailing ones.
- `sources.json` `name` is `manifest.name || entry name || manifest.id || "Torrent"`;
  `types` is the de-duplicated union of the `stream` and `meta` resource types.
  The synthetic `metadataSource` is not listed.
- Every response carries CORS headers (`Allow-Origin: *`, methods `GET, HEAD, OPTIONS`,
  headers `Range, Content-Type`, expose `Content-Length, Content-Range, Accept-Ranges`,
  `Allow-Private-Network: true`). JSON also sends `Cache-Control: no-store`.
- Errors outside the dashboard are `{ "error": <message> }`. Keys: `notFound`,
  `invalidMethod`, `invalidSource`, `invalidTorrent`, `unsafePath`, `missingVideo`,
  `invalidRange`, `torrentPaused`, `torrentBusy`, `evictBusy`, `torrentStopped`,
  `metadataTimeout`, `cacheFull`, `noDisk`, `foreignTorrent`. Wording lives in
  `messages.json`. Unknown errors are 502 with the text. If headers were already
  sent, the connection is dropped.

### Signed play link (`S-LINK`)

`<link> = <payload>.<sig>`; `payload = base64url_nopad(JSON descriptor)`;
`sig = base64url_nopad(HMAC-SHA256(key = token, msg = payload))`.

- At most 16384 characters, else 400 `invalidSource`. A missing `.` or a bad
  signature is 403 `invalidSource` (constant-time compare, canonical unpadded text only).
- Payload decoding accepts padding and either base64 alphabet; stray characters are rejected.
- Descriptor: `infoHash` (40 hex), `fileIdx` (u32 or absent), `sources` (strings;
  trackers prefixed `tracker:`), `webSeeds`, `private`, `filename`, `sourceId`,
  `type`, `id`. Unknown fields are ignored. A bad `infoHash` or `fileIdx` is 400 `invalidTorrent`.
- URL: `<baseUrl>/<token>/play/<link>/<percent-encoded filename or "video">`.
- The link format is frozen: `tests/it/fixtures/golden-link.txt` holds a link
  issued by the original Node app, so links Stremio stored earlier keep working.

## 2. Manifest (`S-MANIFEST`)

`id: "stremio.debrief"`, name "Stremio Debrief", `resources: ["stream"]`,
`catalogs: []`, `behaviorHints: { configurable: true, p2p: true }`, logo under
`assets/`. `types` is `["movie","series","anime","other"]` plus the types of
every configured source. Manifests are never fetched: sources are described
inline in the config (GUIDE §Sources).

## 3. Streams (`S-STREAMS`)

For `(type, id)`:

1. **Stored first.** Every `Complete` file entry whose origin is `(type, id)`
   becomes a stream named `"<Name> ✓\n<Cached>"`, with `notWebReady: true`,
   `filename`, `videoSize`, `bingeGroup: "debrief-stored"`.
2. **Sources.** Ask every source whose manifest serves `stream` for this type and
   id (`types` absent or containing the type; `idPrefixes` absent or prefixing the
   id), in parallel. A failing source is logged and skipped.
3. Each source stream goes through `S-CLASSIFY`; survivors are named
   `"<Name> <✓ if a Complete entry has this hash (and fileIdx) else ↓>\n<stream name or source name>"`,
   with `bingeGroup: "debrief-" + (stream bingeGroup || source name)`.
4. **Dedup** by `(infoHash, fileIdx ?? -1)`: the first stream keeps its position;
   its link is re-signed with the union of `sources` and `webSeeds` and `private = a || b`.
5. **Order** is first-seen: stored, then sources in config order, then each
   source's own order. Never re-sorted (this preserves Torrentio's sort).

Torrentio URLs: debrid keys (`realdebrid`, `alldebrid`, `premiumize`,
`debridlink`, `easydebrid`, `offcloud`, `putio`, `torbox`, `debridoptions`) are
stripped from the path with a warning, so torrent streams come back; the rest
of the path is used verbatim.

### Classify (`S-CLASSIFY`), applied in order

| Input | Result |
|---|---|
| `fileIdx` present and not a non-negative integer | dropped |
| `infoHash` of 40 hex or 32 base32 characters | torrent with that hash |
| `url` matching `^(stream-)?magnet:` (any case) | parse the magnet |
| `torrentUrl`, or an http(s) `url` whose path ends `.torrent` | fetch (8 s, ≤ 16 MiB, `behaviorHints.proxyHeaders.request` as headers), parse, store at `stateDir/torrents/<hash>.torrent`; any failure drops it |
| anything else | dropped |

The descriptor lowercases the hash, merges `stream.sources` with magnet/torrent
trackers (`tracker:`), carries the torrent's web seeds and private flag, and
sets `filename = behaviorHints.filename || torrent name`.

## 4. Ranges (`S-RANGE`)

| Header (file length N) | Result |
|---|---|
| absent | 200, `0..N-1` |
| `bytes=a-b` | 206, `a..min(b, N-1)` |
| `bytes=a-` | 206, `a..N-1` |
| `bytes=-k`, k > 0 | 206, `max(0, N-k)..N-1` |
| `bytes=-0`, `bytes=-`, multi-range, malformed | 416 |
| `a ≥ N` or `b < a` | 416 |

416 carries `Content-Range: bytes */N`. Success carries `Content-Type`,
`Accept-Ranges: bytes`, `Content-Length`, `Content-Disposition: inline; filename*=UTF-8''…`,
`Cache-Control: private, max-age=0`, and `Content-Range` on 206. HEAD sends the
same headers without a body. `Content-Type` comes from one case-insensitive
extension table (mkv `video/x-matroska`, mp4 `video/mp4`, m4v, avi, webm, mov,
ts/m2ts `video/mp2t`, vtt, jpg, png, mp3, zip; else `application/octet-stream`).

## 5. Play (`S-PLAY`)

**S-PLAY-1, direct cached path.** Taken when the descriptor has an explicit
`fileIdx`, exactly one entry matches `(hash, fileIdx)`, and it is `Complete`.
Wait out any eviction of the hash, then register a direct reader (protects the
torrent from eviction). Open safely: the path must resolve under
`cacheDir/<hash>`, `O_NOFOLLOW`, a regular file, size equal to the stored
length. **Any failure falls through to S-PLAY-2.** The backend is never
contacted, so cached files play while the backend is down or the torrent is paused.

**S-PLAY-2, backend path.**

1. Eviction in progress: 409 `evictBusy`. Torrent paused: 409 `torrentPaused`.
2. Ensure the torrent in the backend (single-flight per hash), preferring the
   stored `.torrent` over a magnet built from the descriptor. Trackers are the
   configured defaults (unless private) plus the descriptor's.
3. Wait for metadata. Timeout `metadataTimeoutMs` (default 90 s) gives 504
   `metadataTimeout` and removes the torrent without deleting data. The timeout
   applies only to magnets. Once metadata is ready, export it to
   `stateDir/torrents/<hash>.torrent` (mode 0600) for every torrent. Removed
   while waiting: 409 `torrentStopped`.
4. Unsafe relative path: 400 `unsafePath`.
5. Choose the file: the explicit `fileIdx`, else the largest video file whose
   name doesn't match `\bsample\b`. None, or zero length: 404 `missingVideo`.
6. Parse the Range **before** creating any entry. HEAD and 416 create no entry.
7. On GET: if meaningful (§8), record playback first (cancels obsolete
   prefetches, persists the cursor), then admit (§6), select the file, upsert the
   entry (`Complete` if the backend already has it, else `Downloading`), persist,
   wake prefetch. A non-meaningful GET (e.g. `bytes=0-0`) still creates the entry
   and starts the download.
8. Stream bytes as pieces arrive; a read at offset X waits only for the pieces
   covering X. Readers protect the torrent from pause and eviction. **The
   download continues after the client disconnects.**

### Controls (`S-CTRL`), under the mutation lock; unknown hash is 404

- **pause:** readers or pending requests give 409 `torrentBusy`. Otherwise stop
  in the backend, keep data, mark finished files `Complete`, record each file's
  `paused_downloaded`, set `Paused`. Persisted across restarts. Complete files
  still play; incomplete ones give 409. Prefetch never resumes a paused torrent.
- **resume:** set `Active`, re-select every non-Complete file, wake prefetch.
- **evict:** maintenance running, an eviction in progress, metadata resolving,
  or any reader/pending request gives 409 `evictBusy` immediately. Otherwise
  remove from the backend, delete `cacheDir/<hash>` and the stored `.torrent`,
  drop the entries. Partial data is deleted too.

## 6. Cache policy

`allocated` = Σ file lengths of all entries; `free` = `statvfs(cacheDir)` available bytes.
A need **fits** when `allocated + need ≤ maxCacheBytes` and `free ≥ need + minFreeBytes`.
A **protected episode** is an entry of the cursor's kind whose id is the cursor's or in the prefetch window.

### Eviction (`S-EVICT`) for `need`, `exclude`, `purpose` (Playback, Prefetch, Maintenance)

1. Candidates: hashes with at least one `Complete` entry, minus `exclude`.
   Sort Complete entries (Playback: prefetch entries first; always ascending
   per-entry `last_access`), then keep the first entry per hash.
2. Walk until it fits. Skip a hash that is being evicted, has direct readers, is
   paused, or is not eligible:
   - readers or pending requests: not eligible;
   - live in the backend with torrent-level `last_access` under 60 s ago: not
     eligible, unless speculative (purpose Playback and every entry a Complete
     prefetch). The 60 s is fixed and is not `idleReleaseMs`;
   - any entry not Complete: not eligible;
   - purpose other than Playback and any protected episode: not eligible.
3. Evict: remove from the backend, delete the directory and entries, persist,
   re-measure `free`.
4. Still no fit: 507 `cacheFull`.

**Admission** of a new `(hash, idx)` runs eviction with `need = len`,
`exclude = hash`. On 507 for a Playback request, drop every incomplete, non-paused
prefetch entry other than this key (deselect, delete), persist, and evict again.
An existing incomplete entry with `free < minFreeBytes` gives 507 `noDisk`.

### Maintenance tick (`S-MAINT`, every `maintenanceIntervalMs`, never concurrent, under the mutation lock)

1. Mark finished selected files `Complete`.
2. Park (stop, keep data) a torrent whose selected files are all complete, with
   no readers, idle longer than `idleReleaseMs`.
3. Forget direct-reader records idle longer than `idleReleaseMs`.
4. If anything completed: persist, reset the prefetch retry timer, wake prefetch.
   Start prefetch if a cursor exists and the retry timer elapsed.
5. If `free < minFreeBytes`: evict with `need = 0`, purpose Maintenance. If that
   fails, mark every non-Complete entry of live torrents `Failed(noDisk)` and stop them.

Shell housekeeping: a backend torrent in our scope with no store entry, no
ensure in flight, no readers and idle longer than `idleReleaseMs` is removed
from the backend without deleting data.

### Startup (`S-START`)

1. Load entries. Demote stale prefetches (not paused, intent Prefetch, and
   prefetch disabled or no cursor or `parent ≠ cursor.id`) to Playback if
   Complete, otherwise drop them.
2. Re-ensure every non-paused entry that is `Downloading` or `Failed(metadataTimeout)`.
   Failures mark `Failed(<reason>)`, unless paused meanwhile or `torrentStopped`.
3. Kick prefetch.

## 7. `downloads.json` item (`S-DOWNLOADS`)

`{ infoHash, paused, filename, status, prefetch, bytes, downloaded, progress, peers, speed, path, error }`,
one per file entry in insertion order.

- `status`, first match: `paused`; `complete` if the job is complete; `metadata`
  or `verifying` from the live phase; `complete` if the file is done; else the job status (`downloading` or `error`).
- `downloaded` is `bytes` if the file is done or the job complete; for a paused,
  incomplete job it is `paused_downloaded`; otherwise `max(0, file.downloaded)`.
- `progress = bytes ? downloaded / bytes : 0`. `error` is omitted while `metadata` or `verifying`.
- `cacheBytes` = Σ entry lengths; `cacheLimitBytes = maxCacheBytes`.

## 8. Prefetch

Enabled by `prefetchEpisodes` 1–3 (0 disables it).

- **Meaningful (`S-MEANINGFUL`):** a GET whose range length is ≥ `min(len, 65536)`. HEAD never is.
- **Cursor (`S-CURSOR`):** a meaningful play of a `series`/`anime` item with id
  `tt<digits>:<season>:<episode>` becomes the cursor `{ kind, id, hash, sourceId, metadataSource }`.
  A different item bumps the generation, clears the window, resets the retry timer,
  cancels obsolete prefetches (mark Complete if the backend reports done, else
  deselect and drop) and persists. Any other item clears an existing cursor.
  With prefetch disabled the cursor is cleared in memory only.
- **Order (`S-ORDER`):** from the meta `videos` keep entries with a string `id`
  and integer `season > 0`, `episode > 0`. A duplicate id or duplicate
  (season, episode) gives an empty list. Sort by (season, episode) and take the
  next `n` after the current id; unknown current id gives empty.
- **Loop (`S-PREFETCH`),** one run at a time, a wake during a run re-runs:
  1. Stop if disabled, no cursor, closing, or `now < retryAt`.
  2. Current item has no Complete entry: retry in 60 s.
  3. Resolve metadata: the configured `metadataSource` plus sources serving
     `meta` for the kind; a remembered cursor source is used alone. The first
     source whose meta contains the current id wins and is remembered.
  4. For each next id in order: an existing non-Failed entry is skipped if
     Complete, otherwise retry in 60 s (paused or downloading). Else list streams
     (S-STREAMS), stable-sort candidates (same hash as the cursor, then same
     sourceId), and for each: if `fileIdx` is absent require exactly one video
     file; admit and select with intent `Prefetch { parent: cursor.id }`; stop at
     the first success. A stale generation aborts.
  5. Episodes are fetched one at a time: no candidate, or not yet Complete, means retry in 60 s.
  Wakes: a file completes, a meaningful play, a resume, `retryAt` reached.

## 9. Configuration rules

Keys, defaults and examples are in [GUIDE.md](GUIDE.md). Parsing rules:

- `token`: `[A-Za-z0-9_-]{24,128}`. `baseUrl`: http(s), trailing slashes stripped.
  `maxCacheBytes > 0`, `minFreeBytes ≥ 0`. Numbers are JSON integers.
  `metadataSource` must parse as a URL when set.
- Unknown keys, the other backend kind's keys, and the legacy
  `autoDiscoverAddons`, `preventSleep`, `language`, `stremioProfileDir` are ignored with a warning.
- Sources: `manifestUrl` is an http(s) URL ending `/manifest.json`, used verbatim
  (its query is forwarded). `manifest` (optional) is `{ id?, name?, resources?, types?, idPrefixes? }`;
  without it the source serves `stream` for all four types. Sources are
  de-duplicated by `manifestUrl`, and skipped when they point back at this
  server or declare neither `stream` nor `meta`. A source serves `meta` only if
  its manifest says so. `metadataSource` is a synthetic meta source for
  `series` and `anime`, consulted first.

## 10. Testing

| Level | Where | Default | Covers |
|---|---|---|---|
| L1 unit | `#[cfg(test)]` in `src/core/*` | yes | every rule above, table-driven; `proptest` for ranges, pieces, eviction safety |
| L2 integration | `tests/it/*.rs` | yes | real HTTP server, real SQLite (temp), `FakeBackend`, `MockAddon` |
| L3 adapters | `tests/it/{qbit,native}.rs` | `#[ignore]` | real `qbittorrent-nox` or an in-process librqbit seeder, local web seed or tracker |
| L4 differential | `tests/it/parity/` | `#[ignore]` | the same scenarios against the original Node app (`STREMIO_LOCAL_DEBRID_SRC`, `node`), normalized and compared |

Run L3/L4 with `cargo test --test it -- --ignored` inside `nix develop`.
L4 runs Node through `tests/it/fixtures/node-target.mjs` with DHT/LSD off.
Anything else that differs from Node is a declared difference in the scenario:
config strictness, proper video content types, debrid-key stripping,
foreign-torrent refusal (qBittorrent), the manifest id, and base64 play-link strictness.

Test support lives in `tests/it/support/`: deterministic `content(seed, len)`,
`TorrentBuilder` (v1 `.torrent` with `url-list`), `WebSeed` (Range, throttle,
gate), `MockAddon`, `FakeBackend`, `TestServer` (overridable timings and a fake
free-space probe), plus the qBittorrent and librqbit harnesses.

### Test quality bar

- A test must be able to fail for a plausible bug; name it before writing.
- No tests that restate the implementation, test constructors, getters, derives,
  conversions or the type system, no whole-page HTML snapshots, and no
  interaction-order mocks when the outcome is observable.
- Test each rule at the lowest level that can observe it; L2 checks wiring, not
  branches L1 already covers.
- Table-driven for rule families; property tests only for real invariants.
- Deterministic: poll with a timeout or use gates, never sleep to synchronize;
  time is a parameter in L1.
- Test names carry the anchor: `fn p07_cold_play_head_and_ranges`,
  `fn s_evict_eligibility_table`.

### Test content rules

Automated tests use only data they generate, served from 127.0.0.1. No public
trackers, DHT, swarms, Torrentio or real addons. qBittorrent test profiles
disable DHT, LSD, PeX and UPnP and bind to loopback. An optional manual smoke
test may use only Creative Commons media from its official distributor (for
example Blender open movies), never committed, and only with the owner's consent.
