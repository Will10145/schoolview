#!/bin/sh
set -eu

if [ "$(uname -s)" != "Darwin" ]; then
    echo "This script must be run on macOS." >&2
    exit 1
fi

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
sh "$ROOT/scripts/build-macos-app.sh"

APP="$ROOT/target/Schoolview.app"
PKG="$ROOT/target/Schoolview-0.9.0.pkg"

pkgbuild \
    --component "$APP" \
    --install-location /Applications \
    --identifier com.willcodes.schoolview.pkg \
    --version 0.9.0 \
    --ownership recommended \
    "$PKG"

printf 'Built unsigned local-use installer: %s\n' "$PKG"
