# stremio-debrief

A Stremio addon that turns your home server into a personal debrid service. It
offers torrent streams from your addons as local sources, hands the
downloading to a backend you already run (qBittorrent first; the backend is
pluggable), and streams the file to your TV over HTTP while it downloads. It
keeps a size-bounded cache and prefetches the next episode.

It is a Rust rewrite of `stremio-local-debrid` and targets Linux only.

**Status:** design complete, implementation not started.

- [AGENTS.md](AGENTS.md): build playbook
- [docs/CONTEXT.md](docs/CONTEXT.md): background and decisions
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): structure and types
- [docs/PARITY.md](docs/PARITY.md): behaviour spec and parity test plan
- [docs/QBITTORRENT.md](docs/QBITTORRENT.md): backend contract
- [docs/STATUS.md](docs/STATUS.md): task board
