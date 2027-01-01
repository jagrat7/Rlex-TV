#!/usr/bin/env bash
# Runs the end-to-end Tear model test against the real Rlex desktop app,
# rlex-core services, and a throwaway SQLite WAL profile per trial.
#
#   scripts/test-tear.sh
#   scripts/test-tear.sh --runs 100
#   scripts/test-tear.sh --test rlex-e2e --replay tpbt1_... --twice
set -euo pipefail
cd "$(dirname "$0")/.."

if command -v tear >/dev/null 2>&1; then
  cmd=(tear)
elif command -v bunx >/dev/null 2>&1; then
  cmd=(bunx @anomaly/tear)
else
  echo "tear CLI not found on PATH (install tear or bun to run bunx @anomaly/tear)" >&2
  exit 1
fi

if (($# == 0)); then
  exec "${cmd[@]}" test crates/rlex-tear/Cargo.toml --runs 200
else
  exec "${cmd[@]}" test crates/rlex-tear/Cargo.toml "$@"
fi
