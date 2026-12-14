#!/usr/bin/env bash
set -euo pipefail

# Panoptikon Gateway Phase 0 · G0.1 reproducible netns + nftables benchmark entrypoint.
# Validates required tools and delegates to g01_netns_bench.py.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PY_SCRIPT="${SCRIPT_DIR}/g01_netns_bench.py"

if ! command -v python3 >/dev/null 2>&1; then
  echo "Error: python3 is required." >&2
  exit 1
fi

is_dry_run=0
for arg in "$@"; do
  if [[ "$arg" == "--dry-run" || "$arg" == "-h" || "$arg" == "--help" ]]; then
    is_dry_run=1
    break
  fi
done

if [[ "$is_dry_run" -eq 0 ]]; then
  for bin in ip nft iperf3 ping sysctl; do
    if ! command -v "$bin" >/dev/null 2>&1; then
      echo "Error: required tool '$bin' not found in PATH." >&2
      exit 1
    fi
  done
fi

exec python3 "$PY_SCRIPT" "$@"
