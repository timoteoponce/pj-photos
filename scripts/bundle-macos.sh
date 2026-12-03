#!/usr/bin/env bash
# Build the SwiftUI app with SwiftPM and wrap it in a .app bundle.
set -euo pipefail
cd "$(dirname "$0")/../apps/macos"
CONFIG="${1:-release}"
swift build -c "$CONFIG"
BIN="$(swift build -c "$CONFIG" --show-bin-path)/PjPhotos"
APP="build/PJ Photos.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/PjPhotos"
cp Resources/Info.plist "$APP/Contents/Info.plist"
cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
# Face models (People): fetched once by scripts/fetch-models.sh.
../../scripts/fetch-models.sh >/dev/null
cp -R ../../models "$APP/Contents/Resources/models"
# Ad-hoc signature: enough to run locally. Real signing comes with Xcode/Developer ID.
codesign --force --sign - "$APP" >/dev/null
echo "Built: apps/macos/$APP"
