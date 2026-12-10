{
  description = "stremio-debrief: local torrent cache and HTTP streamer for Stremio";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      aws-lc-system = pkgs: import ./nix/aws-lc-system.nix { inherit pkgs; };
    in
    {
      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            clippy
            just
            nixfmt
            pkg-config
            qbittorrent-nox
            rust-analyzer
            rustc
            rustfmt
          ];
          buildInputs = with pkgs; [
            aws-lc
            sqlite
          ];
          AWS_LC_SYS_SYSTEM_DIR = "${aws-lc-system pkgs}";
        };
      });

      packages = forAllSystems (pkgs: rec {
        stremio-debrief = pkgs.callPackage ./nix/package.nix { };
        default = stremio-debrief;
      });

      overlays.default = final: _: {
        stremio-debrief = final.callPackage ./nix/package.nix { };
      };

      nixosModules.default = { pkgs, lib, ... }: {
        imports = [ ./nix/module.nix ];
        services.stremio-debrief.package =
          lib.mkDefault
            self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      };

      checks = forAllSystems (pkgs: {
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        module = import ./nix/module-check.nix {
          inherit nixpkgs pkgs;
          module = self.nixosModules.default;
        };
      });
    };
}
