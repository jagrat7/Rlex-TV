#!/usr/bin/env bash
# Checks the workspace's layout rules. Lists every one that's broken, and exits 1 if any are.
#
#   scripts/guardrails.sh
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

max_lines=800
max_root_files=10
failed=0

fail() {
  echo "FAIL  $*"
  failed=1
}

mapfile -t sources < <(git ls-files -- 'apps/*.rs' 'crates/*.rs')
((${#sources[@]})) || fail "found no tracked .rs files under apps/ and crates/"

for file in "${sources[@]}"; do
  lines=$(wc -l <"$file")
  ((lines <= max_lines)) || fail "$file has $lines lines; the limit is $max_lines"
done

root_files=$(git ls-files -- 'apps/desktop/src/*.rs' | grep -cE '^apps/desktop/src/[^/]+$')
((root_files <= max_root_files)) ||
  fail "apps/desktop/src/ has $root_files .rs files at its root; the limit is $max_root_files"

if found=$(git grep -nE 'use[[:space:]]+crate::(\*|\{[^}]*[{,[:space:]]\*)' -- 'apps/*.rs' 'crates/*.rs'); then
  fail "wildcard imports of the crate root:"
  echo "$found"
fi

# Resolve the user profile at desktop startup. Services and pages use the supplied root.
if found=$(git grep -nE '(^|[^[:alnum:]_])data_dir\(' -- 'crates/rlex-core/src/*.rs' 'apps/desktop/src/*.rs' ':!crates/rlex-core/src/store.rs' ':!apps/desktop/src/app.rs' ':!apps/desktop/src/main.rs'); then
  fail "use the profile supplied at startup instead of resolving the data directory:"
  echo "$found"
fi

for crate_root in crates/rlex-core/src/lib.rs apps/desktop/src/lib.rs apps/desktop/src/main.rs; do
  grep -qE '^#!\[forbid\(unsafe_code\)\]' "$crate_root" ||
    fail "$crate_root must have #![forbid(unsafe_code)]"
done

# A dependency's own line or table, or one renamed with `package = "…"`.
if found=$(grep -nE '^[[:space:]]*(rune|wgpu)[A-Za-z0-9_-]*[[:space:]]*[=.]|dependencies\.(rune|wgpu)|package[[:space:]]*=[[:space:]]*"(rune|wgpu)' crates/rlex-core/Cargo.toml); then
  fail "rlex-core is headless, but its Cargo.toml depends on rune or wgpu:"
  echo "$found"
fi

rune_lines=$(grep -E '^[^#]*github\.com/anomalyco/rune(\.git)?"' Cargo.toml)
revs=$(sed -n 's/.*rev[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' <<<"$rune_lines" | sort -u)
if [[ -z $rune_lines ]]; then
  fail "Cargo.toml has no anomalyco/rune dependency to check"
elif grep -qvE 'rev[[:space:]]*=' <<<"$rune_lines"; then
  fail "every anomalyco/rune dependency in Cargo.toml must pin a rev"
elif (($(wc -l <<<"$revs") != 1)); then
  fail "anomalyco/rune is pinned to different revs in Cargo.toml:" $revs
fi

if found=$(grep -n '\.backdrop_blur' apps/desktop/src/shell/topbar.rs apps/desktop/src/detail/mod.rs); then
  fail "the top bar and sheets stay up, so they mustn't blur what's behind them:"
  echo "$found"
fi

((failed)) || echo "guardrails: ${#sources[@]} Rust files, all rules hold"
exit "$failed"
