#!/usr/bin/env bash
# Build a guest image into $FORKVM_DATA/images/<name>/{vmlinux, rootfs.ext4}
# following docs/getting-started.md at Firecracker v1.18.0, plus:
#   python3-pip, python3-pytest, git, and forkvm-agent as a systemd service.
#
# Run as your normal user; the script calls sudo for unsquashfs (to keep file
# ownership), the chroot package install, and mkfs.ext4 -d.
#   bash scripts/build_image.sh base
#
# The CI artifact set is pinned (FORKVM_CI_PREFIX) instead of "latest" so that
# rebuilding gives the same kernel and base rootfs. The guest kernel is the
# 6.1 series (ARCHITECTURE §12), selected explicitly.
set -euo pipefail

NAME="${1:?usage: build_image.sh <name>}"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
DATA="${FORKVM_DATA:-$HOME/forkvm-data}"
S3="https://s3.amazonaws.com/spec.ccfc.min"
CI_PREFIX="${FORKVM_CI_PREFIX:-firecracker-ci/20261111-778a26c0594c-0/}"
KERNEL_SERIES="6.1"
UBUNTU="24.04"
ROOTFS_SIZE="${FORKVM_ROOTFS_SIZE:-2G}"
PACKAGES="python3-pip python3-pytest python3-venv git procps"
ARCH="$(uname -m)"

if ! mountpoint -q "$DATA" && [ "${FORKVM_ALLOW_UNMOUNTED:-0}" != 1 ]; then
  echo "$DATA is not mounted; run scripts/setup_storage.sh first"; exit 1
fi

OUT="$DATA/images/$NAME"
CACHE="$DATA/cache/${CI_PREFIX%/}"
WORK="$DATA/cache/build-$NAME"
mkdir -p "$OUT" "$CACHE"

# --- 1. fetch kernel + rootfs (cached) ---------------------------------------
list() { curl -fsSL "$S3?list-type=2&prefix=${CI_PREFIX}${ARCH}/$1" | grep -oP "(?<=<Key>)[^<]+(?=</Key>)"; }
kernel_key="$(list "vmlinux-$KERNEL_SERIES." | grep -E "/vmlinux-$KERNEL_SERIES\.[0-9]{1,3}$" | sort -V | tail -1)"
ubuntu_key="${CI_PREFIX}${ARCH}/ubuntu-$UBUNTU.squashfs"
[ -n "$kernel_key" ] || { echo "no vmlinux-$KERNEL_SERIES.x under $CI_PREFIX"; exit 1; }
fetch() {
  local key="$1" dst="$CACHE/$(basename "$1")"
  if [ ! -s "$dst" ]; then
    echo "downloading $key"
    curl -fsSL -o "$dst.part" "$S3/$key" && mv "$dst.part" "$dst"
  fi
  echo "$dst"
}
kernel="$(fetch "$kernel_key" | tail -1)"
squash="$(fetch "$ubuntu_key" | tail -1)"

# --- 2. guest agent ---------------------------------------------------------
(cd "$REPO" && cargo build -q -p forkvm-agent --release --target x86_64-unknown-linux-musl)
agent_src="$REPO/target/x86_64-unknown-linux-musl/release/forkvm-agent"
agent="$CACHE/forkvm-agent.stripped"
strip -o "$agent" "$agent_src"

# --- 3. root filesystem (sudo) -----------------------------------------------
cleanup() {
  for m in dev/pts dev sys proc; do
    mountpoint -q "$WORK/root/$m" 2>/dev/null && sudo umount -l "$WORK/root/$m"
  done
  sudo rm -rf "$WORK"
}
trap cleanup EXIT
cleanup
mkdir -p "$WORK"
sudo unsquashfs -q -d "$WORK/root" "$squash"
R="$WORK/root"
# The CI rootfs ships /tmp and /var/tmp as 0755; apt's gpgv step runs as the
# unprivileged _apt user and needs to write there. Restore the standard mode.
sudo install -d -m 1777 "$R/tmp" "$R/var/tmp"
# The CI rootfs also ships without a dpkg database (/var/lib/dpkg is empty)
# and without apt's cache dirs. Recreate the skeleton; apt then (re)installs
# the dependency closure of $PACKAGES over the existing files, and keeps the
# image's existing config files (--force-confold) instead of prompting.
sudo mkdir -p "$R/var/lib/dpkg/"{info,updates,triggers,alternatives} \
  "$R/var/cache/apt/archives/partial" "$R/var/lib/apt/lists/partial" "$R/var/log/apt"
sudo touch "$R/var/lib/dpkg/status" "$R/var/lib/dpkg/available"

# Package install in a chroot. Services must not start (policy-rc.d).
sudo mount -t proc proc "$R/proc"
sudo mount -t sysfs sys "$R/sys"
sudo mount --bind /dev "$R/dev"
sudo mount --bind /dev/pts "$R/dev/pts"
sudo mv "$R/etc/resolv.conf" "$R/etc/resolv.conf.forkvm-orig" 2>/dev/null || true
sudo cp -L /etc/resolv.conf "$R/etc/resolv.conf"
printf '#!/bin/sh\nexit 101\n' | sudo tee "$R/usr/sbin/policy-rc.d" >/dev/null
sudo chmod 755 "$R/usr/sbin/policy-rc.d"
sudo chroot "$R" /usr/bin/env DEBIAN_FRONTEND=noninteractive sh -c \
  "apt-get update -q && apt-get install -y -q --no-install-recommends \
     -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold $PACKAGES \
   && apt-get clean && rm -rf /var/lib/apt/lists/*" </dev/null
sudo rm -f "$R/usr/sbin/policy-rc.d" "$R/etc/resolv.conf"
sudo mv "$R/etc/resolv.conf.forkvm-orig" "$R/etc/resolv.conf" 2>/dev/null || true
for m in dev/pts dev sys proc; do sudo umount "$R/$m"; done

# forkvm-agent + systemd unit (ARCHITECTURE §7, MILESTONES M0 task 3)
sudo install -m 0755 -o root -g root "$agent" "$R/usr/local/bin/forkvm-agent"
sudo tee "$R/etc/systemd/system/forkvm-agent.service" >/dev/null <<'UNIT'
[Unit]
Description=ForkVM guest agent (vsock port 5252)
After=basic.target

[Service]
ExecStart=/usr/local/bin/forkvm-agent
Restart=always
RestartSec=100ms

[Install]
WantedBy=multi-user.target
UNIT
sudo mkdir -p "$R/etc/systemd/system/multi-user.target.wants"
sudo ln -sf /etc/systemd/system/forkvm-agent.service "$R/etc/systemd/system/multi-user.target.wants/forkvm-agent.service"

# --- 4. ext4 image + kernel --------------------------------------------------
tmp_img="$OUT/rootfs.ext4.tmp"
rm -f "$tmp_img"
truncate -s "$ROOTFS_SIZE" "$tmp_img"
sudo mkfs.ext4 -q -F -d "$R" "$tmp_img"
sudo chown "$(id -u):$(id -g)" "$tmp_img"
e2fsck -fn "$tmp_img" >/dev/null
mv "$tmp_img" "$OUT/rootfs.ext4"
cp "$kernel" "$OUT/vmlinux"

cat > "$OUT/manifest.json" <<JSON
{
  "name": "$NAME",
  "built_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "ci_prefix": "$CI_PREFIX",
  "kernel_key": "$kernel_key",
  "kernel_sha256": "$(sha256sum "$OUT/vmlinux" | cut -d' ' -f1)",
  "rootfs_key": "$ubuntu_key",
  "rootfs_squashfs_sha256": "$(sha256sum "$squash" | cut -d' ' -f1)",
  "packages": "$PACKAGES",
  "agent_commit": "$(cd "$REPO" && git rev-parse --short HEAD)$(cd "$REPO" && git diff --quiet HEAD -- crates || echo -dirty)"
}
JSON
echo "built $OUT:"
ls -la "$OUT"
