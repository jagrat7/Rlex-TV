#!/usr/bin/env bash
# Runs the end-to-end model test: random clicks and keys in the real app, on throwaway profiles.
# Anything Rlex asks of the internet is refused.
#
#   scripts/test-tear.sh                            # 50 runs
#   scripts/test-tear.sh --runs 200 --seed 7
#   scripts/test-tear.sh --replay tpbt1_… --twice   # one failure again
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --quiet -p rlex --example tear_host

refused=http://127.0.0.1:9
host="env RLEX_TEST_OFFLINE=1"
for proxy in HTTP_PROXY HTTPS_PROXY http_proxy https_proxy; do host+=" $proxy=$refused"; done
host+=" NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 target/debug/examples/tear_host"

(($#)) || set -- --runs 50
tear=(tear)
command -v tear >/dev/null || tear=(bunx @anomaly/tear@0.4.0)
exec "${tear[@]}" test --host "$host" "$@"
