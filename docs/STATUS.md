# Status board

Owned by the orchestrator. One line per task from AGENTS.md §4.
States: `todo`, `doing (<agent/branch>)`, `review`, `done`, `blocked (<reason>)`.

## Open questions for the user

Decisions needed from the owner: (1) licence of this repository (the copied frontend credits the MIT-PoU Node project); (2) whether to build the optional Node cache importer (T9.2); (3) whether to run the Creative Commons smoke test (PARITY 7.6) on a real TV.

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
