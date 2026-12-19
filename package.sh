#!/bin/bash
# arm64 の Glide.app を組み立て、Glide-<VERSION>.dmg を作る。
# 配布用に署名する場合: CODESIGN_IDENTITY="Developer ID Application: ..." ./package.sh
set -euo pipefail
cd "$(dirname "$0")"

TARGET=aarch64-apple-darwin
VERSION="$(tr -d '[:space:]' < VERSION)"
IDENTITY="${CODESIGN_IDENTITY:--}"   # 既定は ad-hoc 署名
DMG="Glide-${VERSION}.dmg"
STAGE=build/dmg
APP="$STAGE/Glide.app"

[[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "VERSION は v1.2.3 の形式にしてください: $VERSION" >&2; exit 1; }
command -v cargo >/dev/null || source "$HOME/.cargo/env"

export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --release --locked --target "$TARGET"

rm -rf "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$TARGET/release/glide" "$APP/Contents/MacOS/glide"
cp assets/Info.plist "$APP/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "${VERSION#v}" "$APP/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${VERSION#v}" "$APP/Contents/Info.plist"

# アプリアイコン: pics/icon.png → icon.icns
rm -rf build/icon.iconset
swift scripts/make-icon.swift pics/icon.png build/icon.iconset
iconutil -c icns build/icon.iconset -o "$APP/Contents/Resources/icon.icns"

if [[ "$IDENTITY" == "-" ]]; then
  codesign --force --sign - "$APP"
else
  codesign --force --options runtime --timestamp --entitlements assets/Glide.entitlements --sign "$IDENTITY" "$APP"
fi
codesign --verify --strict "$APP"

ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname Glide -srcfolder "$STAGE" -format UDZO "$DMG"
echo "作成しました: $DMG"
