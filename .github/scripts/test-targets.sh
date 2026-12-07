#!/usr/bin/env bash
# Test every distinct release and stack profile target of `stm32wb-hci`.
#
# Usage: test-targets.sh [SHARD SHARDS]
#   SHARD   0-based shard index (default: 0)
#   SHARDS  total number of shards (default: 1)

set -euo pipefail

shard="${1:-0}"
shards="${2:-1}"

wb_targets="$(cargo run -q -p stm32wb-catalog --example targets)"
shci_targets="$(cargo run -q -p stm32wb-catalog --example targets -- --system)"
wba_targets="$(cargo run -q -p stm32wb-catalog --example targets -- --platform stm32wba)"

entries="$({
  printf '%s\n' "$wb_targets" | awk 'NF { print "lib " $0 }'
  printf '%s\n' "$shci_targets" | awk 'NF { print "lib " $0 }'
  printf '%s\n' "$wba_targets" | awk 'NF { print "direct " $0 ",direct" }'
  # Spot-check oldest and newest WBA targets without the direct feature.
  printf '%s\n' "$wba_targets" | awk '
    NF { if (!first) first = $0; last = $0 }
    END {
      if (first) print "lib " first
      if (last && last != first) print "lib " last
    }
  '
} | awk -v shard="$shard" -v shards="$shards" '(NR - 1) % shards == shard')"

while read -r mode features; do
  [ -n "$features" ] || continue
  if [ -n "${GITHUB_ACTIONS:-}" ]; then
    echo "::group::$features"
  else
    echo "=== $features ==="
  fi
  if [ "$mode" = "direct" ]; then
    cargo test --lib --test direct --no-default-features --features "$features"
  else
    cargo test --lib --no-default-features --features "$features"
  fi
  if [ -n "${GITHUB_ACTIONS:-}" ]; then
    echo "::endgroup::"
  fi
done <<< "$entries"
