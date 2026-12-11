# stremio-debrief

A Stremio addon that turns your home server into a personal debrid service.

Stremio addons like Torrentio list torrents. Paid debrid services download
them for you and stream the result. stremio-debrief does the same thing with
your own machine and disk: pick a stream in Stremio, and it downloads the
torrent and plays the file to your TV over HTTP while it is still downloading.

## Why

- **No subscription.** Your server, your bandwidth, your disk.
- **Fast starts.** The built-in torrent engine fetches the pieces around the
  playback position, so seeking and formats that need data from the end of the
  file (MKV, some MP4) don't wait for a sequential download.
- **Bounded.** The cache stays under a size limit and a free-space reserve;
  least-recently-used finished torrents are evicted, and anything being watched
  or still downloading is protected.
- **Binge-friendly.** The next episode is fetched ahead of time.

## How it works

1. Stremio asks stremio-debrief for streams. It queries the addons you
   configured (Torrentio, for example) and offers their torrents as
   **Stremio Debrief** sources, with ✓ for ones already on disk.
2. When you press play, it adds the torrent to the torrent engine, selects only
   the file you chose (also inside season packs), and serves it with HTTP range
   requests.
3. Finished downloads stay cached and play instantly next time.

The torrent engine is either **embedded** (librqbit, the default, nothing else to
install) or an **external qBittorrent**. A dashboard at `/<token>/` shows
downloads and lets you pause, resume or evict them.

It doesn't transcode, and it doesn't talk to a paid debrid service.

## Quickstart (NixOS)

```nix
services.stremio-debrief = {
  enable = true;
  settings.baseUrl = "http://192.168.1.50:7810";   # an address your TV can reach
  settings.host = "0.0.0.0";
  openFirewall = true;
};
```

Then read the addon URL from `/var/lib/stremio-debrief/addon-url.txt` and paste
it into Stremio. Full setup, configuration, qBittorrent and troubleshooting are in
**[docs/GUIDE.md](docs/GUIDE.md)**.

## Status

Linux only. The state is stored in SQLite and the addon URL is signed with a
secret token, so keep the token private. Contributors and coding agents: see
[AGENTS.md](AGENTS.md).
