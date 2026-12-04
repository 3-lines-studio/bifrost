#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
port=${BIFROST_TEST_PORT:-18095}
base="http://127.0.0.1:$port"
pid=""
cleanup() {
  if [[ -n "$pid" ]]; then
    kill -TERM "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT

cd "$root"
(cd rust/examples/svelte-app-router && bun install --frozen-lockfile >/dev/null 2>&1 || bun install >/dev/null)
cargo build --release --manifest-path rust/Cargo.toml -p bifrost-cli
./rust/target/release/bifrost build ./rust/examples/svelte-app-router

# Verify one-off commands/ subcommand runs and exits without starting Bun/server.
cmd_out=$(./rust/target/release/svelte-app-router ping)
if [[ "$cmd_out" != "pong" ]]; then
  echo "expected 'pong' from one-off command, got: $cmd_out" >&2
  exit 1
fi

BIFROST_ADDR="127.0.0.1:$port" ./rust/target/release/svelte-app-router >/tmp/bifrost-rust-integration.log 2>&1 &
pid=$!

ready=0
for _ in $(seq 1 200); do
  if curl -fsS "$base/_bifrost/ready" >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 0.05
done
if [[ "$ready" != 1 ]]; then
  cat /tmp/bifrost-rust-integration.log >&2
  exit 1
fi

BIFROST_TEST_URL="$base" bun ./scripts/rust-browser.mjs
