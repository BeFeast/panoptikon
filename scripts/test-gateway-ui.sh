#!/usr/bin/env bash
# Run only the Gateway slice tests against an isolated Controller and Gateway.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
server=$(realpath "${1:?pass Controller integration test binary}")
gateway_test=$(realpath "${2:?pass gateway API test binary}")
output_dir=$(realpath -m "${3:-$repo/web/test-results/gateway-ui}")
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

GATEWAY_E2E_DIR="$scratch" GATEWAY_E2E_FIXTURES="$repo/gateway/tests/fixtures" \
  "$gateway_test" --exact playwright_gateway --ignored --nocapture >"$scratch/gateway.log" 2>&1 &
gateway_pid=$!
for _ in {1..50}; do
  [[ -s "$scratch/gateway-ready" ]] && break
  kill -0 "$gateway_pid"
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
  bunx playwright test gateway-slice.spec.ts --workers=1 --retries=0 --reporter=list --output "$output_dir"
