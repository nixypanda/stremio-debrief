{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.stremio-debrief;
  qbit = cfg.qbittorrent;
  native = cfg.native;
  json = pkgs.formats.json { };
  settingsFile = json.generate "stremio-debrief-settings.json" cfg.settings;
  hasConfig = cfg.configFile != null;
  configPath = if hasConfig then cfg.configFile else "${cfg.stateDir}/config.json";
  backendConfig =
    if cfg.backend == "native" then
      {
        kind = "native";
        inherit (native)
          listenPort
          dht
          upnp
          maxStreams
          ;
      }
    else
      {
        kind = "qbittorrent";
        url = qbit.url;
      }
      // lib.optionalAttrs (qbit.username != null) { inherit (qbit) username; }
      // lib.optionalAttrs (qbit.category != null) { inherit (qbit) category; };
  backendJson = builtins.toJSON backendConfig;
  tokenScript =
    if cfg.tokenFile != null then
      ''
        token="$(cat "$CREDENTIALS_DIRECTORY/token")"
      ''
    else
      ''
        persistent_token=${lib.escapeShellArg "${cfg.stateDir}/token"}
        if [ ! -e "$persistent_token" ]; then
          new_token="$(od -An -tx1 -N24 /dev/urandom | tr -d ' \n')"
          ( set -o noclobber; printf '%s\n' "$new_token" > "$persistent_token" ) || true
        fi
        chmod 600 "$persistent_token"
        token="$(cat "$persistent_token")"
      '';
  tokenCheck = ''
    if [ "''${#token}" -lt 24 ] || [ "''${#token}" -gt 128 ]; then
      echo "stremio-debrief: the token must be 24-128 characters" >&2
      exit 1
    fi
    case "$token" in
      *[!A-Za-z0-9_-]*)
        echo "stremio-debrief: the token must be URL-safe [A-Za-z0-9_-]" >&2
        exit 1
        ;;
    esac
  '';
  preStart = ''
    export PATH=${
      lib.makeBinPath [
        pkgs.coreutils
        pkgs.jq
      ]
    }:$PATH
    umask 077
    mkdir -p ${lib.escapeShellArg cfg.stateDir}
    ( umask 0007; mkdir -p ${lib.escapeShellArg cfg.cacheDir} )
    ${tokenScript}
    ${tokenCheck}
    base_url=${lib.escapeShellArg (cfg.settings.baseUrl or "")}
    while [ "''${base_url%/}" != "$base_url" ]; do
      base_url="''${base_url%/}"
    done
    password_file=""
    ${lib.optionalString (cfg.backend == "qbittorrent" && qbit.passwordFile != null) ''
      password_file="$CREDENTIALS_DIRECTORY/qbittorrent-password"
    ''}
    config=${lib.escapeShellArg configPath}
    jq \
      --arg stateDir ${lib.escapeShellArg cfg.stateDir} \
      --arg cacheDir ${lib.escapeShellArg cfg.cacheDir} \
      --arg token "$token" \
      --arg baseUrl "$base_url" \
      --argjson backend ${lib.escapeShellArg backendJson} \
      --arg passwordFile "$password_file" \
      '
        . + {
          stateDir: $stateDir,
          cacheDir: $cacheDir,
          token: $token,
          baseUrl: $baseUrl,
          backend: $backend
        }
        | if $passwordFile == "" then . else .backend.passwordFile = $passwordFile end
      ' \
      ${settingsFile} > "$config.tmp"
    chmod 600 "$config.tmp"
    mv -f "$config.tmp" "$config"
    addon_url=${lib.escapeShellArg "${cfg.stateDir}/addon-url.txt"}
    status_url=${lib.escapeShellArg "${cfg.stateDir}/status-url.txt"}
    printf '%s/%s/manifest.json\n' "$base_url" "$token" > "$addon_url.tmp"
    chmod 600 "$addon_url.tmp"
    mv -f "$addon_url.tmp" "$addon_url"
    printf '%s/%s/\n' "$base_url" "$token" > "$status_url.tmp"
    chmod 600 "$status_url.tmp"
    mv -f "$status_url.tmp" "$status_url"
  '';
  credentials =
    lib.optional (!hasConfig && cfg.tokenFile != null) "token:${cfg.tokenFile}"
    ++ lib.optional (
      !hasConfig && cfg.backend == "qbittorrent" && qbit.passwordFile != null
    ) "qbittorrent-password:${qbit.passwordFile}";
  qbitAuthority =
    let
      match = builtins.match "^[A-Za-z][A-Za-z0-9+.-]*://([^/]+).*" qbit.url;
    in
    if match == null then "" else builtins.head match;
  qbitHost = lib.head (lib.splitString ":" qbitAuthority);
  qbitLocal =
    builtins.elem qbitHost [
      "127.0.0.1"
      "localhost"
    ]
    || lib.hasPrefix "[::1]" qbitAuthority;
  qbitServices = lib.optional (
    cfg.backend == "qbittorrent" && qbitLocal && config.systemd.services ? qbittorrent
  ) "qbittorrent.service";
  secretPaths = lib.filter (path: path != null) (
    [
      cfg.tokenFile
      cfg.configFile
    ]
    ++ lib.optional (cfg.backend == "qbittorrent") qbit.passwordFile
  );
in
{
  options.services.stremio-debrief = {
    enable = lib.mkEnableOption "stremio-debrief";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./package.nix { };
      defaultText = lib.literalExpression "stremio-debrief from the flake";
      description = "stremio-debrief package to run.";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "stremio";
      description = "User that runs the service and owns the state directory.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "stremio";
      description = "Group that runs the service and owns the cache directory. qBittorrent must be in this group when the qBittorrent backend is used.";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/stremio-debrief";
      description = "Private directory for the token, the generated configuration, the SQLite state and torrent metadata.";
    };

    cacheDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/cache/stremio-debrief";
      description = "Downloaded media. Shared with qBittorrent through the configured group when the qBittorrent backend is used.";
    };

    tokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Runtime secret file containing an existing token. When null, a 48-character token is generated and preserved in stateDir/token. Must not be a Nix store path.";
    };

    configFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Complete private runtime JSON configuration; it overrides settings, tokenFile and the backend options. Must be readable by the service user and must not be a Nix store path. With this option, configure the firewall and directories yourself.";
    };

    settings = lib.mkOption {
      type = json.type;
      default = { };
      description = "Public server configuration, merged into the generated config.json. Do not put tokens or credential-bearing source URLs here: these values enter the Nix store. Use configFile for private configuration. stateDir, cacheDir, token, baseUrl (normalized) and backend are managed by the module.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Open the HTTP port and, with the native backend, the BitTorrent listen port (TCP, plus UDP when the DHT is on). Requires configFile to be null.";
    };

    backend = lib.mkOption {
      type = lib.types.enum [
        "native"
        "qbittorrent"
      ];
      default = "native";
      description = "Torrent backend: the embedded native engine (librqbit) or an external qBittorrent.";
    };

    native = {
      listenPort = lib.mkOption {
        type = lib.types.port;
        default = 4240;
        description = "BitTorrent listen port: TCP, and UDP as well when the DHT is on.";
      };
      dht = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Enable the DHT.";
      };
      upnp = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Ask the router to forward listenPort with UPnP.";
      };
      maxStreams = lib.mkOption {
        type = lib.types.ints.positive;
        default = 64;
        description = "Streaming capacity. The engine reserves maxStreams + 8 worker permits shared with piece writes, adds and hash checks, so keep it above the number of simultaneous players you expect.";
      };
    };

    qbittorrent = {
      url = lib.mkOption {
        type = lib.types.str;
        default = "http://127.0.0.1:8080";
        description = "qBittorrent WebUI URL.";
      };
      username = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "qBittorrent WebUI username. Null skips login, for a WebUI with localhost authentication bypass.";
      };
      passwordFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Runtime secret file with the qBittorrent WebUI password. It is passed to the service as a systemd credential and must not be a Nix store path.";
      };
      category = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "qBittorrent category that marks torrents as owned by stremio-debrief. Null uses the built-in stremio-debrief category.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = !(cfg.settings ? token);
        message = "Use services.stremio-debrief.tokenFile or configFile instead of settings.token.";
      }
      {
        assertion = hasConfig || (cfg.settings.baseUrl or "") != "";
        message = "Set services.stremio-debrief.settings.baseUrl to the client-facing URL.";
      }
      {
        assertion = !cfg.openFirewall || !hasConfig;
        message = "With configFile, configure networking.firewall.allowedTCPPorts explicitly.";
      }
      {
        assertion = lib.all (path: !lib.isStorePath (toString path)) secretPaths;
        message = "tokenFile, configFile and qbittorrent.passwordFile must be runtime paths outside the Nix store.";
      }
    ];

    services.stremio-debrief.settings = {
      host = lib.mkDefault "127.0.0.1";
      port = lib.mkDefault 7810;
      maxCacheBytes = lib.mkDefault (100 * 1024 * 1024 * 1024);
      minFreeBytes = lib.mkDefault (10 * 1024 * 1024 * 1024);
      sources = lib.mkDefault [ ];
    };

    users.groups.${cfg.group} = { };
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      home = cfg.stateDir;
    };

    systemd.tmpfiles.rules = [
      "d ${cfg.stateDir} 0700 ${cfg.user} ${cfg.group} - -"
      "d ${cfg.cacheDir} 2770 ${cfg.user} ${cfg.group} - -"
    ];

    networking.firewall.allowedTCPPorts = lib.mkIf (cfg.openFirewall && !hasConfig) (
      [ cfg.settings.port ] ++ lib.optional (cfg.backend == "native") native.listenPort
    );

    networking.firewall.allowedUDPPorts = lib.mkIf (
      cfg.openFirewall && !hasConfig && cfg.backend == "native" && native.dht
    ) [ native.listenPort ];

    systemd.services.stremio-debrief = {
      description = "stremio-debrief local torrent cache";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ] ++ qbitServices;
      after = [ "network-online.target" ] ++ qbitServices;
      unitConfig.RequiresMountsFor = [
        cfg.stateDir
        cfg.cacheDir
      ];
      environment = {
        HOME = cfg.stateDir;
        STREMIO_DEBRIEF_CONFIG = configPath;
      };
      preStart = lib.mkIf (!hasConfig) preStart;
      serviceConfig = {
        User = cfg.user;
        Group = cfg.group;
        ExecStart = lib.getExe cfg.package;
        Restart = "always";
        RestartSec = "10s";
        UMask = "0007";
        ReadWritePaths = [
          cfg.stateDir
          cfg.cacheDir
        ];
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        NoNewPrivileges = true;
        CapabilityBoundingSet = "";
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_NETLINK"
          "AF_UNIX"
        ];
        SystemCallArchitectures = "native";
      }
      // lib.optionalAttrs (credentials != [ ]) {
        LoadCredential = credentials;
      };
    };
  };
}
