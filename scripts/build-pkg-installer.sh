#!/bin/sh
set -eu

if [ "$(uname -s)" != "Darwin" ]; then
    echo "This script must be run on macOS." >&2
    exit 1
fi

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
sh "$ROOT/scripts/build-macos-app.sh"

VERSION=0.9.1
APP="$ROOT/target/Schoolview-$VERSION.app"
PKG="$ROOT/target/Schoolview-$VERSION.pkg"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/schoolview-pkg.XXXXXX")"
STAGE="$WORK/root"
COMPONENTS="$WORK/components.plist"
trap 'rm -rf "$WORK"' EXIT HUP INT TERM

mkdir -p "$STAGE/Applications"
ditto "$APP" "$STAGE/Applications/Schoolview.app"
pkgbuild --analyze --root "$STAGE" "$COMPONENTS"
/usr/libexec/PlistBuddy -c 'Set :0:BundleIsRelocatable false' "$COMPONENTS"

pkgbuild \
    --root "$STAGE" \
    --component-plist "$COMPONENTS" \
    --install-location / \
    --identifier com.willcodes.schoolview.pkg \
    --version "$VERSION" \
    --ownership recommended \
    "$PKG"

printf 'Built unsigned local-use installer: %s\n' "$PKG"
