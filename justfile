# Stremio Debrief — Command runner
#
# Enter `nix develop` once, then run `just <command>`.

set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

# Enter the reproducible development environment.
shell:
    nix develop

# Build the release binary.
build: build-release

# Run all tests.
test:
    cargo test

# Format all source files in place.
format: format-rust format-nix

# Run the full check gate (scripts/check.sh).
check:
    scripts/check.sh

# Build the release binary.
build-release:
    cargo build --release

# Build the Nix package.
build-nix:
    nix build

# Run the L3 suite (real qBittorrent and librqbit; slow).
test-l3:
    cargo test --test it -- --ignored

# Check formatting without modifying files.
check-format:
    cargo fmt --check

# Lint all targets, denying warnings.
check-clippy:
    cargo clippy --all-targets -- -D warnings

# Check that the functional core stays pure.
check-core:
    scripts/check-core.sh

# Check the Nix flake (package and module).
check-nix:
    nix flake check

# Format Rust sources.
format-rust:
    cargo fmt

# Format Nix sources.
format-nix:
    nix fmt
