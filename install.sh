#!/bin/bash
# Builds Parlo, fetches the two engines and installs /Applications/Parlo.app (macOS, Apple silicon).
# Safe to run again after changing the code: settings and models are kept.
# With --package it installs nothing and makes target/parlo-macos-arm64.tar.gz, the release download.
set -euo pipefail
cd "$(dirname "$0")"
package=0
[ "${1:-}" = --package ] && package=1
app="/Applications/Parlo.app"
[ "$package" = 1 ] && app="$PWD/target/package/Parlo.app"
cache="$PWD/target/engines"

# Pinned: src/worker.rs mirrors the struct layouts of exactly these builds.
engines=(
  "speech|https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-macos-arm64-metal.tar.gz|fd0449374270bf29e38669dbb503d9ab646b0ee6f04a6fff208f2e76c41bde2a|libtranscribe.dylib libggml.dylib libggml-base.dylib libggml-cpu.dylib libggml-metal.dylib"
  "translate|https://github.com/ggml-org/llama.cpp/releases/download/b13327/llama-b13327-bin-macos-arm64.tar.gz|362037b54d1471682ce5fc1c5fdeaaa63862ea0036c444ee2fdaf38370260a18|libllama.1.dylib libggml.1.dylib libggml-base.1.dylib libggml-cpu.1.dylib libggml-blas.1.dylib libggml-metal.1.dylib libggml-rpc.1.dylib"
)

[ "$(uname -m)" = arm64 ] || { echo "Parlo for macOS needs Apple silicon"; exit 1; }
cargo build --release --locked
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

for e in "${engines[@]}"; do
  IFS='|' read -r name url sha libs <<<"$e"
  ready="$cache/$name"
  archive="$cache/$(basename "$url")"
  mkdir -p "$ready" "$ready.files"
  if [ ! -f "$archive" ] || [ "$(shasum -a 256 "$archive" | cut -d' ' -f1)" != "$sha" ]; then
    echo "Downloading the $name engine"
    curl -fL --progress-bar -o "$archive" "$url"
    [ "$(shasum -a 256 "$archive" | cut -d' ' -f1)" = "$sha" ] || { echo "$archive doesn't match its checksum"; exit 1; }
  fi
  tar -xzf "$archive" -C "$ready.files"
  for lib in $libs; do
    found=$(find "$ready.files" -name "$lib" | head -1)
    [ -n "$found" ] || { echo "$lib is missing from $archive"; exit 1; }
    cp -L "$found" "$ready/$lib" # the archives use symlinks for versioned names
  done
  # Also beside the build output, so `cargo run --release` works.
  mkdir -p "target/release/$name"
  cp "$ready"/*.dylib "target/release/$name/"
done

# Close a running copy, including its engine processes, so the files can be replaced.
first_install=1
[ -d "$app" ] && first_install=0
if [ "$package" = 0 ] && pgrep -x parlo >/dev/null; then
  target/release/parlo --quit || true
  for _ in $(seq 30); do pgrep -x parlo >/dev/null || break; sleep 0.1; done
  pkill -x parlo || true
  sleep 0.3
fi

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/parlo "$app/Contents/MacOS/parlo"
for e in "${engines[@]}"; do
  name=${e%%|*}
  mkdir -p "$app/Contents/MacOS/$name"
  cp "$cache/$name"/*.dylib "$app/Contents/MacOS/$name/"
done

cp assets/THIRD-PARTY.txt "$app/Contents/Resources/"

# The app icon, from the PNGs inside the Windows icon file.
iconset="$cache/Parlo.iconset"
rm -rf "$iconset" && mkdir -p "$iconset"
python3 - "$iconset" <<'EOF'
import struct, sys
b = open('assets/parlo.ico', 'rb').read()
names = {16: ['16x16'], 32: ['16x16@2x', '32x32'], 64: ['32x32@2x'], 128: ['128x128'], 256: ['128x128@2x', '256x256']}
for i in range(struct.unpack('<H', b[4:6])[0]):
    w, _, _, _, _, _, size, at = struct.unpack('<BBBBHHII', b[6 + 16 * i:22 + 16 * i])
    for n in names.get(w or 256, []):
        open(f'{sys.argv[1]}/icon_{n}.png', 'wb').write(b[at:at + size])
EOF
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Parlo.icns"

cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>app.parlo</string>
  <key>CFBundleName</key><string>Parlo</string>
  <key>CFBundleDisplayName</key><string>Parlo</string>
  <key>CFBundleExecutable</key><string>parlo</string>
  <key>CFBundleIconFile</key><string>Parlo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Parlo listens while you dictate, after you press the shortcut.</string>
</dict>
</plist>
EOF

# Permissions belong to the signature. With the "Parlo Signing" certificate they survive updates; without
# it the build is signed ad hoc, and macOS asks for Accessibility again after each one. The certificate is
# self-signed, so it isn't listed as valid (-v), but its fingerprint works.
identity=$(security find-identity -p codesigning | awk '/"Parlo Signing"/ && !found { print $2; found = 1 }')
codesign --force --deep --sign "${identity:--}" "$app"

if [ "$package" = 1 ]; then
  archive="$PWD/target/parlo-macos-arm64.tar.gz"
  COPYFILE_DISABLE=1 tar -czf "$archive" -C "$(dirname "$app")" Parlo.app
  echo "Made $archive"
  exit
fi

# On by default; after that the switch in Settings decides.
if [ "$first_install" = 1 ]; then
  plist="$HOME/Library/LaunchAgents/app.parlo.plist"
  mkdir -p "$(dirname "$plist")"
  cat >"$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>app.parlo</string>
  <key>ProgramArguments</key><array><string>/usr/bin/open</string><string>$app</string></array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
EOF
fi

open "$app"
echo "Installed to $app ($(du -sh "$app" | cut -f1))"
