#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --all-targets -- -D warnings
scripts/check-core.sh

count="$(node scripts/count-comments.mjs "$PWD")"
if [ "$count" -gt 10 ]; then
  node scripts/count-comments.mjs "$PWD" --verbose >/dev/null
  echo "comment quota exceeded: $count" >&2
  exit 1
fi

cargo test
