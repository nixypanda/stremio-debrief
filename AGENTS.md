# AGENTS.md

`stremio-debrief` is a single-crate Rust service that acts as a personal
debrid addon for Stremio. See [README.md](README.md) for what it does.

Read before changing code:

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): principles, layout, shell invariants, dependencies.
- [docs/BEHAVIOUR.md](docs/BEHAVIOUR.md): the observable spec and the test levels. Rule anchors (`S-…`) appear in test names.
- [docs/BACKENDS.md](docs/BACKENDS.md): qBittorrent safety rules and API facts, librqbit facts. Read it before touching `src/backend/`.
- [docs/GUIDE.md](docs/GUIDE.md): user-facing configuration. Update it when a config key or NixOS option changes.

## Commands

```sh
nix develop                         # toolchain, sqlite, qbittorrent-nox, nodejs_24
scripts/check.sh                    # fmt --check, clippy -D warnings, check-core, comment quota, cargo test
cargo test --test it -- --ignored   # L3 (real qBittorrent, librqbit) and L4 (differential vs Node); needs nix develop
nix build                           # package
nix flake check
```

`scripts/check.sh` must pass before work counts as done. L3/L4 tests are slow
and `#[ignore]`d; run them when you touch `src/backend/`, `service/` or the HTTP
contract.

## Hard rules

1. **Core is pure.** `src/core/**` must pass `scripts/check-core.sh`: no
   `tokio`, `reqwest`, `sqlx`, `sea_query`, `axum` or `rustix`, no clock, no
   filesystem, no `std::net`; only `std::{collections, fmt, num, ops, path
   (non-IO methods), str, sync, cmp, convert, error, hash, iter, borrow,
   time::Duration}`.
2. **Principles** in ARCHITECTURE (functional core, parse don't validate,
   invalid states unrepresentable) are reviewed strictly. Decisions live in the
   core; the shell gathers inputs and executes.
3. **One crate, one integration binary** (`tests/it/main.rs`). Don't add crates,
   workspaces, or test files outside `tests/it/`.
4. **Cohesive modules.** A new file needs a reason; don't split into one type per file.
5. **Dependencies** only from the ARCHITECTURE table. Ask the owner first.
6. **Comment quota: 10 for the whole repo** (every `//`, `///`, `//!`, `/* */`,
   SQL `--`, shell/Nix `#` and template `{#`; a `#!` shebang doesn't count).
   Used: 0. `scripts/check.sh` fails above 10. Don't spend one without asking;
   record any granted one in the table below. Markdown is exempt.
7. **Judicious tests.** Each test names the regression it catches (BEHAVIOUR §10).
   Delete tests that restate the implementation, test derives or constructors,
   or duplicate lower-level coverage.
8. **Test data and network.** Tests use self-generated data served from
   127.0.0.1. No public trackers, DHT, Torrentio or real addons, ever. A manual
   smoke test may use only Creative Commons media, with the owner's consent.
9. **Hands off.** Don't modify `../stremio-local-debrid` (the differential-test
   oracle, read-only), `~/.dotfiles` or any host. Don't deploy, push or open PRs
   unless asked. Network use is limited to crates.io, Nix caches and docs sites.
10. **Never log** the token or a backend URL.

Comment ledger (file:line, why the code can't say it): none.

## Ask the owner first

- A change to the observable HTTP contract or the signed play-link format.
- A new dependency, or a change to a decision recorded in ARCHITECTURE.
- Anything touching a real host, real torrent content, or the dotfiles.
- A spec ambiguity BEHAVIOUR.md and the code don't settle.

## Known issues and open items

- **Flaky L3:** `tests/it/qbit.rs::l3_qbit_round_trip` failed once under heavy
  parallel load and passed 13 later runs. Cause unknown, evidence points at the
  harness. Unverified candidate fixes (port allocator, startup retry, longer
  phase deadlines) sit on the local branch `flaky-l3`, unmerged.
- **Native restart:** a partial download restarts from zero progress
  (fastresume bitfield flush threshold). Owner decision pending on `fastresume=false`.
- **qBittorrent ordering** is best-effort by nature; don't try to fix it with priority 7.
- **Licence** is undecided: the copied frontend credits the original Node project (MIT).
- **Optional, not started:** importer for the original app's `downloads.json` and `playback.json`.
