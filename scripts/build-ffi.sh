#!/usr/bin/env bash
# Build the Rust core as a static library and (re)generate the Swift bindings
# into the macOS Swift package. Generated files are not committed.
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE="${1:-release}"
# Match the Swift package's minimum macOS so the linker doesn't warn.
export MACOSX_DEPLOYMENT_TARGET=14.0
MAC=apps/macos

cargo build --profile "$PROFILE" -p pj-photos-ffi
OUT="target/$PROFILE"
[ "$PROFILE" = dev ] && OUT=target/debug

GEN="$(mktemp -d)"
cargo run -q --profile "$PROFILE" -p pj-photos-ffi --bin uniffi-bindgen -- \
  generate --library "$OUT/libpj_photos_ffi.dylib" --language swift --out-dir "$GEN"

# These folders hold only generated files (not in git), so a fresh checkout lacks them.
mkdir -p "$MAC/Sources/pj_photos_ffiFFI/include" "$MAC/Sources/PjPhotosCore"
install -m 644 "$GEN/pj_photos_ffiFFI.h"         "$MAC/Sources/pj_photos_ffiFFI/include/pj_photos_ffiFFI.h"
install -m 644 "$GEN/pj_photos_ffiFFI.modulemap" "$MAC/Sources/pj_photos_ffiFFI/include/module.modulemap"
install -m 644 "$GEN/pj_photos_ffi.swift"        "$MAC/Sources/PjPhotosCore/pj_photos_ffi.swift"
mkdir -p "$MAC/lib"
# Only the static archive goes here, so the app has no runtime dylib dependency.
install -m 644 "$OUT/libpj_photos_ffi.a" "$MAC/lib/libpj_photos_ffi.a"
rm -rf "$GEN"
echo "FFI ready: $MAC/lib/libpj_photos_ffi.a + Swift bindings"
