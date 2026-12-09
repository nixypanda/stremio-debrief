# Build report: stremio-debrief

Written 2026-12-09, at commit `0c3efcf`, after the first complete build.

This report covers what was built, how, and what was verified against the original Node app
(`stremio-local-debrid` at `ab6e3f5`). It also says what was **not** verified. The open test flake
has its own report in [L3-FLAKE.md](L3-FLAKE.md).

## 1. Result in one paragraph

A Rust rewrite of the Node app exists and passes its gates. It has about 10,700 lines of production
Rust, 74 unit tests, 89 default integration tests and 22 slow tests (3 against a real
`qbittorrent-nox`, 19 differential tests against the real Node app). Every module was reviewed by
an independent adversarial reviewer. The reviews found serious defects (section 5), all fixed. It
has not been run on Linux, on NixOS, against your real qBittorrent, Torrentio or Stremio, and the
original motivation (memory use) has not been measured.

## 2. What was built

Layout follows `docs/ARCHITECTURE.md`, with one change: `service` became a directory.

| Part | Files | Notes |
|---|---|---|
| Functional core | `src/core/{torrent,stremio,cache,prefetch}.rs` | Pure: no IO, clock or tasks. Enforced by `scripts/check-core.sh`. Own lenient bencode reader (Node accepts unsorted keys, the crate would not). |
| Config, store, addons | `src/{config,store,addons}.rs`, `migrations/0001_init.sql` | Config accepts the existing Node JSON. SQLite via sqlx + sea-query. Addon manifests are never fetched, as in Node. |
| Backend seam | `src/backend/{mod,qbittorrent}.rs` | `DownloadBackend` trait; one implementation, qBittorrent, checked against a live 5.3.1. |
| Service (the shell) | `src/service/{mod,streaming,maintenance}.rs` | Live state, serialized mutations, playback, eviction, maintenance, prefetch driver, shutdown. |
| HTTP and entry point | `src/http.rs`, `src/main.rs`, `src/ui.rs`, `templates/`, `assets/` | Same routes, headers and status codes as Node. Dashboard and guide copied from the Node frontend. |
| Packaging | `flake.nix`, `nix/`, `README.md` | Package, NixOS module (`services.stremio-debrief`), module check. |
| Quality gates | `scripts/check.sh`, `scripts/check-core.sh` | fmt, clippy `-D warnings`, core purity, comment quota (0 of 10 used), tests. |
| Specs | `docs/*.md` | Corrected against the Node code during the build (section 4). |

Declared behaviour differences from the Node app are D1 to D12 in `docs/PARITY.md` section 1.2
(for example: qBittorrent instead of WebTorrent, SQLite instead of JSON state, foreign qBittorrent
torrents are refused and never touched, mkv and similar get a real video MIME type).

## 3. How it was built

**Roles.** I acted as orchestrator only. Subagents did all implementation, test planning and
review; I wrote prompts, ran the gates, read diffs and decided what to merge. Models used, as you
specified: `opencode/deepseek-v4.1-flash-free` until its free quota ran out early in the session,
then `opencode-go/subq-savant-1.4-free` for everything else. Nothing paid was used.

**Pipeline per module.**

1. Test planner agent (separate from the implementer) wrote a plan: expected values, many checked
   by running the Node code, plus "traps" and signature gaps.
2. Implementer agent built it in its own git worktree, behind the shared gate.
3. A different adversarial reviewer attacked code and tests: differential fuzzing against Node,
   hand-made mutations, concurrency probes.
4. A fixer agent addressed the findings; each new test row had to be shown failing with the bug
   put back.
5. I merged only after `scripts/check.sh` passed on the merged tree, and I re-ran the key checks
   myself.

**Trust but verify.** Agent reports were wrong several times; my checks caught them:

- The first scaffold reported its core-purity script rejected `use std::fs;`. It did not (I ran
  the probe). The script was rewritten as an allowlist and re-probed.
- A cache fixer reported all reviewer mutants killed. I re-ran two myself and both survived; they
  were sent back and fixed.
- A fixer wrote the wrong description for a declared difference (D10); I corrected it.
- A merge surfaced a deterministic regression (`p18`) that the author's worktree had not shown;
  it was traced to the new orphan reclaimer and fixed.

**Spec corrections.** The docs written before the build disagreed with the Node code in about 17
places; per the project rule the Node code won. The largest: manifests are never fetched; playback
is recorded before cache admission; the stored `.torrent` is saved for magnets too; pause stores
downloaded bytes; Node's WebTorrent client must be started with DHT disabled for tests.

## 4. What was tested, and against what

"Original" means the Node app at `ab6e3f5`. Evidence comes at six levels.

| Level | Count | What it proves | Against the original? |
|---|---|---|---|
| L1 unit tests (pure core, config, store, UI, HTTP helpers) | 74 | Each behavioural rule as a table, plus one property test for eviction safety | Expected values were derived by **running the Node functions** (range parser, `encodeURIComponent`, magnet and `.torrent` parsing, `\bsample\b`, link signing), not from the docs |
| L2 integration (real HTTP server, real SQLite, scriptable fake backend, mock addons) | 89 default tests, incl. 23 service concurrency tests and harness self-tests | Scenarios P-01 to P-26 of the spec, wiring and concurrency | Scenarios ported from the intent of Node's own tests; no Node process involved |
| L3 adapter | 3, `#[ignore]` | The qBittorrent adapter against a real `qbittorrent-nox` 5.3.1 (loopback, DHT/PeX/LSD/UPnP off, self-generated data, foreign torrents untouched) | No |
| L4 differential | 19, `#[ignore]` | Same scenario against the **real Node app** and the **real Rust binary with real qBittorrent**; normalized results compared field by field | **Yes, directly** |
| Golden link | 1 fixture | A play link issued by the real Node code decodes and plays | Yes |
| One-off reviewer harnesses | not committed | Differential fuzzing against Node code, see below | Yes |

### L4 differential suite (the direct comparison)

Scenarios (spec IDs): P-01 manifest and type union, P-02 token/CORS/Origin/hash errors, P-03 stream
classification, P-04 duplicate merge and failing source, P-05 stored-first order, P-07 cold play
(HEAD, ranges, only the selected file downloaded), P-08 streaming while downloading, P-09 disconnect
keeps downloading, P-10 cached play with the backend stopped, P-12 largest non-sample video,
P-13 pause/resume, P-14 evict, P-15 restart, P-16 metadata never arrives, P-17 cache limit,
P-20 prefetch chain, P-21 prefetch respects pause, P-23 switch show and restart with prefetch off,
P-26 `downloads.json` shape and status order.

What is compared: stream JSON after decoding each play link (order, dedup, merged trackers,
`behaviorHints`), byte responses (status, header set, SHA-256 of the body equal to the generated
content), error status and message keys, the sequence of `downloads.json` states and its final
fields, and the final file set on disk. Both apps are started from the same config and the same
stored `.torrent` files.

Result: **19 of 19 equal** in the last full run, apart from the declared differences. The one L4
test that did flake (P-07, a race in the test's own comparison) was fixed and passed 5 of 5 runs.

**Safety of these tests.** Content is deterministic generated bytes served from `127.0.0.1`. The Node
app is only started through a wrapper that disables DHT, LSD, trackers, UPnP, NAT-PMP, uTP and PEX
and refuses to start otherwise. Every scenario then checks (with `lsof`) that neither process has
a UDP socket or a non-loopback connection. qBittorrent's preferences are asserted before anything
is added.

### Differential checks by reviewers (not committed)

Temporary harnesses compared Rust against the real Node code on generated inputs. These found real
bugs (section 5) and then were discarded.

| Area | Volume |
|---|---|
| Range header parser | about 3,200 rows, equal up to a documented 2^53 edge |
| Magnet parsing | 4,000 random magnets; only two documented classes differ |
| `.torrent` parsing and info hash | 120 canonical torrents, hashes equal |
| Signed play links, both directions | 4,200 Node-signed and 2,000 Rust-issued links |
| Stream classification and listing (`present`) | 3,000 and 600 random cases |
| Cache eviction, admission, maintenance, startup | 14,000 random states, same evictions in the same order |
| Prefetch loop against the real Node `runPrefetch` | 1,200 random scenarios, 0 divergences |
| HTTP router, raw TCP | many path, method, header and Range variants |

### Not verified against the original

- **Memory and CPU.** The stated motivation (RSS about 125 MB for Node versus an expected 10 to
  20 MB) was never measured. It is a claim, not a result.
- **Performance** (throughput, startup, behaviour at thousands of torrents) beyond a two-minute
  leak soak on the fake backend.
- **Dashboard and guide pages** (declared D4; only escaping and the button set are tested).
- **`peers` and `speed` values** (come from a different engine).
- **Real swarms, real Torrentio, a real TV.** The optional Creative Commons smoke test was not run
  and its supporting files were not written; they need your consent.
- **Node's own test suite** was read for intent, not executed against the Rust code.
- **Linux and NixOS.** The module evaluates for x86_64-linux; no Linux build, boot or sandboxed test
  run happened (no builder available). Everything ran on macOS.
- **Your qBittorrent**: its real settings (queueing, temp paths, share limits) were simulated, not
  used.
- **The one-week side-by-side run** required by the spec's exit criteria.

## 5. Defects found by review (all fixed)

These are the findings that mattered most; each is covered by a test that fails without the fix.

- **Data safety, critical:** a backend torrent reference of `all` turned a delete into
  qBittorrent's "all torrents", which on a shared instance would have deleted every torrent and its
  files. The reference is now a typed info hash, so it cannot be built. Separately, several
  mutating calls acted on torrents outside our category; every mutation now re-checks ownership.
  A symlink inside the cache directory could have redirected a delete to a sibling directory.
- **Concurrency, critical:** a client disconnect could cancel an operation after qBittorrent
  accepted it but before the database was written, leaving a download the app could not see.
  After a restart, a manual evict could delete the data but leave the torrent in qBittorrent.
  Shutdown could abort an eviction between those two steps. A stream cut by shutdown could end
  cleanly with fewer bytes than promised.
- **Parity with Node:** stored streams lost their trackers and private flag; the cached mark was
  computed over the wrong set; `bingeGroup` used the wrong name; JSON responses lacked
  `Cache-Control: no-store`; request paths were not normalized like Node; maintenance acted on
  paused torrents; the Torrentio warning for stripped debrid keys was missing.
- **Security:** debrid keys survived stripping in five encodings; secrets reached `Debug` output
  and logs through tracker URLs and a backend URL query string; a new cache directory would have
  been unwritable for a separate qBittorrent user, and the state database was world-readable.
- **Robustness:** quadratic de-duplication let a hostile 16 MiB torrent burn minutes of CPU
  (50,000 trackers now take 0.17 s); addon responses had no size cap; shutdown could take 15 s and
  a second Ctrl-C was ignored; a store load could report corruption while another task was saving.
- **Test quality:** hand-made mutations survived the first test sets in nearly every module
  (for example 13 of 46 in the torrent module, 15 of 27 in addons). Each was closed with a
  new row and shown to fail when the bug is put back.

## 6. Size and effort

44 commits, one branch. Production Rust about 10,700 lines, roughly three times the 2.5 to 3.5
thousand the design estimated; much of the difference is review-driven hardening and rustfmt's
expansion. `service` is the largest (about 2,800 lines in three files); a behaviour-neutral
simplification pass cut only about 3% from its total, because the remainder carries real
concurrency logic. Test code is larger than production code.

## 7. What remains

1. Decide: repository licence (the copied frontend credits the Node project's MIT-PoU licence),
   the optional Node cache importer, and the Creative Commons smoke test.
2. Build and test on Linux, then run side by side with the Node app on a second port for a week
   (spec exit criterion 7.3). Nothing has been deployed.
3. Find the cause of the L3 flake ([L3-FLAKE.md](L3-FLAKE.md)).
4. Measure memory and CPU against the Node app so the original motivation is backed by data.
