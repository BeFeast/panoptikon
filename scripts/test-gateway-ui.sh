#!/usr/bin/env bash
# Run only the Gateway slice tests against an isolated Controller and Gateway.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
server=$(realpath "${1:?pass Controller integration test binary}")
gateway_test=$(realpath "${2:?pass gateway API test binary}")
output_dir=$(realpath -m "${3:-$repo/web/test-results/gateway-ui}")
if (( $# >= 3 )); then shift 3; else shift 2; fi
scratch=$(mktemp -d)
gateway_pid=
server_pid=
cleanup() {
  local result=$?
  if [[ -n "$server_pid" ]]; then kill "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true; fi
  if [[ -n "$gateway_pid" ]]; then kill "$gateway_pid" 2>/dev/null || true; wait "$gateway_pid" 2>/dev/null || true; fi
  if (( result != 0 )); then
    tail -n 80 "$scratch/"*.log >&2 || true
  fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT

# The Gateway syncs its generation store to disk. CI sets GATEWAY_E2E_WRAPPER to
# `eatmydata` for slow disks. The Controller keeps its database in memory.
GATEWAY_E2E_DIR="$scratch" GATEWAY_E2E_FIXTURES="$repo/gateway/tests/fixtures" \
  ${GATEWAY_E2E_WRAPPER:-} "$gateway_test" --exact playwright_gateway --ignored --nocapture >"$scratch/gateway.log" 2>&1 &
gateway_pid=$!
gateway_deadline=$((SECONDS + 60))
until [[ -s "$scratch/gateway-ready" ]]; do
  if ! kill -0 "$gateway_pid" 2>/dev/null; then
    echo "Gateway fixture exited before becoming ready" >&2
    cat "$scratch/gateway.log" >&2
    exit 1
  fi
  if (( SECONDS >= gateway_deadline )); then
    echo "Gateway fixture did not become ready within 60 seconds" >&2
    cat "$scratch/gateway.log" >&2
    exit 1
  fi
  sleep 0.2
done
gateway_url=$(cat "$scratch/gateway-ready")

GATEWAY_E2E_DIR="$scratch" "$server" --exact playwright_controller --ignored --nocapture >"$scratch/controller.log" 2>&1 &
server_pid=$!
for _ in {1..100}; do
  [[ -s "$scratch/controller-ready" ]] && break
  kill -0 "$server_pid"
  sleep 0.2
done
controller_url=$(cat "$scratch/controller-ready")

cd "$repo/web"
PANOPTIKON_URL="$controller_url" GATEWAY_E2E_URL="$gateway_url" GATEWAY_E2E_DIR="$scratch" \
  bunx playwright test gateway-slice.spec.ts --workers="${GATEWAY_E2E_WORKERS:-1}" --retries=0 --trace retain-on-failure --reporter=list --output "$output_dir" "$@"
