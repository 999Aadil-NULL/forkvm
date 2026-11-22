#!/usr/bin/env bash
# Build the Tier A task image (MILESTONES M7, HANDOFF "M7 plan" step 2).
#
#   bash scripts/build_task_image.sh [name]      # default name: tierA
#
# Reflinks images/base/{rootfs.ext4,vmlinux} to images/<name>/, then writes
# one tarball of the pinned repo clones (scripts/make_tasks.py REPOS) to
# /opt/forkvm/tierA.tar inside the rootfs with debugfs (no sudo, no mount).
# Each task node unpacks it into /work at prepare time (python -m agent.tasks
# prepare). Clones live in $FORKVM_DATA/cache/repos/<repo>; missing ones are
# cloned (network needed only here). Do not run while a VM uses the image.
set -euo pipefail

NAME="${1:-tierA}"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
DATA="${FORKVM_DATA:-$HOME/forkvm-data}"
BASE="$DATA/images/base"
OUT="$DATA/images/$NAME"
CACHE="$DATA/cache/repos"
[ -f "$BASE/rootfs.ext4" ] || { echo "missing $BASE/rootfs.ext4; run scripts/build_image.sh base"; exit 1; }

mkdir -p "$CACHE"
# name url tag commit, from make_tasks.py (single source of truth).
mapfile -t REPOS < <(cd "$REPO" && python3 -c '
import importlib.util, sys
spec = importlib.util.spec_from_file_location("mt", "scripts/make_tasks.py")
m = importlib.util.module_from_spec(spec); sys.modules["mt"] = m; spec.loader.exec_module(m)
for r in m.REPOS.values(): print(r.name, r.url, r.tag, r.commit)')

for line in "${REPOS[@]}"; do
  read -r name url tag commit <<<"$line"
  if [ ! -d "$CACHE/$name" ]; then
    git clone -q --depth 1 --branch "$tag" "$url" "$CACHE/$name"
  fi
  head="$(git -C "$CACHE/$name" rev-parse HEAD)"
  [ "$head" = "$commit" ] || { echo "$CACHE/$name is at $head, expected $commit ($tag)"; exit 1; }
  [ -z "$(git -C "$CACHE/$name" status --porcelain --untracked-files=no)" ] || { echo "$CACHE/$name has local changes"; exit 1; }
done

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
names=()
for line in "${REPOS[@]}"; do read -r name _ <<<"$line"; names+=("$name"); done
tar -C "$CACHE" --exclude=__pycache__ --exclude=.pytest_cache --owner=0 --group=0 --sort=name \
    --mtime=@0 -cf "$tmp/tierA.tar" "${names[@]}"

mkdir -p "$OUT"
rm -f "$OUT/rootfs.ext4"
cp --reflink=always "$BASE/rootfs.ext4" "$OUT/rootfs.ext4"
cp --reflink=always "$BASE/vmlinux" "$OUT/vmlinux"
debugfs -w "$OUT/rootfs.ext4" >/dev/null 2>&1 <<DBG
mkdir /opt
sif /opt uid 0
sif /opt gid 0
sif /opt mode 040755
mkdir /opt/forkvm
sif /opt/forkvm uid 0
sif /opt/forkvm gid 0
sif /opt/forkvm mode 040755
write $tmp/tierA.tar /opt/forkvm/tierA.tar
sif /opt/forkvm/tierA.tar uid 0
sif /opt/forkvm/tierA.tar gid 0
sif /opt/forkvm/tierA.tar mode 0100644
DBG
e2fsck -fn "$OUT/rootfs.ext4" >/dev/null
size_in="$(debugfs -R "stat /opt/forkvm/tierA.tar" "$OUT/rootfs.ext4" 2>/dev/null | sed -n 's/.*Size: \([0-9]*\).*/\1/p' | head -1)"
[ "$size_in" = "$(stat -c %s "$tmp/tierA.tar")" ] || { echo "tarball missing or wrong size in rootfs ($size_in)"; exit 1; }
sha="$(sha256sum "$tmp/tierA.tar" | cut -d' ' -f1)"
python3 - "$OUT/manifest.json" "$BASE/manifest.json" "$sha" "${REPOS[@]}" <<'PY'
import json, sys, datetime
out, base, sha, *repos = sys.argv[1:]
m = {"name": out.split("/")[-2], "built_at": datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
     "from_image": "base", "base_manifest": json.load(open(base)), "tarball": "/opt/forkvm/tierA.tar",
     "tarball_sha256": sha,
     "repos": [dict(zip(["name", "url", "tag", "commit"], r.split())) for r in repos]}
json.dump(m, open(out, "w"), indent=2)
PY
echo "built $OUT ($(stat -c %s "$tmp/tierA.tar") byte tarball, sha256 $sha)"
