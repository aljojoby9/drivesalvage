#!/bin/bash
# Regenerates the NTFS test images and manifests used by tests/images.rs.
#
#   wsl -d Ubuntu -u root -- bash "/mnt/c/.../crates/salvage-ntfs/tests/make_ntfs_fixtures.sh" [OUT_DIR]
#
# Needs: ntfs-3g (mkfs.ntfs, ntfs-3g), attr (setfattr), python3. OUT_DIR defaults to
# <repo>/target/w-ntfs/scratch. Images are built in /tmp for speed and copied out.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="${1:-$HERE/../../../target/w-ntfs/scratch}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
WORK="$(mktemp -d /tmp/ntfs-fixtures.XXXXXX)"
MNT="$WORK/mnt"
mkdir -p "$MNT"
trap 'mountpoint -q "$MNT" && umount "$MNT"; rm -rf "$WORK"' EXIT

build() { # name size_mb cluster kind [mount opts] [extra]
    local name="$1" size="$2" cluster="$3" kind="$4" opts="${5:-}" extra="${6:-}"
    local img="$WORK/$name.img"
    echo "== $name ($size MiB, cluster $cluster, $kind)"
    truncate -s "${size}M" "$img"
    mkfs.ntfs -F -Q -s 512 -c "$cluster" -L "$name" "$img" >/dev/null 2>&1
    ntfs-3g ${opts:+-o "$opts"} "$img" "$MNT"
    python3 "$HERE/fixtures_gen.py" populate "$kind" "$MNT" "$WORK/$name.json" $extra
    umount "$MNT"
    python3 "$HERE/fixtures_gen.py" mark-deleted "$img"
    cp "$img" "$OUT/$name.img"
    cp "$WORK/$name.json" "$OUT/$name.json"
}

build basic 96 4096 basic
build c512 64 512 small
build c64k 96 65536 basic
build compressed 64 4096 compressed compression
build many 160 4096 many "" 8000
ls -l "$OUT"
