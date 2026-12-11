# Guide

How to install, configure and run stremio-debrief. For what it is, see the
[README](../README.md).

## 1. Pick a backend

| | Native (default) | qBittorrent |
|---|---|---|
| Setup | Nothing to install | An existing qBittorrent 5.x, a shared group, some settings |
| Start of playback, seeking | Fast: the piece picker follows the player | Best-effort: waits for the sequential download |
| Web seeds | No | Yes |
| Memory | Higher (about 16 MiB idle, about 75 MiB while streaming) | Lower |

Choose native unless you already run qBittorrent for other tools and want one
client. The NixOS module defaults to native. With a JSON config file you must set
`backend.kind` yourself.

Native limits: a partial download may restart from zero progress after a
restart, and changing `cacheDir` while keeping `stateDir` is refused at startup
(move `<stateDir>/rqbit` away, and the torrents are re-added, or restore the old `cacheDir`).

## 2. Install on NixOS

Add the flake as an input and import its module (replace the URL with where
you host the flake):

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

On first start the service generates a token and writes `config.json`,
`addon-url.txt` and `status-url.txt` (mode `0600`) into `stateDir`. It listens
on `127.0.0.1:7810` unless configured. For a TV on your LAN set
`settings.host = "0.0.0.0"` and open the port (`openFirewall = true`).

```sh
sudo cat /var/lib/stremio-debrief/status-url.txt   # dashboard
sudo cat /var/lib/stremio-debrief/addon-url.txt    # manifest URL for Stremio
```

## 3. Install without NixOS

```sh
nix build .#stremio-debrief
./result/bin/stremio-debrief --config ./config.json
```

The config file is chosen by `--config FILE`, else `STREMIO_DEBRIEF_CONFIG`
(or the older `STREMIO_LOCAL_DEBRID_CONFIG`), else `config.json` in the
working directory. Minimal config:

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
  "backend": { "kind": "native", "listenPort": 4240, "dht": true, "upnp": false, "maxStreams": 64 }
}
```

## 4. Add it to Stremio

Open the dashboard and click **Install in Stremio**, or paste the manifest URL
(`<baseUrl>/<token>/manifest.json`) into Stremio's addon field. Refresh addons
on the TV (same Stremio account), then pick a **Stremio Debrief** source for a
movie or episode. Torrents start downloading when you press play; the next
episode is prefetched when you watch a series.

If `baseUrl`, `port` or the token ever changes, reinstall the addon.

## 5. Configuration reference

### Settings

| Key | Default | Meaning |
|---|---|---|
| `host`, `port` | `127.0.0.1`, `7810` | Listen address |
| `baseUrl` | required | URL the TV uses to reach the service |
| `token` | required (NixOS: generated) | 24-128 chars of `A-Za-z0-9_-`; part of every URL and the play-link signing key |
| `cacheDir`, `stateDir` | required (NixOS sets them) | Media and state directories |
| `maxCacheBytes` | 100 GiB | Cache budget (> 0) |
| `minFreeBytes` | 10 GiB | Disk space to keep free |
| `prefetchEpisodes` | `1` | Episodes to prefetch ahead, `0`-`3` (`0` disables) |
| `metadataSource` | unset | A Cinemeta-compatible manifest URL used to find the next episode; empty string disables |
| `sources` | `[]` | Stream sources, see below |
| `defaultTrackers` | `[]` | Extra trackers for public torrents |
| `metadataTimeoutMs` | `90000` | Give up on a magnet's metadata after this long |
| `idleReleaseMs` | `60000` | Idle time before a finished torrent is parked |
| `maintenanceIntervalMs` | `5000` | Maintenance loop interval |
| `addonRefreshMs` | `60000` | Only reported as `refreshSeconds` in `sources.json` |

Unknown keys, keys of the other backend kind, and the legacy
`autoDiscoverAddons`, `preventSleep`, `language`, `stremioProfileDir` are
ignored with a warning.

### Sources

Manifests are never fetched; each source is described inline:

```json
{ "name": "Torrentio", "manifestUrl": "https://…/manifest.json",
  "manifest": { "id": "…", "resources": ["stream"], "types": ["movie", "series"], "idPrefixes": ["tt"] } }
```

`manifestUrl` must end in `/manifest.json` and is used as the base URL verbatim
(a query string is forwarded). Without `manifest` the source serves streams for
`movie`, `series`, `anime` and `other`. A source that points back at this
server, or declares neither `stream` nor `meta`, is skipped. For a Torrentio
URL, debrid keys (`realdebrid=…` etc.) are stripped so torrent results come back.
A source serves episode metadata (for prefetch) only if its `manifest` lists a `meta` resource.

### Backend settings

```json
{ "kind": "native", "listenPort": 4240, "dht": true, "upnp": false, "maxStreams": 64 }
{ "kind": "qbittorrent", "url": "http://127.0.0.1:8080", "username": null, "passwordFile": null, "category": null }
```

- Native: open `listenPort` on TCP, and on UDP when `dht` is on (same number).
  `upnp` asks the router instead. `maxStreams` is the streaming capacity; keep
  it above the number of simultaneous players you expect.
- qBittorrent: `username`/`passwordFile` may be null with localhost auth bypass;
  `category` null means `stremio-debrief`.

### NixOS options (`services.stremio-debrief`)

| Option | Default | Meaning |
|---|---|---|
| `enable` | `false` | Enable the service |
| `package` | the flake's package | Package to run |
| `user`, `group` | `"stremio"` | Service identity; the group also owns `cacheDir` |
| `stateDir` | `/var/lib/stremio-debrief` | Token, generated config, SQLite, torrent files (`0700`) |
| `cacheDir` | `/var/cache/stremio-debrief` | Downloaded media (`2770 user:group`) |
| `tokenFile` | `null` | Existing token file (outside the Nix store); null generates and keeps `stateDir/token` |
| `configFile` | `null` | A complete private config; overrides `settings`, `tokenFile` and backend options |
| `settings` | `{}` | The settings above, merged into the generated config |
| `openFirewall` | `false` | Open `settings.port` and the native listen port (TCP, plus UDP with DHT); needs `configFile = null` |
| `backend` | `"native"` | `"native"` or `"qbittorrent"` |
| `native.listenPort` / `dht` / `upnp` / `maxStreams` | `4240` / `true` / `false` / `64` | See above |
| `qbittorrent.url` / `username` / `passwordFile` / `category` | `http://127.0.0.1:8080` / null / null / null | See above |

The module sets `host = "127.0.0.1"`, `port = 7810`, `maxCacheBytes = 100 GiB`,
`minFreeBytes = 10 GiB` and `sources = []` unless you override them, and fills
`stateDir`, `cacheDir`, `token`, `baseUrl` and `backend` itself.
`settings.token` is rejected; use `tokenFile`. With `configFile`, nothing is
generated and you manage the firewall and any extra directories yourself.

## 6. qBittorrent backend setup

Only for `backend = "qbittorrent"`. stremio-debrief doesn't manage qBittorrent.

- **qBittorrent 5.x** (4.x is best-effort).
- **A shared group.** Both services write `cacheDir`. Set `group = "media"` (or
  similar) and put qBittorrent in it, for example
  `users.users.qbittorrent.extraGroups = [ "media" ];`.
- **Permissions.** `cacheDir` is `2770`. Give qBittorrent `UMask = "0002"`, and
  `ReadWritePaths = [ "/var/cache/stremio-debrief" ]` if its unit is sandboxed.
- **WebUI access.** Set `qbittorrent.username` and `passwordFile`, or enable
  localhost auth bypass and leave both null.
- **Keep off** on the shared instance: the temporary download path, global
  share limits (ratio and seeding time can stop or remove torrents) and ideally
  incomplete-file extensions.
- **Don't reuse the ownership category** (`stremio-debrief`). Torrents outside
  it are foreign: stremio-debrief never starts, stops, changes or deletes them,
  and refuses a request for one (`foreignTorrent`, 502).

Switching an existing `cacheDir` from qBittorrent to native: stop qBittorrent
(or remove its torrents) first, since two writers on one file corrupt it. The
native backend then re-checks and adopts the files when torrents are re-added.

## 7. Coming from stremio-local-debrid

The addon URL shape is unchanged, so keep `baseUrl`, `port` and the token
(`tokenFile = "/var/lib/stremio-local-debrid/token"`) and Stremio needs no
reinstall. Stop the old service first (same port). The old cache and playback
state are not imported.

## 8. Troubleshooting

- **Service won't start:** `journalctl -u stremio-debrief -f`. Config errors name the key, never its value.
- **`token` error:** 24-128 characters from `[A-Za-z0-9_-]`.
- **No Stremio Debrief sources in Stremio:** check the addon is installed at
  `/<token>/manifest.json`, the `sources` are reachable (the dashboard lists them), and refresh addons.
- **The TV can't connect:** `baseUrl` must be an address the TV reaches, `host`
  must listen on that interface (`0.0.0.0` for all), the port must be open.
  Guest Wi-Fi and client isolation block it.
- **Native finds no peers:** open `listenPort` (TCP, and UDP with DHT) in the
  host firewall and the router, or enable `upnp`.
- **qBittorrent login fails:** check `url` and the credentials, or enable the
  localhost bypass. `curl http://127.0.0.1:8080/api/v2/app/version` should answer.
- **`foreignTorrent` (502):** the hash exists in qBittorrent outside our
  category. Remove it there or pick another torrent.
- **qBittorrent can't write the cache:** shared group, `cacheDir` mode `2770`,
  `UMask = "0002"`, and `ReadWritePaths` if sandboxed.
- **Disk full / downloads stop:** tune `maxCacheBytes` and `minFreeBytes`.
  Eviction protects active readers and unfinished downloads, so a full cache of
  unfinished downloads answers `cacheFull`.
- **Secret path rejected by an assertion:** `tokenFile`, `configFile` and
  `passwordFile` must point outside the Nix store.
