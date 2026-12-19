#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
./scripts/build-app.sh

pkill -x 'Port Menu' 2>/dev/null || true
pkill -x 'port-menu' 2>/dev/null || true
pkill -x 'port-menu-ui' 2>/dev/null || true

# Wait for existing instances to release the single-instance lock before launching the new binary.
for _ in $(seq 1 30); do
  if ! pgrep -x 'Port Menu' >/dev/null && ! pgrep -x 'port-menu' >/dev/null && ! pgrep -x 'port-menu-ui' >/dev/null; then
    break
  fi
  sleep 0.1
done

DEST="/Applications/Port Menu.app"
STAGE="/Applications/Port Menu.app.new.$$"
BACKUP="/Applications/Port Menu.app.bak.$$"

rm -rf "$STAGE" "$BACKUP"
cp -R "dist/Port Menu.app" "$STAGE"
if [[ -d "$DEST" ]]; then
  mv "$DEST" "$BACKUP"
fi
if mv "$STAGE" "$DEST"; then
  rm -rf "$BACKUP"
else
  [[ -d "$BACKUP" ]] && mv "$BACKUP" "$DEST"
  exit 1
fi

open -a "$DEST"
sleep 0.5
if pgrep -x 'port-menu' >/dev/null; then
  echo "Installed and running: $DEST"
else
  echo "Installed $DEST, but port-menu did not stay running." >&2
  exit 1
fi
