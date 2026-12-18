#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
TARGET_TRIPLE="${TARGET_TRIPLE:-$HOST_TRIPLE}"

python3 "$ROOT_DIR/scripts/generate-icon.py"
cargo build --release --workspace --target "$TARGET_TRIPLE"

APP_DIR="$ROOT_DIR/dist/Genseng.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RES_DIR="$CONTENTS_DIR/Resources"

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RES_DIR"

cp "$ROOT_DIR/target/$TARGET_TRIPLE/release/genseng-app" "$MACOS_DIR/Genseng"
cp "$ROOT_DIR/target/$TARGET_TRIPLE/release/genseng-mcp" "$MACOS_DIR/genseng-mcp"
chmod 755 "$MACOS_DIR/Genseng" "$MACOS_DIR/genseng-mcp"

cp "$ROOT_DIR/packaging/Info.plist" "$CONTENTS_DIR/Info.plist"
printf 'APPL????' > "$CONTENTS_DIR/PkgInfo"
cp "$ROOT_DIR/packaging/icon.icns" "$RES_DIR/icon.icns"

codesign --force --options runtime --sign - "$MACOS_DIR/genseng-mcp"
codesign --force --options runtime --entitlements "$ROOT_DIR/packaging/entitlements.plist" --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

echo "Packaged: $APP_DIR ($TARGET_TRIPLE)"
