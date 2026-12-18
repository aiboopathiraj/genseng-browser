#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
TARGET_TRIPLE="${TARGET_TRIPLE:-$HOST_TRIPLE}"
VERSION="${VERSION:-0.1.0}"

"$ROOT_DIR/scripts/package-mac.sh"

APP_DIR="$ROOT_DIR/dist/Genseng.app"
DMG_PATH="$ROOT_DIR/dist/Genseng-${VERSION}-${TARGET_TRIPLE}.dmg"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

cp -R "$APP_DIR" "$STAGE_DIR/Genseng.app"
ln -s /Applications "$STAGE_DIR/Applications"

rm -f "$DMG_PATH"
hdiutil create \
  -volname "Genseng Browser" \
  -srcfolder "$STAGE_DIR" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

hdiutil verify "$DMG_PATH"
echo "Created DMG: $DMG_PATH"
