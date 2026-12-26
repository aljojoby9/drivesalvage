#!/usr/bin/env bash
# Builds dist/DriveSalvage-<version>-macOS-universal.dmg
#
# Usage: scripts/build-macos.sh [version]      (default: workspace version from Cargo.toml)
#
# Environment (all optional):
#   BUNDLE_ID                 CFBundleIdentifier (default com.drivesalvage.app)
#   APPLE_SIGNING_IDENTITY    e.g. "Developer ID Application: Example Corp (ABCDE12345)"
#   APPLE_CERT_P12_BASE64 / APPLE_CERT_PASSWORD
#                             if both set, the certificate is imported into a temporary keychain
#   APPLE_ID / APPLE_TEAM_ID / APPLE_APP_PASSWORD
#                             if all set (and signing is on), the dmg is notarized and stapled
set -euo pipefail

BUNDLE_ID="${BUNDLE_ID:-com.drivesalvage.app}"
APP_NAME="DriveSalvage"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CARGO_VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
VERSION="${1:-$CARGO_VERSION}"
VERSION="${VERSION#v}"
[[ -n "$VERSION" ]] || { echo "error: could not determine version" >&2; exit 1; }
# The app shows the Cargo version, so a mismatched tag would ship a mislabelled build.
if [[ "$VERSION" != "$CARGO_VERSION" ]]; then
  echo "error: version $VERSION does not match Cargo.toml ($CARGO_VERSION); bump Cargo.toml first" >&2
  exit 1
fi

if [[ -n "${DRIVESALVAGE_UPDATE_SOURCE:-}" ]]; then
  echo "error: DRIVESALVAGE_UPDATE_SOURCE is for tests only; unset it" >&2
  exit 1
fi

DIST="$ROOT/dist"
STAGE="$ROOT/target/macos-stage"
APP="$STAGE/$APP_NAME.app"
DMG="$DIST/$APP_NAME-$VERSION-macOS-universal.dmg"
KEYCHAIN=""

cleanup() {
  if [[ -n "$KEYCHAIN" ]]; then
    security delete-keychain "$KEYCHAIN" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

echo "==> Building $APP_NAME $VERSION (bundle id $BUNDLE_ID)"
rustup target add aarch64-apple-darwin x86_64-apple-darwin
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --target "$target" -p salvage-gui -p salvage-cli
done

rm -rf "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$DIST"

echo "==> Creating universal binaries"
lipo -create -output "$APP/Contents/MacOS/$APP_NAME" \
  "target/aarch64-apple-darwin/release/$APP_NAME" \
  "target/x86_64-apple-darwin/release/$APP_NAME"
lipo -create -output "$APP/Contents/MacOS/drivesalvage-cli" \
  "target/aarch64-apple-darwin/release/drivesalvage-cli" \
  "target/x86_64-apple-darwin/release/drivesalvage-cli"

echo "==> Assembling bundle"
sed -e "s|@BUNDLE_ID@|$BUNDLE_ID|g" -e "s|@VERSION@|$VERSION|g" \
  packaging/macos/Info.plist > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"

cp assets/icon.icns "$APP/Contents/Resources/icon.icns"
cp LICENSE THIRD-PARTY-NOTICES.txt "$APP/Contents/Resources/"

SIGNED=0
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  if [[ -n "${APPLE_CERT_P12_BASE64:-}" && -n "${APPLE_CERT_PASSWORD:-}" ]]; then
    echo "==> Importing signing certificate into a temporary keychain"
    KEYCHAIN="$STAGE/signing.keychain-db"
    KEYCHAIN_PASSWORD="$(uuidgen)"
    CERT_FILE="$STAGE/cert.p12"
    printf '%s' "$APPLE_CERT_P12_BASE64" | base64 --decode > "$CERT_FILE"
    security create-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
    security set-keychain-settings -lut 21600 "$KEYCHAIN"
    security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
    security import "$CERT_FILE" -k "$KEYCHAIN" -P "$APPLE_CERT_PASSWORD" \
      -T /usr/bin/codesign -T /usr/bin/security
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
      -k "$KEYCHAIN_PASSWORD" "$KEYCHAIN" >/dev/null
    rm -f "$CERT_FILE"
    # Keep the login keychain in the search list so system roots still resolve.
    security list-keychains -d user -s "$KEYCHAIN" login.keychain-db
  fi

  echo "==> Signing with hardened runtime"
  for bin in "$APP/Contents/MacOS/drivesalvage-cli" "$APP/Contents/MacOS/$APP_NAME"; do
    codesign --force --timestamp --options runtime \
      --entitlements packaging/macos/entitlements.plist \
      --sign "$APPLE_SIGNING_IDENTITY" "$bin"
  done
  codesign --force --timestamp --options runtime \
    --entitlements packaging/macos/entitlements.plist \
    --sign "$APPLE_SIGNING_IDENTITY" "$APP"
  codesign --verify --strict --verbose=2 "$APP"
  SIGNED=1
else
  # Without any signature over the bundle, Apple silicon reports a downloaded app as
  # "damaged" and offers no way to open it. An ad-hoc signature gives the ordinary
  # "could not verify" warning, which users can override.
  codesign --force --deep --sign - "$APP"
  codesign --verify --deep --strict "$APP"
  echo "WARNING: APPLE_SIGNING_IDENTITY not set - the app is only ad-hoc signed." >&2
  echo "         Gatekeeper will block it until users choose Open Anyway." >&2
fi

echo "==> Creating disk image"
DMG_ROOT="$STAGE/dmg"
mkdir -p "$DMG_ROOT"
cp -R "$APP" "$DMG_ROOT/"
ln -s /Applications "$DMG_ROOT/Applications"
rm -f "$DMG"
hdiutil create -volname "$APP_NAME" -srcfolder "$DMG_ROOT" -ov -format UDZO "$DMG"

if [[ $SIGNED -eq 1 ]]; then
  codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$DMG"
fi

if [[ $SIGNED -eq 1 && -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
  echo "==> Notarizing (this can take several minutes)"
  xcrun notarytool submit "$DMG" \
    --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD" --wait
  xcrun stapler staple "$DMG"
  xcrun stapler validate "$DMG"
else
  echo "WARNING: dmg is NOT notarized (needs APPLE_SIGNING_IDENTITY plus APPLE_ID, APPLE_TEAM_ID," >&2
  echo "         APPLE_APP_PASSWORD). Users must choose Open Anyway the first time." >&2
fi

echo "==> Done: $DMG"
