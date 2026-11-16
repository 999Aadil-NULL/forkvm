#!/usr/bin/env bash
# Replace /usr/local/bin/forkvm-agent inside an existing image without root,
# using debugfs on the (user-owned) ext4 file. For iterating on the agent
# without re-running build_image.sh. Do not run while a VM uses the image.
#   bash scripts/update_agent.sh base
set -euo pipefail

NAME="${1:?usage: update_agent.sh <name>}"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
DATA="${FORKVM_DATA:-$HOME/forkvm-data}"
IMG="$DATA/images/$NAME/rootfs.ext4"
[ -f "$IMG" ] || { echo "missing $IMG; run scripts/build_image.sh $NAME"; exit 1; }

(cd "$REPO" && cargo build -q -p forkvm-agent --release --target x86_64-unknown-linux-musl)
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
strip -o "$tmp/forkvm-agent" "$REPO/target/x86_64-unknown-linux-musl/release/forkvm-agent"

# debugfs `write` refuses to overwrite, so remove first. Then fix owner/mode
# (debugfs writes the file as the invoking uid with the source mode).
debugfs -w "$IMG" >/dev/null <<EOF
rm /usr/local/bin/forkvm-agent
write $tmp/forkvm-agent /usr/local/bin/forkvm-agent
sif /usr/local/bin/forkvm-agent uid 0
sif /usr/local/bin/forkvm-agent gid 0
sif /usr/local/bin/forkvm-agent mode 0100755
EOF
e2fsck -fn "$IMG" >/dev/null
echo "updated forkvm-agent in $IMG ($(stat -c %s "$tmp/forkvm-agent") bytes)"
