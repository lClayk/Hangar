#!/bin/sh
# Builds the macOS download: a universal (Apple silicon and Intel) Hangar.app with Hangar,
# HangarMCP and hangar-sync in Contents/MacOS, zipped the way updates.rs expects it, with
# SHA256SUMS.txt beside it. Run on macOS after `cargo build --release --workspace --bins` for
# aarch64-apple-darwin and x86_64-apple-darwin; release.yml shows the build. Needs cargo-about, unless
# the first argument names the crates' licenses it already generated.
# The app is signed ad hoc unless MACOS_SIGNING_IDENTITY names a Developer ID certificate in the
# keychain.
set -eu
root=$(cd "$(dirname "$0")" && pwd)
version=$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" |
    python3 -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "hangar"))')
target="${CARGO_TARGET_DIR:-$root/target}"
out="$root/dist"
app="$out/Hangar.app"
resources="$app/Contents/Resources"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$resources/licenses"

for exe in Hangar HangarMCP hangar-sync; do
    lipo -create -output "$app/Contents/MacOS/$exe" \
        "$target/aarch64-apple-darwin/release/$exe" "$target/x86_64-apple-darwin/release/$exe"
done

# LSUIElement: a menu bar app, with no Dock icon while only the menu bar icon is up.
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Hangar</string>
    <key>CFBundleDisplayName</key><string>Hangar</string>
    <key>CFBundleIdentifier</key><string>com.lclayk.hangar</string>
    <key>CFBundleExecutable</key><string>Hangar</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

# The app icon: the 256 px PNG inside hangar.ico (the entry whose width byte is 0), scaled down for
# the smaller sizes and never up.
iconset="$out/AppIcon.iconset"
mkdir -p "$iconset"
python3 - "$root/crates/app/assets/brand/hangar.ico" "$iconset/icon_256x256.png" <<'EOF'
import struct, sys
data = open(sys.argv[1], "rb").read()
count = struct.unpack_from("<H", data, 4)[0]
for index in range(count):
    width, _, _, _, _, _, size, offset = struct.unpack_from("<BBBBHHII", data, 6 + 16 * index)
    if width == 0:
        open(sys.argv[2], "wb").write(data[offset:offset + size])
        break
else:
    sys.exit("hangar.ico has no 256 px image")
EOF
for size in 16 32 128; do
    sips -z $size $size "$iconset/icon_256x256.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double "$iconset/icon_256x256.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$resources/AppIcon.icns"
rm -rf "$iconset"

cp "$root/README.md" "$root/LICENSE" "$root/PRIVACY.md" "$resources/"
if [ -n "${1:-}" ]; then
    cp "$1" "$resources/licenses/rust-crates.txt"
else
    cargo about generate --locked --workspace --manifest-path "$root/Cargo.toml" -o "$resources/licenses/rust-crates.txt" "$root/about.hbs"
fi
cp "$root/crates/app/assets/fonts/Inter-LICENSE.txt" "$resources/licenses/"
# The Studio plugin's MPL-2.0 modules are embedded in the executables; ship their source alongside.
cp -R "$root/crates/server/bridge" "$resources/licenses/bridge"

identity="${MACOS_SIGNING_IDENTITY:--}"
# Notarization needs a secure timestamp; an ad hoc signature cannot have one.
if [ "$identity" = "-" ]; then stamp=--timestamp=none; else stamp=--timestamp; fi
for exe in HangarMCP hangar-sync Hangar; do
    codesign --force --options runtime "$stamp" --sign "$identity" "$app/Contents/MacOS/$exe"
done
codesign --force --options runtime "$stamp" --sign "$identity" "$app"
codesign --verify --strict "$app"

zip="$out/Hangar-$version-macos.zip"
ditto -c -k --keepParent "$app" "$zip"
(cd "$out" && shasum -a 256 "$(basename "$zip")" > SHA256SUMS.txt)
echo "Built $(basename "$zip") ($(du -h "$zip" | cut -f1))"
