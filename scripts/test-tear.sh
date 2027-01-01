#!/usr/bin/env bash
# Runs the Pass 1 end-to-end Tear model test against the real Rlex desktop host.
#
#   scripts/test-tear.sh [--runs 50 ...]
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build -p rlex --example tear_host --quiet
host="target/debug/examples/tear_host"

if (($# == 0)); then
  set -- --runs 50
fi

if command -v tear >/dev/null 2>&1; then
  exec tear test --host "$host" "$@"
fi
exec bunx @anomaly/tear test --host "$host" "$@"
