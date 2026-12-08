#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --all-targets -- -D warnings
scripts/check-core.sh

count_comments() {
  local n=0
  case "$1" in
    *.rs | *.js | *.mjs) n="$(grep -oE "(^|[^:\"'])//|/\\*" "$1" | wc -l | tr -d " ")" ;;
    *.sql) n="$(grep -oE -- '--|/\*' "$1" | wc -l | tr -d " ")" ;;
    *.sh)
      n="$(
        awk 'NR == 1 && /^#!/ { next } { print }' "$1" | grep -oE '(^|[[:space:]])#' | wc -l | tr -d " "
      )"
      ;;
    *.nix) n="$(grep -oE '(^|[[:space:]])#|/\*' "$1" | wc -l | tr -d " ")" ;;
    templates/*.html) n="$(grep -oF '{#' "$1" | wc -l | tr -d " ")" ;;
  esac
  printf '%s' "$n"
}

total=0
while IFS= read -r file; do
  [ -f "$file" ] || continue
  total=$((total + $(count_comments "$file")))
done < <(git ls-files --cached --others --exclude-standard)

if [ "$total" -gt 10 ]; then
  echo "comment quota exceeded: $total" >&2
  exit 1
fi

cargo test
