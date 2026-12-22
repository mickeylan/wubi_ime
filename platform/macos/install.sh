#!/bin/bash
# Install WubiInput.app into ~/Library/Input Methods and the YAML code table
# into ~/Library/Application Support/WubiInput. Does not log you out.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
APP="${1:-$ROOT/target/macos/WubiInput.app}"
DEST="$HOME/Library/Input Methods/WubiInput.app"
SUPPORT="$HOME/Library/Application Support/WubiInput"

if [ ! -d "$APP" ]; then
    echo "missing $APP; run platform/macos/build.sh first" >&2
    exit 1
fi

mkdir -p "$HOME/Library/Input Methods" "$SUPPORT"
rm -rf "$DEST"
cp -R "$APP" "$DEST"

if [ -f "$ROOT/data/wubi.yaml" ] && [ ! -f "$SUPPORT/wubi.yaml" ]; then
    cp "$ROOT/data/wubi.yaml" "$SUPPORT/wubi.yaml"
    echo "copied code table to $SUPPORT/wubi.yaml"
elif [ ! -f "$SUPPORT/wubi.yaml" ] && [ ! -f "$SUPPORT/wubi.yml" ]; then
    echo "note: no code table at $SUPPORT/wubi.yaml yet; copy the YAML table there (or set WUBI_YAML)"
fi

killall WubiInput 2>/dev/null || true

echo "installed $DEST"
echo "add 五笔 in System Settings > Keyboard > Input Sources (may require logging out and back in)"
