#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo build --release --workspace

APP="dist/Port Menu.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp target/release/port-menu "$APP/Contents/MacOS/port-menu"
cp target/release/port-menu-ui "$APP/Contents/MacOS/port-menu-ui"
cp assets/Info.plist "$APP/Contents/Info.plist"
cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
printf 'APPL????' > "$APP/Contents/PkgInfo"

IDENTITY="${CODE_SIGN_IDENTITY:--}"
if [[ "$IDENTITY" == "-" ]]; then
  codesign --force --sign - "$APP/Contents/MacOS/port-menu-ui"
  codesign --force --sign - "$APP/Contents/MacOS/port-menu"
  codesign --force --sign - "$APP"
else
  codesign --force --options runtime --timestamp --sign "$IDENTITY" "$APP/Contents/MacOS/port-menu-ui"
  codesign --force --options runtime --timestamp --sign "$IDENTITY" "$APP/Contents/MacOS/port-menu"
  codesign --force --options runtime --timestamp --sign "$IDENTITY" "$APP"
fi

codesign --verify --deep --strict --verbose=2 "$APP"
echo "Built and signed: $PWD/$APP ($(du -sh "$APP" | awk '{print $1}'))"
