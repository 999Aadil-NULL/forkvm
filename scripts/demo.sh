#!/usr/bin/env bash
# ForkVM demo (≈ 5 s once built): start a VM, start a live process, fork 4 ways, let each child diverge.
# Starts its own orchestrator on 127.0.0.1:7879 with a separate data dir (~/forkvm-data/demo, images
# linked from ~/forkvm-data/images), runs scripts/demo.py, then stops that orchestrator.
#   bash scripts/demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."
DATA="${FORKVM_DEMO_DATA:-$HOME/forkvm-data/demo}"
PORT="${FORKVM_DEMO_PORT:-7879}"
mkdir -p "$DATA"
[ -e "$DATA/images" ] || ln -s "$HOME/forkvm-data/images" "$DATA/images"
cargo build --release -q -p forkvm-orch
rm -f "$DATA/orch.pid"
# sg does not forward signals, so stop the orchestrator by its own pid (SIGTERM = clean shutdown).
sg kvm -c "target/release/forkvm-orch --data '$DATA' --listen 127.0.0.1:$PORT --max-live-envs 8 & echo \$! > '$DATA/orch.pid'; wait" \
  > "$DATA/orch.log" 2>&1 &
SG=$!
stop() {
  [ -s "$DATA/orch.pid" ] && kill "$(cat "$DATA/orch.pid")" 2>/dev/null || true
  wait "$SG" 2>/dev/null || true
  rm -f "$DATA/orch.pid"
}
trap stop EXIT
for _ in $(seq 100); do
  curl -fs "http://127.0.0.1:$PORT/stats" > /dev/null 2>&1 && break
  kill -0 "$SG" 2>/dev/null || { echo "orchestrator exited:"; cat "$DATA/orch.log"; exit 1; }
  sleep 0.1
done
PY=python3; [ -x .venv/bin/python ] && PY=.venv/bin/python
FORKVM_URL="http://127.0.0.1:$PORT" PYTHONPATH=python/forkvm_sdk "$PY" scripts/demo.py
