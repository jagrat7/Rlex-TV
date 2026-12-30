#!/bin/bash
# Package the native Apple Silicon executable. libmpv is loaded from Homebrew.
set -euo pipefail
version=${1:?expected release version}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/Rlex.app"
contents="$app/Contents"
icons="$work/Rlex.iconset"
mkdir -p "$contents/MacOS" "$contents/Resources" "$icons" dist
install -m 755 target/release/rlex "$contents/MacOS/rlex"
lipo "$contents/MacOS/rlex" -verify_arch arm64
for size in 16 32 128 256 512; do
  cp "assets/logo/rlex-$size.png" "$icons/icon_${size}x${size}.png"
  cp "assets/logo/rlex-$((size * 2)).png" "$icons/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$icons" -o "$contents/Resources/Rlex.icns"
cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>rlex</string>
  <key>CFBundleName</key><string>Rlex</string>
  <key>CFBundleIdentifier</key><string>com.github.jagrat7.rlex</string>
  <key>CFBundleIconFile</key><string>Rlex.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version%%-*}</string>
  <key>CFBundleVersion</key><string>${version%%-*}</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
ditto -c -k --keepParent "$app" dist/rlex-macos-arm64.zip
