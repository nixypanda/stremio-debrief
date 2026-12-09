# stremio-debrief

A Stremio addon that turns your home server into a personal debrid service.
It lists torrent streams from the addons you already use as **Stremio Debrief**
sources, hands the downloading to the torrent backend (the embedded native
engine by default, or qBittorrent), and streams the file to your TV over HTTP
while it downloads. The cache is size-bounded and the next episode can be
prefetched.

It is a Rust rewrite of `stremio-local-debrid`: the same addon URL shape,
routes, dashboard and cache layout, with the torrent engine pluggable:
librqbit embedded by default, or an external qBittorrent.

## What it does

- Serves a Stremio addon at `/<token>/manifest.json` and stream listings at
  `/<token>/stream/<type>/<id>.json`.
- Converts torrent streams (`infoHash`, magnet, `.torrent` URL, hex/base32
  hashes, trackers, web seeds) into cache sources.
- Adds torrents to the torrent backend, selects only the requested file (also
  inside season packs), and serves it with HTTP range requests.
- Keeps a cache bounded by `maxCacheBytes` and reserved free space
  `minFreeBytes`; completed least-recently-used torrents are evicted first,
  active readers and unfinished downloads are protected.
- Prefetches numbered next episodes when a source's manifest serves `meta`.
- Provides a dashboard and guide at `/<token>/`, plus `downloads.json` and
  `sources.json` status endpoints.

It does not transcode, and it does not talk to a paid debrid service.

## Differences from `stremio-local-debrid`

The behaviour specification is [docs/PARITY.md](docs/PARITY.md); the
user-visible differences are:

| Area | `stremio-local-debrid` | `stremio-debrief` |
| --- | --- | --- |
| Runtime | Node.js 24 | A single Rust binary |
| Download engine | Embedded WebTorrent | Embedded librqbit (native) or qBittorrent (pluggable backend) |
| State | `downloads.json` and `playback.json` | SQLite (`stateDir/state.db`); the Node state and cache are **not** imported |
| Addon discovery | Optional macOS Stremio account discovery | Manual `sources` only; `autoDiscoverAddons`, `preventSleep`, `language` and `stremioProfileDir` are accepted but ignored with a warning |
| Installer | Setup wizard and service installers | Headless configuration: a NixOS module, or a JSON file |
| Token | Any non-empty URL-safe string | 24-128 URL-safe characters |
| Cache budget | `maxCacheBytes: 0` accepted | `maxCacheBytes` must be greater than 0 |
| Torrentio debrid URLs | Dropped | Debrid keys are stripped, so torrent streams come back |
| Video content type | `application/octet-stream` for mkv/m4v/avi/m2ts | The proper video type |
| Sleep prevention | `caffeinate` on macOS | Not implemented |
| Torrent errors | Every entry of the torrent becomes `error` | The request reports the error and the entry keeps its state |

The addon URL format, the HTTP routes, the dashboard and guide, and the
`<cacheDir>/<infohash>/<torrent path>` cache layout follow the Node app. The
configuration format is a superset: it adds `backend` and keeps the old keys.

## Backends

`backend.kind` picks the torrent engine. Native is the default only in the
NixOS module; with a JSON config file there is no default and `backend.kind`
must be set explicitly.

### Native (default, recommended)

`native` embeds librqbit in stremio-debrief: no separate torrent client to
install, configure or share a cache group with. The piece picker is driven by
the reader, so the start of a file, seeks and reads far into a file (MKV cues,
an MP4 `moov` atom at the end) are served as soon as the pieces around the read
position arrive, instead of waiting for a sequential download to reach them.

The native session listens for peers on `listenPort` (default `4240`): open
TCP, and UDP as well when `dht` is on (the DHT uses the same port number).
`upnp` (default `false`) asks the router to forward that port instead.
`maxStreams` (default `64`) is the streaming capacity: the engine reserves
`maxStreams + 8` worker permits shared with piece writes, adds and hash
checks, so keep it above the number of simultaneous players you expect.

The `backend` object (the values shown are the defaults):

```json
{
  "kind": "native",
  "listenPort": 4240,
  "dht": true,
  "upnp": false,
  "maxStreams": 64
}
```

Known limits: web seeds (BEP 19) are not supported; memory use is higher than
a thin qBittorrent client — about 16 MiB RSS idle, and ~75 MiB RSS 500 ms
into streaming a 16 MiB file at 1 MiB/s, measured in-process with a test
seeder session included (an upper bound, not backend-only; not measured
with 64 open streams); a partial download may restart from zero progress
after a restart; and changing `cacheDir` while keeping `stateDir` is
refused at startup — move `<stateDir>/rqbit` away (torrents will be
re-added) or restore the old `cacheDir`.

### qBittorrent (alternative)

`qbittorrent` uses an external qBittorrent 5.x instance; see
[qBittorrent backend](#qbittorrent-backend-alternative). Its Web API only
offers file priorities and sequential download, so cold starts and seeks or
far reads are slower and best-effort: a read far into the file waits for the
sequential cursor to reach it.

## Install on NixOS

Add the flake as an input and import its module. Replace the URL with
wherever you host this flake.

```nix
{
  inputs.stremio-debrief.url = "git+file:///srv/src/stremio-debrief";

  outputs = { self, nixpkgs, stremio-debrief, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        stremio-debrief.nixosModules.default
        {
          services.stremio-debrief = {
            enable = true;
            settings.baseUrl = "http://192.168.1.50:7810";
            settings.host = "0.0.0.0";
            openFirewall = true;
          };
        }
      ];
    };
  };
}
```

This uses the native backend; set `backend = "qbittorrent";` and the
`qbittorrent.*` options to use qBittorrent instead.

The service starts on boot. On first start it generates a token, writes
`stateDir/config.json`, `stateDir/addon-url.txt` and `stateDir/status-url.txt`
(all mode `0600`), and listens on `127.0.0.1:7810` unless configured otherwise.
For a TV on the LAN, set `settings.host = "0.0.0.0"` (or the LAN address) and
either `openFirewall = true` or open the port yourself.

Read the two URL files as root or the service user:

```sh
sudo cat /var/lib/stremio-debrief/status-url.txt   # dashboard
sudo cat /var/lib/stremio-debrief/addon-url.txt    # addon manifest for Stremio
```

Open the dashboard and click **Install in Stremio**, or paste the manifest URL
into Stremio's addon installation field. Then refresh addons on the TV (same
Stremio account) and pick a **Stremio Debrief** source for a movie or episode.

### Without NixOS

The flake also exposes a plain package:

```sh
nix build .#stremio-debrief
./result/bin/stremio-debrief --config ./config.json
```

`--config FILE`, `STREMIO_DEBRIEF_CONFIG` and (for compatibility)
`STREMIO_LOCAL_DEBRID_CONFIG` select the configuration file; the default is
`config.json` in the working directory. A minimal configuration:

```json
{
  "host": "0.0.0.0",
  "port": 7810,
  "baseUrl": "http://192.168.1.50:7810",
  "token": "replace-with-a-24-to-128-character-url-safe-token",
  "cacheDir": "/var/cache/stremio-debrief",
  "stateDir": "/var/lib/stremio-debrief",
  "maxCacheBytes": 107374182400,
  "minFreeBytes": 10737418240,
  "sources": [
    { "name": "Torrentio", "manifestUrl": "https://addon.example/manifest.json" }
  ],
  "metadataSource": "https://metadata.example/manifest.json",
  "backend": {
    "kind": "native",
    "listenPort": 4240,
    "dht": true,
    "upnp": false,
    "maxStreams": 64
  }
}
```

## NixOS options

`services.stremio-debrief`:

| Option | Type | Default | Meaning |
| --- | --- | --- | --- |
| `enable` | bool | `false` | Enable the service. |
| `package` | package | the flake's package | Package to run. |
| `user` | str | `"stremio"` | Service user and owner of `stateDir`. |
| `group` | str | `"stremio"` | Service group and owner of `cacheDir`; qBittorrent must be in it when that backend is used. |
| `stateDir` | str | `"/var/lib/stremio-debrief"` | Token, generated config, SQLite state and torrent metadata. Mode `0700`. |
| `cacheDir` | str | `"/var/cache/stremio-debrief"` | Downloaded media, shared with qBittorrent when that backend is used. Mode `2770 user:group`. |
| `tokenFile` | null or str | `null` | Existing token secret; null generates and preserves `stateDir/token`. |
| `configFile` | null or str | `null` | Complete private config; overrides `settings`, `tokenFile` and the backend options. |
| `settings` | JSON attrs | `{}` | Public configuration merged into the generated config. |
| `openFirewall` | bool | `false` | Open `settings.port` and, for the native backend, `native.listenPort` (TCP, plus UDP with DHT); requires `configFile = null`. |
| `backend` | `"native"` or `"qbittorrent"` | `"native"` | Torrent engine. |
| `native.listenPort` | port | `4240` | BitTorrent listen port: TCP, and UDP with DHT. |
| `native.dht` | bool | `true` | Enable the DHT. |
| `native.upnp` | bool | `false` | UPnP port forwarding. |
| `native.maxStreams` | int ≥ 1 | `64` | Streaming capacity; the engine reserves `maxStreams + 8` worker permits shared with piece writes, adds and hash checks, so keep it above the number of simultaneous players you expect. |
| `qbittorrent.url` | str | `"http://127.0.0.1:8080"` | qBittorrent WebUI URL. |
| `qbittorrent.username` | null or str | `null` | WebUI user; null skips login (localhost bypass). |
| `qbittorrent.passwordFile` | null or str | `null` | WebUI password secret, passed as a systemd credential. |
| `qbittorrent.category` | null or str | `null` | Ownership category; null uses `stremio-debrief`. |

The `qbittorrent.*` options are only used when `backend = "qbittorrent"`.

The module also sets these `settings` defaults (all overridable):
`host = "127.0.0.1"`, `port = 7810`, `maxCacheBytes = 100 GiB`,
`minFreeBytes = 10 GiB`, `sources = []`.

### `settings` keys

The module fills `stateDir`, `cacheDir`, `token`, `baseUrl` (trailing slashes
stripped) and `backend`. Everything else is yours:

| Key | Default | Meaning |
| --- | --- | --- |
| `host`, `port` | `127.0.0.1`, `7810` | Listen address. |
| `baseUrl` | required | Client-facing URL; must be reachable from the TV. |
| `maxCacheBytes` | 100 GiB | Cache budget in bytes (> 0). |
| `minFreeBytes` | 10 GiB | Free-space reserve in bytes. |
| `prefetchEpisodes` | `1` | Episodes to prefetch ahead, `0`-`3`. |
| `metadataSource` | unset | Metadata addon manifest URL used for prefetch; empty string disables it. |
| `sources` | `[]` | `[{ name?, manifestUrl, manifest? }]` addon sources. |
| `defaultTrackers` | `[]` | Fallback trackers for public torrents. |
| `metadataTimeoutMs` | `90000` | Metadata timeout. |
| `idleReleaseMs` | `60000` | Idle time before a completed torrent is parked. |
| `maintenanceIntervalMs` | `5000` | Maintenance loop interval. |
| `addonRefreshMs` | `60000` | Reported in `sources.json` as the refresh interval. |

Unknown keys, and the removed Node keys `autoDiscoverAddons`, `preventSleep`,
`language` and `stremioProfileDir`, are ignored with a warning.

`settings.token` is rejected by an assertion: use `tokenFile` or `configFile`.
`tokenFile`, `configFile` and `qbittorrent.passwordFile` must be runtime paths,
not Nix store paths, and are exposed to the service only through systemd
credentials or a direct read.

### Generated configuration

Without `configFile`, the service's `ExecStartPre` script:

1. creates `stateDir` and `cacheDir`;
2. reuses `stateDir/token`, generating 24 random bytes as 48 hex characters on
   first start (mode `0600`, never written to the Nix store), or reads the token
   from `tokenFile` (via the `token` credential);
3. validates the token (24-128 URL-safe characters);
4. merges `settings` with `stateDir`, `cacheDir`, the token, the normalized
   `baseUrl` and the selected backend (`native.*` or the qBittorrent settings)
   into `stateDir/config.json`;
5. writes `stateDir/addon-url.txt` and `stateDir/status-url.txt`.

With `configFile`, no file is generated: that file is the complete
configuration, the module's `settings`/`tokenFile`/backend options do
not apply, and you must configure the firewall and any extra directories
yourself. `stateDir` and `cacheDir` are still created and writable by the
service.

## qBittorrent backend (alternative)

Only used with `backend = "qbittorrent"`. stremio-debrief does not manage
qBittorrent. It expects:

- **qBittorrent 5.x.** That is the target and the version the backend was verified against; 4.x is best-effort.
- **A shared group.** Both services must be able to write `cacheDir`. Set
  `group = "media"` (or similar) and put qBittorrent in it, for example
  `users.users.qbittorrent.extraGroups = [ "media" ];` or
  `systemd.services.qbittorrent.serviceConfig.SupplementaryGroups = [ "media" ];`.
- **Permissions.** `cacheDir` is created as `2770` owned by the service user
  and group. qBittorrent needs a permissive umask (`UMask = "0002"`) so the
  files it creates stay group-writable. If qBittorrent's unit is sandboxed,
  add `ReadWritePaths = [ "/var/cache/stremio-debrief" ];` (your `cacheDir`).
- **WebUI access.** Either set `qbittorrent.username` and
  `qbittorrent.passwordFile`, or enable qBittorrent's localhost authentication
  bypass and leave both null. The URL must be reachable from the service.
- **Settings that stay off** on the shared instance: the temporary download
  path (`temp_path_enabled`), global share limits (`max_ratio_enabled` and
  seeding-time limits can stop or remove torrents), and ideally the
  incomplete-files extension (`incomplete_files_ext` is tolerated by the
  adapter, but keeping it off keeps the layout simple). Queueing can delay a
  torrent, but the backend force-starts it; `preallocate_all` is harmless.
- **Do not reuse the ownership category** (`stremio-debrief` by default) for
  other tools. Torrents outside it are treated as foreign: stremio-debrief
  never starts, stops, modifies or deletes them and refuses the request.

## Migrating from `stremio-local-debrid`

Stremio keeps working without reinstalling the addon if the addon URL stays
the same, so keep `baseUrl` and `port` identical to the old configuration.

1. Stop and disable the old service/module first: both bind the same port.
2. Reuse the old token:
   ```nix
   services.stremio-debrief.tokenFile = "/var/lib/stremio-local-debrid/token";
   ```
   (adjust the path to your old `stateDir`). The token must be 24-128 URL-safe
   characters; the old generated 48-hex token is.
3. Keep `settings.baseUrl`, `settings.port`, `settings.host` and
   `settings.sources` as before. With `backend = "qbittorrent"`, point
   `qbittorrent.url` at the qBittorrent instance you already run.
4. Alternatively, reuse the old private `config.json` as `configFile` after
   adding a `backend` object (the Rust app requires it); the old
   `autoDiscoverAddons`/`preventSleep`/`language` keys are ignored with a
   warning.

The Node **cache and playback state are not imported**; `stateDir/state.db`
is new and only the token, the URL and the configuration carry over. Media
already present in a reused `cacheDir` is not imported as state, but when a
torrent is added again the native backend re-checks and adopts the existing
files (the layout is the same), so a previously downloaded file is
recognized after that recheck.

Switching from qBittorrent to the native backend on the same `cacheDir`:
stop qBittorrent first (or remove its torrents); two writers on one file
corrupt it. Once qBittorrent is stopped, the native backend re-checks and
adopts the existing files when torrents are added again.

## Development

```sh
nix develop          # Rust toolchain, sqlite, qbittorrent-nox, nodejs, nixfmt
scripts/check.sh     # rustfmt, clippy -D warnings, core purity, comment quota, cargo test
cargo test
cargo test --test it -- --ignored   # L3+L4: native and qBittorrent adapters; node and STREMIO_LOCAL_DEBRID_SRC for parity
nix build
nix flake check
nix fmt
```

The integration suite uses self-generated torrents and local mock servers on
`127.0.0.1` only. The ignored tests include the native and qBittorrent L3
adapters and the L4 differential suite against the Node app (requires `node`
and `STREMIO_LOCAL_DEBRID_SRC`); no public tracker, DHT or real addon is used.

## Troubleshooting

- **Service fails to start:** `journalctl -u stremio-debrief -f`. A
  configuration error names the offending key, not its value.
- **`token` configuration error:** the token must be 24-128 characters from
  `[A-Za-z0-9_-]`.
- **qBittorrent login fails (qBittorrent backend):** check `qbittorrent.url`,
  the username/password file, or enable the localhost bypass.
  `curl http://127.0.0.1:8080/api/v2/app/version` should answer.
- **`foreignTorrent` (502, qBittorrent backend):** the info hash already exists
  in qBittorrent outside the configured category. Remove it there or choose
  another torrent.
- **qBittorrent cannot write the cache (qBittorrent backend):** both services
  must share the group; `cacheDir` must be `2770`; qBittorrent needs
  `UMask = "0002"` and, when sandboxed, `ReadWritePaths` for the cache
  directory.
- **The native backend finds no peers:** open `native.listenPort` on TCP (and
  UDP when `native.dht` is on) in the host firewall and the router, or enable
  `native.upnp`.
- **No Stremio Debrief sources in Stremio:** check the addon is installed at
  `/<token>/manifest.json`, the `sources` are reachable, and refresh addons in
  Stremio. The dashboard shows the detected sources.
- **The TV cannot connect:** `baseUrl` must be the address the TV can reach,
  `host` must listen on that interface (`0.0.0.0` for all), and the TCP port
  must be open. Guest Wi-Fi or client isolation blocks it.
- **The addon URL changed:** if `baseUrl`, `port` or the token changed, reinstall
  the addon in Stremio.
- **Disk full / downloads stop:** tune `maxCacheBytes` and `minFreeBytes`;
  eviction protects active readers and unfinished downloads.
- **Secrets rejected by an assertion:** `tokenFile`, `configFile` and
  `qbittorrent.passwordFile` must point outside the Nix store.

## Documentation

- [docs/CONTEXT.md](docs/CONTEXT.md): background and decisions
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): structure and types
- [docs/PARITY.md](docs/PARITY.md): behaviour specification and test plan
- [docs/QBITTORRENT.md](docs/QBITTORRENT.md): qBittorrent backend contract
- [docs/NATIVE.md](docs/NATIVE.md): native backend facts and measurements
- [docs/STATUS.md](docs/STATUS.md): task board
- [docs/REPORT.md](docs/REPORT.md): build report and test evidence
