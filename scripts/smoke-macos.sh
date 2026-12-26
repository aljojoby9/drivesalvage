#!/usr/bin/env bash
# Checks a finished .dmg the way an employee would use it, and fails if anything is wrong:
# installs the app from the disk image, opens a test disk in it, and recovers files whose
# SHA-256 is known. Uses only a virtual disk it creates; never touches a physical drive.
#
# Usage: scripts/smoke-macos.sh dist/DriveSalvage-<version>-macOS-universal.dmg [work dir]
#
# Meant for build machines: it needs passwordless sudo and replaces /Applications/DriveSalvage.app.
set -euo pipefail

DMG="$1"
WORK="${2:-${TMPDIR:-/tmp}/drivesalvage-smoke}"
APP=/Applications/DriveSalvage.app
CLI="$APP/Contents/MacOS/drivesalvage-cli"
rm -rf "$WORK"
mkdir -p "$WORK"
DISK=""
cleanup() {
  [[ -z "$DISK" ]] || hdiutil detach -quiet "$DISK" -force || true
}
trap cleanup EXIT

echo "==> Installing from $(basename "$DMG")"
MOUNT="$WORK/dmg"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$MOUNT" "$DMG"
[[ -L "$MOUNT/Applications" ]] || { echo "error: the dmg has no Applications shortcut" >&2; exit 1; }
rm -rf "$APP"
cp -R "$MOUNT/DriveSalvage.app" /Applications/
hdiutil detach -quiet "$MOUNT"
codesign --verify --deep --strict "$APP"
for bin in DriveSalvage drivesalvage-cli; do
  lipo "$APP/Contents/MacOS/$bin" -verify_arch arm64 x86_64
done
[[ -s "$APP/Contents/Resources/THIRD-PARTY-NOTICES.txt" ]] || { echo "error: the licence notices are missing" >&2; exit 1; }
"$CLI" --version

echo "==> Creating a FAT32 test disk with known files, one of them deleted"
hdiutil create -quiet -size 96m -fs "MS-DOS FAT32" -volname SMOKE -layout MBRSPUD "$WORK/test.dmg"
VOLUME="$WORK/volume"
hdiutil attach -quiet -nobrowse -mountpoint "$VOLUME" "$WORK/test.dmg"
mkdir -p "$VOLUME/Holiday photos/2026"
head -c 1200 /dev/urandom > "$VOLUME/notes.txt"
head -c 700000 /dev/urandom > "$VOLUME/Holiday photos/beach.bin"
head -c 3000000 /dev/urandom > "$VOLUME/Holiday photos/2026/a long file name.bin"
head -c 250000 /dev/urandom > "$VOLUME/deleted report.bin"
find "$VOLUME" -type f \( -name '*.txt' -o -name '*.bin' \) ! -name '._*' -exec shasum -a 256 {} + |
  cut -d' ' -f1 > "$WORK/expected.txt"
sync
rm "$VOLUME/deleted report.bin"
hdiutil detach -quiet "$VOLUME"
hdiutil convert -quiet "$WORK/test.dmg" -format UDTO -o "$WORK/test"
IMAGE="$WORK/test.img"
mv "$WORK/test.cdr" "$IMAGE"
BEFORE="$(shasum -a 256 "$IMAGE")"

check_recovered() {
  local got missing=0
  got="$(find "$1" -type f -exec shasum -a 256 {} + | cut -d' ' -f1)"
  while read -r hash; do
    grep -q "$hash" <<< "$got" || missing=$((missing + 1))
  done < "$WORK/expected.txt"
  if [[ $missing -ne 0 || ! -s "$WORK/expected.txt" ]]; then
    echo "error: $missing expected files did not come back byte for byte in $1" >&2
    exit 1
  fi
  echo "    all $(wc -l < "$WORK/expected.txt" | tr -d ' ') expected files came back byte for byte"
}

echo "==> Recovering from the image"
mkdir "$WORK/recovered"
# 2 means "recovered, but look at some files", which is allowed for the deleted one.
"$CLI" recover "$IMAGE" "$WORK/recovered" --all --deleted || [[ $? -eq 2 ]]
check_recovered "$WORK/recovered"

echo "==> Reading the disk through macOS's raw device path"
DISK="$(hdiutil attach -nomount -readonly -imagekey diskimage-class=CRawDiskImage "$IMAGE" | head -n1 | awk '{print $1}')"
TEST_BIN="$(cargo test --release -p salvage-device --test raw_disk --no-run --message-format=json |
  sed -n 's/.*"executable":"\([^"]*raw_disk[^"]*\)".*/\1/p' | tail -n1)"
sudo DRIVESALVAGE_TEST_DISK="$DISK" DRIVESALVAGE_TEST_IMAGE="$IMAGE" "$TEST_BIN" --ignored
hdiutil detach -quiet "$DISK"
DISK=""

echo "==> Opening the image in the app"
rm -f ~/Library/Logs/DriveSalvage/*.log
open -a "$APP" --args "$IMAGE"
for _ in $(seq 30); do
  pgrep -x DriveSalvage > /dev/null && break
  sleep 1
done
sleep 8
pgrep -x DriveSalvage > /dev/null || { echo "error: the app is not running" >&2; exit 1; }
screencapture -x "$WORK/app.png" || echo "warning: no screenshot" >&2
if grep -E "ERROR|panic" ~/Library/Logs/DriveSalvage/*.log; then
  echo "error: the app logged errors" >&2
  exit 1
fi
osascript -e 'quit app "DriveSalvage"' || pkill -x DriveSalvage

[[ "$(shasum -a 256 "$IMAGE")" == "$BEFORE" ]] || { echo "error: THE SOURCE IMAGE WAS CHANGED" >&2; exit 1; }
echo "    the source image is unchanged"
echo "PASSED. Files: $WORK"
