#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
status=0

{ find "$root/src/core" -name '*.rs' -type f; find "$root/src/stdx" -name '*.rs' -type f; } | sort > "$work/files"

while IFS= read -r file; do
  tr -d '[:space:]' < "$file" > "$work/stripped"

  if grep -Eq 'tokio|reqwest|sqlx|sea_query|axum|rustix' "$work/stripped"; then
    echo "forbidden crate in $file" >&2
    status=1
  fi

  case "$file" in
    */src/stdx/*)
      if grep -Eq 'crate::core' "$work/stripped"; then
        echo "stdx must not import core in $file" >&2
        status=1
      fi
      ;;
  esac

  if grep -Eq 'stdas' "$work/stripped"; then
    echo "forbidden 'std as' in $file" >&2
    status=1
  fi

  if grep -Fq 'std::{' "$work/stripped"; then
    echo "forbidden grouped std import in $file" >&2
    status=1
  fi

  modules="$(grep -oE 'std::[A-Za-z_][A-Za-z0-9_]*' "$work/stripped" | sort -u || true)"
  while IFS= read -r module; do
    [ -n "$module" ] || continue
    case "$module" in
      std::collections | std::fmt | std::num | std::ops | std::path | std::str | std::sync | std::cmp | std::convert | std::error | std::hash | std::iter | std::borrow | std::time) ;;
      *)
        echo "forbidden std module $module in $file" >&2
        status=1
        ;;
    esac
  done <<< "$modules"

  times="$(grep -oE 'std::time(::[A-Za-z_][A-Za-z0-9_]*)?' "$work/stripped" | grep -vx 'std::time::Duration' || true)"
  if [ -n "$times" ]; then
    echo "forbidden std::time item in $file: $times" >&2
    status=1
  fi

  if grep -Eq 'Instant|SystemTime' "$work/stripped"; then
    echo "forbidden clock in $file" >&2
    status=1
  fi

  if grep -Eq '\.(canonicalize|metadata|exists|read_dir|read_link|symlink_metadata|try_exists|is_file|is_dir)\(' "$work/stripped"; then
    echo "forbidden filesystem method in $file" >&2
    status=1
  fi
done < "$work/files"

exit "$status"
