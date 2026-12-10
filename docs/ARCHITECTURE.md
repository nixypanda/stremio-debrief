# Architecture

How the code is organised and why. Behaviour is in [BEHAVIOUR.md](BEHAVIOUR.md),
backend details in [BACKENDS.md](BACKENDS.md). Types and signatures live in
the code; this file covers what the code can't say.

## Principles (mandatory, in priority order)

1. **Functional core, imperative shell.** Every decision (what to evict, which
   stream to offer first, what prefetch does next, whether a request is
   admitted) is a pure, synchronous function in `src/core/`. It takes snapshots
   and the current time as arguments and returns values or `Action`s. The shell
   (`service/`, `http.rs`, backends) gathers inputs, calls the core and executes
   the result. The core never does IO, reads a clock or spawns tasks.
2. **Parse, don't validate.** Untrusted input (config, HTTP paths and headers,
   addon JSON, qBittorrent JSON, SQLite rows, `.torrent` bytes) becomes core
   types once, at the boundary. Past it, nothing re-checks a `String`. A
   function that checks and returns `bool` or `()` is a smell; write
   `fn parse(x) -> Result<T, E>`.
3. **Make invalid states unrepresentable, pragmatically.** Enums with data
   instead of `bool` plus `Option`; newtypes with private fields and checked
   constructors; transitions that consume `self`; `serde` via
   `#[serde(try_from = …)]`. Stop when the types are harder to use than the bug
   they prevent.
4. **Cohesion over granularity.** One module per concept, not per type.
5. **Code speaks; comments are rationed** (10 for the whole repo, see AGENTS.md).
6. **Judicious tests** (BEHAVIOUR §10).

Enforced by tooling: `scripts/check-core.sh` (core allowlist, see AGENTS.md),
no `unwrap()`/`expect()` outside tests and `main.rs` startup (an `expect("<reason>")`
on a by-construction invariant is fine), no `async-trait` (use
`fn x(&self) -> impl Future<Output = T> + Send`), clippy `-D warnings`.

## Layout

```
src/
  main.rs         CLI/env → Config → store, backend, addons → Debrief::start → serve
  lib.rs          module declarations only
  core/           pure
    torrent.rs    identity, layout, pieces, .torrent/magnet parsing
    stremio.rs    content ids, addons, stream classification and ordering, signed play links
    cache.rs      cache model, admission, eviction, maintenance, startup actions
    prefetch.rs   playback cursor, episode order, prefetch state machine
  stdx/          pure generic: collections, time, measures/ranges, safe paths, encoding, bencode
  config.rs       RawConfig (serde) → Config
  backend/        DownloadBackend trait + AnyBackend; qbittorrent.rs; native.rs
  addons.rs       manifests, /stream, /meta, .torrent download; DTO → core types
  store.rs        SQLite persistence (sqlx + sea-query)
  service/        Debrief<B>: mod.rs (live state, mutations), streaming.rs, maintenance.rs
  ui.rs, http.rs  askama pages; axum router, range responses
templates/, assets/, migrations/, nix/, scripts/
tests/it/         one integration binary (main.rs); support/
```

## Shell invariants

These are easy to break and invisible in signatures:

- **One mutation lock.** Entry mutations (admission, pause, resume, evict,
  maintenance) run under it. Persist first, then call the backend.
- **Single-flight ensure per hash.** Concurrent plays of one torrent share one
  `ensure` and one metadata wait.
- **Read guards.** Every backend-path reader and direct reader registers a
  guard; pause, evict and park refuse (or skip) while any exist. Guards drop when
  the response ends.
- **Eviction gate.** An in-progress eviction is visible to play (waits or 409)
  and to control routes (409). `evict` answers 409 immediately instead of
  queueing behind the lock.
- **Prefetch driver** runs one at a time with a generation counter: any cursor
  change bumps it and in-flight runs abort at their next check.
- **Streaming never waits on the lock** once the file is selected; a pending
  backend read must be abandonable on pause, remove and shutdown (BACKENDS).
- **Cache rules are in the core.** The shell may not re-derive eligibility or
  ordering; it feeds `plan_eviction`, `admit`, `maintain` and `on_startup` and
  executes the `Action`s.

## Persistence

SQLite at `<stateDir>/state.db`, migrations in `migrations/`, applied at startup.
Queries are built with sea-query and run through sqlx without `query!` macros
(no `DATABASE_URL`). A row that doesn't parse into core types is an error,
never silently dropped. Torrent metainfo is stored beside it at
`<stateDir>/torrents/<hash>.torrent`.

## Error mapping

Core and shell errors are typed enums (`thiserror`). `http.rs` maps them to the
status and message key table in BEHAVIOUR §1; unknown errors are 502. Errors and
logs never include the backend URL (reqwest errors are stripped with
`without_url`), and the token must not appear in logs at any level.
`RUST_LOG` is honoured through `EnvFilter`, default `info`.

## Dependencies

Only these; anything new needs the owner's approval and a line here.

| Crate | Use |
|---|---|
| `tokio`, `axum`, `http-body` 1 | runtime, HTTP; `PlayStream` implements `Body` over an mpsc receiver |
| `reqwest` (rustls) | addons and qBittorrent |
| `librqbit`, `librqbit-core` 9.1.0 | native backend |
| `sqlx` 0.9, `sea-query` 1, `sea-query-sqlx` 0.9 | SQLite (system lib via `sqlite-unbundled`); **not** `sea-query-binder` |
| `serde`, `serde_json`, `url`, `thiserror` | DTOs, config, errors (core may use them) |
| `hmac`, `sha1`, `sha2`, `subtle`, `base64`, `data-encoding` | play-link signing, info hashes, base32 (pure, core OK) |
| `tracing`, `tracing-subscriber` | logging |
| `askama` | dashboard and guide |
| `rustix` (fs) | `statvfs` for free space |
| `clap` | CLI (`main.rs` only) |
| dev: `tempfile`, `proptest` | tests |

There is no bencode crate: `core/torrent.rs` has a lenient reader that accepts
unsorted dictionary keys and exposes the raw `info` byte span, and the info
hash is the SHA-1 of those bytes, never of a re-encoding. The flake links
nixpkgs' `aws-lc` so `aws-lc-sys` doesn't compile its bundled sources.
