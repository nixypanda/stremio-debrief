{
  nixpkgs,
  module,
  pkgs,
}:

let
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
          services.stremio-debrief = {
            enable = true;
          }
          // extra;
        }
      ];
    }).config;
  generated = evaluate { settings.baseUrl = "https://cache.example"; };
  credential = evaluate {
    settings.baseUrl = "https://cache.example";
    tokenFile = "/run/secrets/token";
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
in
assert valid generated;
assert valid credential;
assert valid external;
assert !(valid invalid);
assert !(valid storedSecret);
assert
  (service generated).environment.STREMIO_DEBRIEF_CONFIG == "/var/lib/stremio-debrief/config.json";
assert (service generated).preStart != "";
assert (service credential).serviceConfig.LoadCredential == [ "token:/run/secrets/token" ];
assert (service external).preStart == "";
assert (service external).environment.STREMIO_DEBRIEF_CONFIG == "/run/secrets/config.json";
assert builtins.isString generated.system.build.toplevel.drvPath;
pkgs.runCommand "stremio-debrief-module-check" { } ''
  touch "$out"
''
