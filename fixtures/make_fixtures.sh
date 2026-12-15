#!/usr/bin/env bash
# Regenerates the whole fixture corpus into fixtures/out/.
# Run inside WSL/Linux as root (needs loop mounts and ntfs-3g):
#   wsl -d Ubuntu -u root -- bash fixtures/make_fixtures.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="${DRIVESALVAGE_FIXTURE_WORK:-/root/dsfix}"
out="$here/out"

export DEBIAN_FRONTEND=noninteractive
need=(dosfstools exfatprogs mtools fdisk gdisk ntfs-3g python3-pil ffmpeg p7zip-full)
if ! dpkg -s "${need[@]}" >/dev/null 2>&1; then
    apt-get update -qq
    apt-get install -y -qq "${need[@]}" >/dev/null
fi

mkdir -p "$work"
python3 "$here/build_images.py" "$work"
python3 "$here/corrupt.py" "$work/images"
python3 "$here/carve_corpus.py" "$work/images" "$work/cache"

rm -rf "$out"
mkdir -p "$out"
cp "$work"/images/*.img "$work"/images/*.manifest.json "$out/"
echo "[fixtures] wrote $(ls "$out"/*.img | wc -l) images to $out"
