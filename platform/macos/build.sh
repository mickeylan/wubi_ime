#!/bin/bash
# Build WubiInput.app: Rust static library (wubi-ime-ffi) + Swift InputMethodKit shell.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT_DIR="${1:-$ROOT/target/macos}"
APP="$OUT_DIR/WubiInput.app"

cd "$ROOT"
cargo build --release -p wubi-ime-ffi ${CARGO_OFFLINE:+--offline}

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "platform/macos/WubiInput/Resources/Info.plist" "$APP/Contents/Info.plist"

swiftc -O \
    -module-name WubiInput \
    -import-objc-header "platform/macos/WubiInput/include/wubi_ffi.h" \
    -L "$ROOT/target/release" -lwubi_ime_ffi \
    -framework Cocoa -framework InputMethodKit -framework Carbon \
    -o "$APP/Contents/MacOS/WubiInput" \
    platform/macos/WubiInput/Sources/*.swift

# The code table is not distributed with the repository; bundle it if the
# caller has generated one, or copy it into Application Support at install time.
if [ -f "$ROOT/data/wubi.yaml" ]; then
    cp "$ROOT/data/wubi.yaml" "$APP/Contents/Resources/wubi.yaml"
fi
if [ -f "$ROOT/assets/wubi-roots.jpg" ]; then
    cp "$ROOT/assets/wubi-roots.jpg" "$APP/Contents/Resources/wubi-roots.jpg"
fi

if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "$APP"
fi

echo "built $APP"
