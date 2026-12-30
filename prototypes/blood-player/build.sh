#!/bin/sh
# PROTOTYPE: builds blood-player and blood-fetch in target/blood-player (Linux x86-64). Everything it downloads,
# Blood's compiler included, stays in target/blood-player. Needs clang 19+, git, curl, unzip,
# mpv, and the libraries Blood's `ui` lists: Wayland, XCB, xkbcommon, FreeType, HarfBuzz, Fontconfig.
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=$(CDPATH='' cd -- "$here/../.." && pwd)/target/blood-player
version=0.0.22
commit=0d07ddcf89721ce27cff19f8a346029fc0f28937
wgpu=https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/wgpu-linux-x86_64-release.zip
wgpu_sha=95a4d90c071005a98d03eab348beaa6b07e16eb00d1dcdb9f8348f75eb97ec5a

mkdir -p "$out/home"
export HOME="$out/home"
if [ ! -d "$out/blood" ]; then
  git clone -q --depth 1 -b "v$version" https://github.com/anomalyco/blood "$out/blood.new"
  [ "$(git -C "$out/blood.new" rev-parse HEAD)" = "$commit" ] || { echo "v$version moved" >&2; exit 1; }
  mv "$out/blood.new" "$out/blood"
fi
blood="$HOME/.blood/bin/blood"
[ -x "$blood" ] || sh "$out/blood/tools/install/install.sh" --version "$version" --root "$HOME/.blood"
if [ ! -d "$out/wgpu" ]; then
  curl -fsSL -o "$out/wgpu.zip" "$wgpu"
  echo "$wgpu_sha  $out/wgpu.zip" | sha256sum -c -
  unzip -q "$out/wgpu.zip" -d "$out/wgpu"
fi
cat > "$out/cc" <<CC
#!/bin/sh
exec ${CC:-clang} -DUI_LINUX_HAS_WGPU=1 -I"$out/wgpu/include" -L"$out/wgpu/lib" -Wl,-rpath,"$out/wgpu/lib" "\$@"
CC
chmod +x "$out/cc"

# Blood 0.0.22 refuses to compile `ui` for packages outside its repository, so build in there.
mkdir -p "$out/blood/apps/blood_player"
cp "$here/package.blood" "$here/main.blood" "$here/video.c" "$out/blood/apps/blood_player/"
rm -rf "$out/blood/apps/blood_fetch"
cp -r "$here/fetch" "$out/blood/apps/blood_fetch"
cd "$out/blood"
BLOOD_CC="$out/cc" "$blood" build blood_player.main -o "$out/blood-player"
BLOOD_CC="${CC:-clang}" "$blood" build blood_fetch.main -o "$out/blood-fetch"
