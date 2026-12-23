#!/bin/sh
# Bundle the binary into Veloce.app for local runs.
#
# Usage: scripts/bundle-macos.sh [debug|release]

set -eu

PROFILE="${1:-release}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/target/Veloce.app"
BIN="$ROOT/target/$PROFILE/veloce"

if [ ! -x "$BIN" ]; then
    echo "error: $BIN not found. Run: cargo build --$PROFILE" >&2
    exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/veloce"
cp "$ROOT/packaging/macos/Info.plist" "$APP/Contents/Info.plist"
if [ -f "$ROOT/packaging/macos/AppIcon.icns" ]; then
    cp "$ROOT/packaging/macos/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
fi

# Ad-hoc signature: enough for local runs and Gatekeeper-free launches on this
# machine. Distribution needs a Developer ID (see scripts/package-macos.sh).
codesign --force --sign - --timestamp=none "$APP" >/dev/null 2>&1 || \
    echo "warning: ad-hoc codesign failed; the bundle still runs locally" >&2

echo "$APP"
