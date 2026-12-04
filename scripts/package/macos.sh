#!/usr/bin/env bash
# Builds Hush.app as a universal (Apple silicon and Intel) bundle, a drag-to-install
# DMG and a portable ZIP in target/release/bundle.
#
# Local builds are signed ad hoc. APPLE_SIGN_IDENTITY (with APPLE_TEAM_ID) switches to
# Developer ID; APPLE_NOTARIZE=1 also notarizes and staples the app and the DMG.
# APPLE_REQUIRE_SIGNING=1 fails instead of falling back to ad hoc.
set -euo pipefail
cd "$(dirname "$0")/../.."

NAME=Hush
EXECUTABLE=hush
BUNDLE_ID=com.lassevestergaard.hush
VERSION=${HUSH_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}
BUILD=$(git rev-list --count HEAD 2>/dev/null || echo 1)
MIN_MACOS=12.0
OUT=target/release/bundle
APP="$OUT/$NAME.app"
ZIP="$NAME-macos-universal.zip"
DMG="$NAME-macos-universal.dmg"
identity=${APPLE_SIGN_IDENTITY:--}

if [[ "${APPLE_REQUIRE_SIGNING:-0}" == 1 || "${APPLE_NOTARIZE:-0}" == 1 ]]; then
    [[ "$identity" != - ]] || { echo "Developer ID signing credentials are required." >&2; exit 1; }
fi
if [[ "$identity" != - ]]; then
    [[ "${APPLE_TEAM_ID:-}" =~ ^[A-Z0-9]{10}$ ]] || { echo "APPLE_TEAM_ID is required for Developer ID signing." >&2; exit 1; }
fi

echo "Building $NAME $VERSION for Apple silicon and Intel…"
export MACOSX_DEPLOYMENT_TARGET=$MIN_MACOS
for target in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked --target "$target"
done

echo "Assembling ${APP}…"
rm -rf "$OUT"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/$EXECUTABLE" \
    "target/aarch64-apple-darwin/release/$EXECUTABLE" \
    "target/x86_64-apple-darwin/release/$EXECUTABLE"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>$NAME</string>
    <key>CFBundleExecutable</key>
    <string>$EXECUTABLE</string>
    <key>CFBundleIdentifier</key>
    <string>$BUNDLE_ID</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>$NAME</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION%%[-+]*}</string>
    <key>CFBundleVersion</key>
    <string>$BUILD</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key>
    <string>$MIN_MACOS</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

sign_args=(--force --sign "$identity")
if [[ "$identity" == - ]]; then
    echo "Signing ad hoc (local build)…"
    sign_args+=(--timestamp=none)
else
    echo "Signing with Developer ID for team ${APPLE_TEAM_ID}…"
    sign_args+=(--timestamp)
    [[ -z "${APPLE_SIGNING_KEYCHAIN:-}" ]] || sign_args+=(--keychain "$APPLE_SIGNING_KEYCHAIN")
fi
codesign "${sign_args[@]}" --options runtime "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"
if [[ "$identity" != - ]]; then
    details=$(codesign --display --verbose=4 "$APP" 2>&1)
    [[ "$details" == *"Authority=Developer ID Application:"* &&
       "$details" == *"TeamIdentifier=$APPLE_TEAM_ID"* &&
       "$details" == *"(runtime)"* && "$details" == *"Timestamp="* ]] \
        || { echo "Developer ID, team, hardened runtime or timestamp check failed." >&2; exit 1; }
fi

if [[ "${APPLE_NOTARIZE:-0}" == 1 ]]; then
    archive=$(mktemp -d)
    trap 'rm -rf "$archive"' EXIT
    ditto -c -k --keepParent "$APP" "$archive/$NAME.zip"
    ./scripts/package/macos-notarize.sh "$archive/$NAME.zip"
    xcrun stapler staple "$APP"
    xcrun stapler validate "$APP"
    spctl --assess --type execute --verbose=2 "$APP"
fi

echo "Building ${DMG}…"
stage=$(mktemp -d "$OUT/dmg.XXXXXX")
ditto "$APP" "$stage/$NAME.app"
ln -s /Applications "$stage/Applications"
hdiutil create -volname "$NAME" -srcfolder "$stage" -ov -format UDZO "$OUT/$DMG"
rm -rf "$stage"
hdiutil verify "$OUT/$DMG"
if [[ "$identity" != - ]]; then
    codesign "${sign_args[@]}" "$OUT/$DMG"
    codesign --verify --strict --verbose=2 "$OUT/$DMG"
fi
if [[ "${APPLE_NOTARIZE:-0}" == 1 ]]; then
    ./scripts/package/macos-notarize.sh "$OUT/$DMG"
    xcrun stapler staple "$OUT/$DMG"
    xcrun stapler validate "$OUT/$DMG"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$OUT/$DMG"
fi

# A ZIP can't be stapled, so it is made from the already stapled app. Checksums come last,
# after every signature and ticket is final.
ditto -c -k --keepParent "$APP" "$OUT/$ZIP"
(cd "$OUT" && shasum -a 256 "$ZIP" > "$ZIP.sha256" && shasum -a 256 "$DMG" > "$DMG.sha256")
echo "Built $OUT/$ZIP and $OUT/$DMG ($VERSION, build $BUILD)"
