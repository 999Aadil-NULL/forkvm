#!/usr/bin/env bash
# Create and mount the ForkVM data filesystem (D7): a sparse 40 GiB loop file
# formatted btrfs (fallback: XFS with reflink=1), mounted at $FORKVM_DATA
# (default ~/forkvm-data) and owned by the current user.
#
# Run as your normal user; the script calls sudo for modprobe/mount/chown.
# Idempotent. The mount does not survive `wsl --shutdown`: re-run after each
# WSL restart (it only re-mounts an existing image).
#   bash scripts/setup_storage.sh
set -euo pipefail

DATA="${FORKVM_DATA:-$HOME/forkvm-data}"
IMG="${FORKVM_DATA_IMG:-$HOME/forkvm-data.img}"
SIZE="${FORKVM_DATA_SIZE:-40G}"
USER_NAME="$(id -un)"
GROUP_NAME="$(id -gn)"

case "$DATA$IMG" in
  /mnt/[a-z]/*) echo "refusing to place data under /mnt/<drive> (Windows filesystem)"; exit 1 ;;
esac

make_dirs() {
  mkdir -p "$DATA"/{images,layers,nodes,envs,cache}
}

if mountpoint -q "$DATA"; then
  echo "$DATA already mounted ($(stat -f -c %T "$DATA"))"
  make_dirs
  exit 0
fi

mkdir -p "$DATA"
if [ -n "$(ls -A "$DATA" 2>/dev/null)" ]; then
  echo "$DATA exists, is not a mount point, and is not empty; refusing to mount over it"
  exit 1
fi

try_mount() {
  sudo mount -o loop,noatime "$IMG" "$DATA"
}

if [ ! -e "$IMG" ]; then
  echo "creating sparse $SIZE image $IMG"
  truncate -s "$SIZE" "$IMG"
  fs=btrfs
  sudo modprobe btrfs 2>/dev/null || true
  # 4 KiB sectors are required by layer ingest invariant I1.
  if mkfs.btrfs -q -s 4096 -L forkvm "$IMG" && try_mount; then
    :
  else
    echo "btrfs unavailable; falling back to XFS with reflink=1 (record this in HANDOFF.md)"
    fs=xfs
    mkfs.xfs -q -f -b size=4096 -m reflink=1 -L forkvm "$IMG"
    try_mount
  fi
else
  sudo modprobe btrfs 2>/dev/null || true
  try_mount
  fs="$(stat -f -c %T "$DATA")"
fi

sudo chown "$USER_NAME:$GROUP_NAME" "$DATA"
make_dirs
echo "mounted $IMG at $DATA (fs: $(stat -f -c %T "$DATA"), block size: $(stat -f -c %S "$DATA"), created as: $fs)"
