# Status board

Owned by the orchestrator. One line per task from AGENTS.md §4.
States: `todo`, `doing (<agent/branch>)`, `review`, `done`, `blocked (<reason>)`.

## Open questions for the user

Decisions needed from the owner: (1) licence of this repository (the copied frontend credits the MIT-PoU Node project); (2) whether to build the optional Node cache importer (T9.2); (3) whether to run the Creative Commons smoke test (PARITY 7.6) on a real TV.

## Known issues

- `tests/it/qbit.rs::l3_qbit_round_trip` failed once in a full `--ignored` run under heavy parallel load and passed in 13 later attempts (12 under artificial load). Root cause not found; see docs/L3-FLAKE.md. Unverified candidate changes (port allocator, startup retry, longer phase deadlines, polling after add) are on the local branch `flaky-l3` and were not merged. Investigation paused by the owner.
- (qBittorrent backend only) Head-of-file pieces could arrive late or scattered because `select` used file priority 7, which bypasses libtorrent's sequential order; fixed by selecting files at normal priority. Residual limitation: sequential mode is best-effort on slow swarms, and the qBittorrent Web API exposes no piece deadlines. The native backend is unaffected: it drives the picker from the reader. Live verification results are recorded in the orchestrator's session; the L3 flake note above is unrelated.
- Native backend: partial downloads restart from zero progress after a restart (bitfield flushed only every 16 MiB or on finish; see docs/NATIVE.md "Findings during implementation (T10.3)"). Owner decision pending on `fastresume=false`.

## Comment ledger (quota 10; ARCHITECTURE §1.5)

| # | file:line | why the code cannot say it |
|---|---|---|
| | | |

Used: 0 / 10

## Tasks

| Task | State | Notes |
|---|---|---|
| T0.1 Cargo.toml | done |  |
| T0.2 flake.nix | done |  |
| T0.3 module skeleton | done |  |
| T0.4 scripts + it skeleton | done |  |
| T1.1 core/torrent | done |  |
| T1.2 core/stremio | done |  |
| T1.3 core/cache | done |  |
| T1.4 core/prefetch | done |  |
| T2.1 config | done |  |
| T2.2 store | done |  |
| T3.1 addons | done |  |
| T4.1 backend trait + FakeBackend | done |  |
| T4.2 qBittorrent backend + L3 | done | verified against qBittorrent 5.3.1; ownership checks on every mutation |
| T5.1 service | done | two adversarial rounds; split into service/{mod,streaming,maintenance}.rs |
| T6.1 http | done |  |
| T6.2 templates/assets | done |  |
| T6.3 main | done |  |
| T7.x L2 suite | done | 85 default integration tests |
| T8.1 parity targets | done |  |
| T8.2 parity scenarios | done | 19 Node-differential scenarios plus 3 real-qBittorrent tests; run with --ignored |
| T9.1 Nix package/module | done | evaluated for x86_64-linux; not built or booted on Linux |
| T9.2 Node cache import | todo (optional) | optional; not started (needs the owner decision) |
| T9.3 README | done |  |
| T10.0 Spike: verify NATIVE-PLAN §1 | done | see docs/NATIVE.md |
| T10.1 Docs and dependency | done | `librqbit-core` needs `default-features = false, features = ["sha1-ring"]` or the two SHA-1 backends clash |
| T10.2 Trait and service | done |  |
| T10.3 NativeBackend | done | L3 harness in tests/it/native.rs; findings (16 MiB bitfield flush threshold, ~5 s widen-while-live piece delay) in docs/NATIVE.md "Findings during implementation (T10.3)" |
| T10.4 Config, main, Nix | done |  |
| T10.5 Review and wrap-up | review |  |
