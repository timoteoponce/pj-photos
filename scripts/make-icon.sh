#!/usr/bin/env bash
# Regenerate apps/macos/Resources/AppIcon.icns from scripts/make-icon.swift.
set -euo pipefail
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
swift scripts/make-icon.swift "$TMP/AppIcon.iconset"
iconutil -c icns "$TMP/AppIcon.iconset" -o apps/macos/Resources/AppIcon.icns
echo "Wrote apps/macos/Resources/AppIcon.icns"
