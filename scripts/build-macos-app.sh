#!/bin/sh
set -eu

if [ "$(uname -s)" != "Darwin" ]; then
    echo "This script must be run on macOS." >&2
    exit 1
fi

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cargo build --release --manifest-path "$ROOT/Cargo.toml"

APP="$ROOT/target/Schoolview-0.9.1.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks"
cp "$ROOT/target/release/schoolview" "$APP/Contents/MacOS/schoolview"
cp "$ROOT/macos/Info.plist" "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

SPARKLE_BUILD_PATH="$(swift build \
    --package-path "$ROOT/macos/sparkle-bridge" \
    --scratch-path "$ROOT/target/sparkle-build" \
    --configuration release \
    --show-bin-path)"
cp "$SPARKLE_BUILD_PATH/libSchoolviewSparkleBridge.dylib" "$APP/Contents/Frameworks/"
ditto "$SPARKLE_BUILD_PATH/Sparkle.framework" "$APP/Contents/Frameworks/Sparkle.framework"
install_name_tool -delete_rpath "$SPARKLE_BUILD_PATH" "$APP/Contents/MacOS/schoolview"
if otool -l "$APP/Contents/Frameworks/libSchoolviewSparkleBridge.dylib" |
  grep -Fq 'path /Library/Developer/CommandLineTools/Library/Developer/Frameworks '; then
  install_name_tool -delete_rpath \
    /Library/Developer/CommandLineTools/Library/Developer/Frameworks \
    "$APP/Contents/Frameworks/libSchoolviewSparkleBridge.dylib"
fi

if [ -n "${SCHOOLVIEW_SPARKLE_FEED_URL:-}" ]; then
    plutil -insert SUFeedURL -string "$SCHOOLVIEW_SPARKLE_FEED_URL" \
        "$APP/Contents/Info.plist"
fi

codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP"
printf 'Built %s\n' "$APP"
