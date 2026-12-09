{
  nixpkgs,
  module,
  pkgs,
}:

let
  lib = nixpkgs.lib;
  evaluate =
    extra:
    (nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        module
        {
          system.stateVersion = "26.05";
          fileSystems."/".device = "/dev/test-root";
          fileSystems."/".fsType = "ext4";
          boot.loader.grub.devices = [ "/dev/test-disk" ];
          systemd.services.qbittorrent = {
            description = "qBittorrent (test stub)";
            serviceConfig.ExecStart = "/bin/true";
          };
          services.stremio-debrief = {
            enable = true;
          }
          // extra;
        }
      ];
    }).config;
  generated = evaluate { settings.baseUrl = "https://cache.example"; };
  generatedQbit = evaluate {
    settings.baseUrl = "https://cache.example";
    backend = "qbittorrent";
  };
  generatedFirewall = evaluate {
    settings.baseUrl = "https://cache.example";
    openFirewall = true;
  };
  generatedFirewallNoDht = evaluate {
    settings.baseUrl = "https://cache.example";
    openFirewall = true;
    native = {
      listenPort = 51413;
      dht = false;
    };
  };
  qbitFirewall = evaluate {
    settings.baseUrl = "https://cache.example";
    backend = "qbittorrent";
    openFirewall = true;
  };
  credential = evaluate {
    settings.baseUrl = "https://cache.example";
    tokenFile = "/run/secrets/token";
  };
  qbitCredential = evaluate {
    settings.baseUrl = "https://cache.example";
    backend = "qbittorrent";
    qbittorrent.passwordFile = "/run/secrets/qbittorrent-password";
  };
  nativeWithQbitPassword = evaluate {
    settings.baseUrl = "https://cache.example";
    qbittorrent.passwordFile = "/run/secrets/qbittorrent-password";
  };
  nativeStoredQbitPassword = evaluate {
    settings.baseUrl = "https://cache.example";
    qbittorrent.passwordFile = "${pkgs.hello}";
  };
  qbitStoredPassword = evaluate {
    settings.baseUrl = "https://cache.example";
    backend = "qbittorrent";
    qbittorrent.passwordFile = "${pkgs.hello}";
  };
  external = evaluate { configFile = "/run/secrets/config.json"; };
  invalid = evaluate {
    settings = {
      baseUrl = "https://cache.example";
      token = "must-not-enter-store";
    };
  };
  storedSecret = evaluate {
    settings.baseUrl = "https://cache.example";
    tokenFile = "${pkgs.hello}";
  };
  valid = host: builtins.all (a: a.assertion) host.assertions;
  service = host: host.systemd.services.stremio-debrief;
  loadCredential = host: (service host).serviceConfig.LoadCredential or [ ];
in
assert valid generated;
assert valid generatedQbit;
assert valid generatedFirewall;
assert valid credential;
assert valid external;
assert !(valid invalid);
assert !(valid storedSecret);
assert
  (service generated).environment.STREMIO_DEBRIEF_CONFIG == "/var/lib/stremio-debrief/config.json";
assert (service generated).preStart != "";
assert lib.hasInfix ''"kind":"native"'' (service generated).preStart;
assert lib.hasInfix ''"listenPort":4240'' (service generated).preStart;
assert lib.hasInfix ''"dht":true'' (service generated).preStart;
assert lib.hasInfix ''"maxStreams":64'' (service generated).preStart;
assert !(lib.hasInfix ''"kind":"qbittorrent"'' (service generated).preStart);
assert lib.hasInfix ''"kind":"qbittorrent"'' (service generatedQbit).preStart;
assert lib.hasInfix ''"url":"http://127.0.0.1:8080"'' (service generatedQbit).preStart;
assert !(lib.hasInfix ''"listenPort"'' (service generatedQbit).preStart);
assert lib.elem 7810 generatedFirewall.networking.firewall.allowedTCPPorts;
assert lib.elem 4240 generatedFirewall.networking.firewall.allowedTCPPorts;
assert generatedFirewall.networking.firewall.allowedUDPPorts == [ 4240 ];
assert lib.elem 7810 generatedFirewallNoDht.networking.firewall.allowedTCPPorts;
assert lib.elem 51413 generatedFirewallNoDht.networking.firewall.allowedTCPPorts;
assert generatedFirewallNoDht.networking.firewall.allowedUDPPorts == [ ];
assert !(lib.elem 4240 qbitFirewall.networking.firewall.allowedTCPPorts);
assert qbitFirewall.networking.firewall.allowedUDPPorts == [ ];
assert loadCredential credential == [ "token:/run/secrets/token" ];
assert
  loadCredential qbitCredential == [ "qbittorrent-password:/run/secrets/qbittorrent-password" ];
assert loadCredential nativeWithQbitPassword == [ ];
assert valid nativeStoredQbitPassword;
assert !(valid qbitStoredPassword);
assert lib.elem "qbittorrent.service" (service generatedQbit).wants;
assert !(lib.elem "qbittorrent.service" (service generated).wants);
assert (service external).preStart == "";
assert (service external).environment.STREMIO_DEBRIEF_CONFIG == "/run/secrets/config.json";
assert builtins.isString generated.system.build.toplevel.drvPath;
pkgs.runCommand "stremio-debrief-module-check" { } ''
  touch "$out"
''
