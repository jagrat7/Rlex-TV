#!/bin/sh
# Builds rlex-share next to Rlex in target/debug or target/release (Linux x86-64).
#
#   share/build.sh [debug|release]
#
# Downloads the Blood compiler into target/blood the first time. Needs clang 16+, curl and git.
set -eu
profile=${1:-release}
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(dirname -- "$here")
out="$root/target/$profile"
version=0.0.22
installer=https://raw.githubusercontent.com/anomalyco/blood/0d07ddcf89721ce27cff19f8a346029fc0f28937/tools/install/install.sh

# Blood keeps its downloads and caches in the home folder; these stay in target.
mkdir -p "$root/target/blood" "$out"
export HOME="$root/target/blood"
blood="$HOME/.blood/bin/blood"
if [ ! -x "$blood" ]; then
  curl -fsSL -o "$HOME/install.sh" "$installer"
  sh "$HOME/install.sh" --version "$version" --root "$HOME/.blood"
fi
cd "$here"
"$blood" pkg fetch
"$blood" build rlex_share.main -o "$out/rlex-share"
