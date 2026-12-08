# AGENTS.md: build playbook for stremio-debrief

This repository is built by an **orchestrator agent** (Sonnet) that hands
small, well-specified tasks to **worker agents** (cheaper models), then
reviews and integrates their work. This file is the orchestrator's playbook.
Workers receive a *task packet* (§5) and need only the documents it
references.

## 1. Read first (orchestrator: all of these; workers: as referenced in the packet)

1. [docs/CONTEXT.md](docs/CONTEXT.md): why the project exists, settled decisions, open proposals.
2. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): layout, principles, types, dependencies.
3. [docs/PARITY.md](docs/PARITY.md): the behaviour spec (§1–6) and the test plan (§7).
4. [docs/QBITTORRENT.md](docs/QBITTORRENT.md): backend contract and safety rules.
5. [docs/STATUS.md](docs/STATUS.md): the live task board. The orchestrator owns it.

Behavioural reference (read-only): `../stremio-local-debrid` at commit
`ab6e3f5`, mainly `server.mjs`, `prefetch.mjs`, `addons.mjs`, `torrents.mjs`
and `test/*.mjs`. If PARITY.md is ambiguous, the Node code decides.

## 2. Hard rules (every agent)

1. **Principles:** functional core and imperative shell; parse, don't
   validate; invalid states unrepresentable (ARCHITECTURE §1). Reviewers reject
   any diff that violates them.
2. **`src/core/` is pure.** `scripts/check-core.sh` must pass.
3. **One crate, one integration-test binary** (`tests/it/main.rs`). Don't add
   crates, workspaces or files under `tests/` outside `tests/it/`.
4. **Cohesive modules.** Don't split a module into one-type-per-file. A new
   file needs a reason in the PR description.
5. **Dependencies** only from ARCHITECTURE §3. Anything else needs the
   orchestrator's approval and an entry in CONTEXT.md.
6. **Legal and network rules for tests (PARITY §7.1):** only self-generated
   data served from 127.0.0.1. No public trackers or DHT, no Torrentio, no real
   addons. The manual smoke test uses only Creative Commons media, with the
   user's consent.
7. **Don't copy backend code** from the Node repo (CONTEXT P1). Port behaviour
   from the spec. The **frontend** (dashboard/guide markup, wording in
   `messages.json`, CSS, logo and icon) **may be copied** as-is.
8. **Hands off:** never modify `../stremio-local-debrid`, `~/.dotfiles`, or any
   host. Don't deploy, push or open PRs. Don't contact external services
   except crates.io, the Nix caches and documentation sites.
9. **Quality gate** before a task counts as done: `scripts/check.sh`
   (fmt-check, clippy `-D warnings`, check-core, `cargo test`). L3/L4 tests
   run with `cargo test --test it -- --ignored` in `nix develop`.
10. **Test names carry the spec anchor** (`fn p07_cold_play_head_and_ranges`,
    `fn s_evict_eligibility_table`), not comments.
11. **Comment quota: 10 for the entire codebase** (ARCHITECTURE §1.5). Every
    `//`, `///`, `//!`, `/* */`, SQL `--` and shell/Nix `#` counts; a `#!`
    shebang doesn't. Use a comment only when absolutely necessary (an
    external quirk or a concurrency subtlety the code can't express). A worker
    that wants one **asks the orchestrator**, who records it in the ledger in
    `docs/STATUS.md` or refuses. `scripts/check.sh` fails above 10.
12. **Judicious tests** (PARITY §7.0). No low-quality tests: nothing that
    restates the implementation, tests constructors, getters, derives or the
    compiler, or duplicates coverage from another level. Every test must be
    able to catch a plausible behaviour regression; the worker states which
    one in its report. Reviewers delete tests that don't meet this bar.

## 3. Escalate to the user (the orchestrator asks; workers never decide)

- A spec ambiguity the Node code doesn't settle, or a deliberate behaviour
  change not listed in PARITY §1.2.
- A new dependency, a change to a settled decision, or anything that touches
  the target host or the dotfiles.
- Anything involving real torrent content (only the CC smoke test, §7.6).

## 4. Phases and tasks

Dependencies are explicit. Tasks marked **∥** inside a phase can run in
parallel (use separate git worktrees, one branch per task, merged by the
orchestrator). Assign the hardest tasks (★) to the strongest model available,
or have the orchestrator do them.

### Phase 0: scaffold (orchestrator)

- T0.1 `Cargo.toml` (deps from ARCHITECTURE §3 at the latest compatible
  versions; `[lib] doctest = false`; `[[test]] name = "it"`),
  `rust-toolchain.toml` (stable), `.gitignore`.
- T0.2 `flake.nix`: devShell with the Rust toolchain, `pkg-config`, `sqlite`,
  `qbittorrent-nox`, `nodejs_24`, `STREMIO_LOCAL_DEBRID_SRC=../stremio-local-debrid`.
  Package output: `rustPlatform.buildRustPackage`.
- T0.3 Module skeleton exactly as in ARCHITECTURE §2: files with **type and
  function signatures only**, so later tasks can compile against them. No
  module docs (comment quota). Bodies may be `todo!()` in this phase only.
- T0.4 `scripts/check.sh` (fmt-check, clippy, check-core, **comment count ≤ 10**,
  tests) and `scripts/check-core.sh`, and `tests/it/main.rs` with empty modules.
- Done when: `nix develop -c scripts/check.sh` passes (with `todo!()`s not executed).

### Phase 1: functional core

- T1.1 ★ `core/torrent.rs`: all types and functions in ARCHITECTURE §4.2, plus
  L1 tests (S-RANGE table, pieces, RelPath, choose, magnet, `.torrent`
  parsing). Needs a tiny in-module `.torrent` encoder for its tests. The full
  `TorrentBuilder` comes later.
- T1.2 ∥ `core/stremio.rs` (needs T1.1): §4.3, plus L1 for S-CLASSIFY,
  S-STREAMS ordering/dedup/merge, Torrentio stripping and play-link
  encode/decode. **Golden link:** the orchestrator generates a Node-issued link
  once (`nix develop`, run Node's `playURL` with token
  `golden-token-0123456789abcdef` on a fixed descriptor) and commits it to
  `tests/it/fixtures/golden-link.txt` with the descriptor JSON.
- T1.3 ∥ ★ `core/cache.rs` (needs T1.1): §4.4, plus L1 for every S-EVICT,
  admission, S-MAINT and S-START rule, plus proptest invariants.
- T1.4 ∥ `core/prefetch.rs` (needs T1.1, the types from T1.2): §4.5, plus L1
  for S-MEANINGFUL, S-CURSOR, S-ORDER, candidate ranking and the step machine.
- Done when: all L1 tests pass. The orchestrator checks the rule coverage
  against PARITY §3.3–5 line by line.

### Phase 2: persistence and config (needs Phase 1)

- T2.1 ∥ `config.rs`: RawConfig → Config (PARITY §6), with tests for each
  rejection and for the ignored-key warnings.
- T2.2 ∥ `store.rs` + `migrations/0001_init.sql`: sqlx + sea-query +
  sea-query-sqlx. Round-trip tests on a temp DB; a corrupt row → error.

### Phase 3: addons (needs T1.2)

- T3.1 `addons.rs`: manifests, streams, meta, `.torrent` fetch (timeouts,
  cap, proxy headers), stored torrent files. Plus `tests/it/support/mock_addon.rs`
  and its L2 tests.

### Phase 4: backends (needs T1.1)

- T4.1 ∥ `backend/mod.rs` (trait, types, AnyBackend) +
  `tests/it/support/fake_backend.rs`, with self-tests.
- T4.2 ∥ ★ `backend/qbittorrent.rs`: QBITTORRENT.md. Unit tests with JSON
  fixtures. Then `tests/it/support/{web_seed,torrent_builder,qbit}.rs` and the
  `#[ignore]` L3 test. **First step:** verify the API facts in QBITTORRENT.md
  against the installed `qbittorrent-nox` and record differences.

### Phase 5: service (needs Phases 2–4) ★

- T5.1 `service.rs`: live state, mutation lock, single-flight ensure, read
  guards, eviction gate, action executor (persist, then backend), maintenance
  loop, prefetch driver with generations, startup. This is the most
  concurrency-sensitive part, so do it as one task by the strongest agent,
  reviewed against `server.mjs` by the orchestrator.

### Phase 6: HTTP and UI (needs T5.1)

- T6.1 `http.rs`: routes, parsing extractors, range responses with the
  wait-for-pieces loop, CORS, the error mapping (ARCHITECTURE §6, PARITY §2).
- T6.2 ∥ `templates/` + `assets/`: dashboard (downloads table,
  pause/resume/evict forms, install link) and guide. Port `ui.mjs` to askama
  and copy `messages.json` wording, `style.css`, `logo.png` and `icon.svg`
  from the Node repo. Drop the macOS- and wizard-specific guide text. Low
  effort; no redesign.
- T6.3 `main.rs`: CLI (`--config`, env `STREMIO_DEBRIEF_CONFIG` /
  `STREMIO_LOCAL_DEBRID_CONFIG`), tracing, signal handling, graceful shutdown.

### Phase 7: L2 integration suite (needs Phase 6)

- T7.x ∥ one task per test file in PARITY §7.2 (streams, playback, admin,
  cache, prefetch, restart), covering every P-xx row with an L2 entry. Workers
  port the matching Node tests' intent, not their code.

### Phase 8: L4 differential parity (needs Phase 7)

- T8.1 `tests/it/parity/target.rs`: `NodeTarget`, `DebriefTarget` and the
  normalizers (PARITY §7.3–7.4).
- T8.2 ∥ the scenarios marked ✓ in PARITY §7.5.
- Done when: PARITY §7.7 items 1–2 hold.

### Phase 9: packaging (needs Phase 8)

- T9.1 Nix package + NixOS module (`services.stremio-debrief`, mirroring the
  Node module's options plus `qbittorrent.*`, the shared group and
  permissions, hardening, `tokenFile`, `configFile`). Add a `nixosTest` if it's
  cheap.
- T9.2 (optional, ask the user) importer: Node `downloads.json` +
  `playback.json` → SQLite, and re-adding torrents to qBittorrent for
  recheck (CONTEXT P3).
- T9.3 `README.md` for end users.

## 5. Task packet template (orchestrator → worker)

```
TASK  T<id>: <title>
READ  docs/ARCHITECTURE.md §<x>; docs/PARITY.md §<y> (anchors: S-…, P-…); <Node file:lines for reference>
OWN   files you may create or modify: <exact list>
DON'T modify anything else; no new dependencies; no network beyond localhost
SPEC  <types/functions to implement, copied from the docs, plus any decisions already made>
TESTS <list of tests to write, each named after its spec anchor; nothing beyond this list without approval>
RULES no comments without orchestrator approval (quota: N of 10 left); tests per PARITY §7.0
DONE  `scripts/check.sh` passes; <extra commands>; short report: what was done, deviations,
      open questions, and for each test the regression it catches
```

Workers must stop and report instead of guessing when the spec is
ambiguous, a needed type is missing from another module, or a rule seems
wrong.

## 6. Review checklist (orchestrator, per merged task)

- [ ] Gates pass (§2.9); `check-core` is clean.
- [ ] No `String`/`u64` where a core newtype exists; no `bool` + `Option`
      combinations that should be an enum; constructors are private.
- [ ] Parsing happens at the boundary only; no re-validation further in.
- [ ] Decisions live in `core/`; the shell only gathers inputs and executes.
- [ ] Each spec rule touched has a test whose name carries its anchor.
- [ ] Tests meet PARITY §7.0: no restatements, trivial or duplicate tests.
      Delete offenders.
- [ ] No new comments outside the ledger; comment count ≤ 10.
- [ ] No copied Node backend code (frontend copying is fine); no non-local
      network in tests.
- [ ] Update STATUS.md; record any spec correction in PARITY.md.
