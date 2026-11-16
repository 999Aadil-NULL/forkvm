#!/usr/bin/env bash
# Install the pinned Firecracker release (ARCHITECTURE §12) into ~/.local/bin:
#   firecracker, snapshot-editor
# No sudo needed. Idempotent: does nothing if the right version is installed.
#   bash scripts/get_firecracker.sh
set -euo pipefail

VERSION="v1.18.0"
ARCH="$(uname -m)"
BIN="${FORKVM_BIN:-$HOME/.local/bin}"
URL="https://github.com/firecracker-microvm/firecracker/releases/download/${VERSION}"
TGZ="firecracker-${VERSION}-${ARCH}.tgz"

have="$("$BIN/firecracker" --version 2>/dev/null | head -1 | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1 || true)"
if [ "v$have" = "$VERSION" ] && [ -x "$BIN/snapshot-editor" ]; then
  echo "firecracker $VERSION already installed in $BIN"
  exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"

echo "downloading $TGZ"
curl -fsSL -o "$TGZ" "$URL/$TGZ"
curl -fsSL -o "$TGZ.sha256.txt" "$URL/$TGZ.sha256.txt"
# The checksum file names the tarball; verify it strictly.
sha256sum -c "$TGZ.sha256.txt"

tar -xzf "$TGZ"
rel="release-${VERSION}-${ARCH}"
mkdir -p "$BIN"
install -m 0755 "$rel/firecracker-${VERSION}-${ARCH}" "$BIN/firecracker"
install -m 0755 "$rel/snapshot-editor-${VERSION}-${ARCH}" "$BIN/snapshot-editor"

"$BIN/firecracker" --version | head -1
case ":$PATH:" in
  *":$BIN:"*) ;;
  *) echo "NOTE: $BIN is not on PATH; add: export PATH=\"$BIN:\$PATH\"" ;;
esac
