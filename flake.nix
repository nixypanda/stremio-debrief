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
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            clippy
            cmake
            llvmPackages.libclang
            nixfmt
            nodejs_24
            pkg-config
            qbittorrent-nox
            rust-analyzer
            rustc
            rustfmt
            sqlite
          ];
          buildInputs = with pkgs; [ sqlite ];
          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
          shellHook = ''
            export STREMIO_LOCAL_DEBRID_SRC="$(cd .. && pwd)/stremio-local-debrid"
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
            cmake
            llvmPackages.libclang
            pkg-config
          ];
          buildInputs = with pkgs; [
            aws-lc
            sqlite
          ];
          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
          meta.mainProgram = "stremio-debrief";
        };
      });
    };
}
