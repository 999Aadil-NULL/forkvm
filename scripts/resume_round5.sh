#!/usr/bin/env bash
# Start or resume round 5 with harness v2.2 (ADR-016 amendment 2) after a WSL restart.
# Finished cells are skipped. Needs the data fs: bash scripts/setup_storage.sh (sudo).
# Ollama runs with the 32k context here: every cell of this round must see the same
# server; ADR-017's 8k applies only after it.
#   bash scripts/resume_round5.sh          # progress: tail -f ~/forkvm-exp-calibration.log
set -euo pipefail
cd "$(dirname "$0")/.."
mountpoint -q "${FORKVM_DATA:-$HOME/forkvm-data}" || { echo "data fs not mounted: bash scripts/setup_storage.sh"; exit 1; }
[ "$(git diff --name-only harness-v2.2 -- python tasks | wc -l)" = 0 ] || { echo "python/ or tasks/ differ from tag harness-v2.2"; exit 1; }
if pgrep -f "agent.calib run" > /dev/null; then echo "a calibration round is already running"; exit 1; fi

if ! pgrep -f "ollama serve" > /dev/null; then
  OLLAMA_CONTEXT_LENGTH=32768 OLLAMA_NUM_PARALLEL=1 OLLAMA_KEEP_ALIVE=30m \
    nohup ~/.local/ollama/bin/ollama serve > ~/forkvm-ollama.log 2>&1 &
fi
for _ in $(seq 60); do curl -sf -m 2 localhost:11434/v1/models > /dev/null && break; sleep 1; done
curl -sf -m 300 localhost:11434/api/generate \
  -d '{"model":"qwen2.5-coder:7b","prompt":"ok","stream":false,"options":{"num_predict":1}}' > /dev/null
ps="$(curl -sf localhost:11434/api/ps)"
echo "ollama: $(grep -oE '"(size|size_vram|context_length)":[0-9]+' <<< "$ps" | tr '\n' ' ')"
grep -q '"context_length":32768' <<< "$ps" || { echo "Ollama context is not 32768; stop it and rerun"; exit 1; }

# shellcheck disable=SC2016
nohup bash -c 'for b in 100000 200000; do for sd in 0 1; do
  CALIB_ROUND=r5v22-b$((b/1000))k-s$sd CALIB_N="1 4" CALIB_BUDGET=$b CALIB_SEED=$sd \
    scripts/run_all_experiments.sh env calibration
done; done; echo ROUND5V22_CHAIN_DONE >> ~/forkvm-experiments.status' > /dev/null 2>&1 &
echo "round 5 (v2.2) running; status: ~/forkvm-experiments.status, log: ~/forkvm-exp-calibration.log"
