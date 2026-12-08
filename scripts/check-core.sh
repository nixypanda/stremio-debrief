#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
core="$root/src/core"

if grep -RInE '(^|[^A-Za-z0-9_])(tokio|reqwest|sqlx|sea_query|axum)::' "$core"; then
  echo "forbidden crate in src/core" >&2
  exit 1
fi

if grep -RInE '(^|[^A-Za-z0-9_])(fs|env)::' "$core"; then
  echo "forbidden std module in src/core" >&2
  exit 1
fi

if grep -RInE 'SystemTime|Instant::now' "$core"; then
  echo "forbidden clock in src/core" >&2
  exit 1
fi
