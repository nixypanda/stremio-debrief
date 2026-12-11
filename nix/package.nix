{
  lib,
  pkgs,
  rustPlatform,
  pkg-config,
  aws-lc,
  cacert,
  sqlite,
}:

let
  aws-lc-system = import ./aws-lc-system.nix { inherit pkgs; };
in
rustPlatform.buildRustPackage {
  pname = "stremio-debrief";
  version = (lib.importTOML ../Cargo.toml).package.version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      ../tests
      ../migrations
      ../templates
      ../assets
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [
    pkg-config
    rustPlatform.bindgenHook
  ];
  buildInputs = [
    aws-lc
    sqlite
  ];

  nativeCheckInputs = [ cacert ];
  SSL_CERT_FILE = "${cacert}/etc/ssl/certs/ca-bundle.crt";

  AWS_LC_SYS_SYSTEM_DIR = "${aws-lc-system}";

  __darwinAllowLocalNetworking = true;

  meta = {
    description = "Local torrent cache and HTTP streamer for Stremio";
    mainProgram = "stremio-debrief";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
