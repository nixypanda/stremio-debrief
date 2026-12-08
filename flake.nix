{
  description = "stremio-debrief";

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
      aws-lc-system =
        pkgs:
        pkgs.runCommand "aws-lc-system" { } ''
          mkdir -p $out/include $out/share/rust
          ln -s ${pkgs.aws-lc.dev}/include/aws-lc/openssl $out/include/openssl
          ln -s ${pkgs.aws-lc}/lib $out/lib
          ln -s ${pkgs.aws-lc.dev}/share/rust/aws_lc_bindings.rs $out/share/rust/
        '';
    in
    {
      formatter = forAllSystems (pkgs: pkgs.nixfmt);

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            clippy
            nixfmt
            nodejs_24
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
          shellHook = ''
            if [ -z "''${STREMIO_LOCAL_DEBRID_SRC:-}" ]; then
              dir="$PWD"
              while [ "$dir" != "/" ] && [ ! -e "$dir/flake.nix" ]; do
                dir="$(dirname "$dir")"
              done
              export STREMIO_LOCAL_DEBRID_SRC="$dir/../stremio-local-debrid"
            fi
          '';
        };
      });

      packages = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "stremio-debrief";
          version = "0.1.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = with pkgs; [
            pkg-config
          ];
          buildInputs = with pkgs; [
            aws-lc
            sqlite
          ];
          AWS_LC_SYS_SYSTEM_DIR = "${aws-lc-system pkgs}";
          meta.mainProgram = "stremio-debrief";
        };
      });
    };
}
