#!/usr/bin/env bash
# Run the remaining experiments unattended, in order, with a status file (RUNBOOK.md).
#
#   scripts/run_all_experiments.sh                      # all stages: env selfcheck calibration rq3 analyze
#   scripts/run_all_experiments.sh calibration          # one or more named stages
#   CALIBRATION_ACCEPTED=1 scripts/run_all_experiments.sh rq3 analyze
#
# Stages
#   env          check_env.sh, data fs mounted, LLM endpoint answers, release build, orchestrator up
#                (started here with --prewarm tierA --max-live-envs 8 if none answers; stopped at the end)
#   selfcheck    scripts/agent.sh grade --selfcheck          (every task: buggy fails, reference passes)
#   calibration  scripts/agent.sh calib run --round $CALIB_ROUND (IR-N for N in $CALIB_N,
#                budget $CALIB_BUDGET if set, seed $CALIB_SEED) + summary .md
#   rq3          scripts/agent.sh rq3 --config $RQ3_CONFIG   (only with CALIBRATION_ACCEPTED=1)
#   analyze      scripts/agent.sh analyze results/<platform>/rq3
#
# LLM provider: scripts/llm_env.sh (sourced; FORKVM_LLM_PROVIDER + keys from .env, ADR-014).
# Status: $FORKVM_STATUS (default ~/forkvm-experiments.status), one line per event:
#   "<UTC time> <stage> start|ok|FAILED|SKIPPED ...", then "ALL_DONE".
# Logs: $FORKVM_LOGDIR/forkvm-exp-<stage>.log (default ~). Every stage is resumable: rerun the
# same command after a failure. env or selfcheck failing stops the chain; later stages continue.
# Keep the host awake (a sleep aborted an M6 chain) and run one chain at a time.
set -uo pipefail
cd "$(dirname "$0")/.."

STATUS="${FORKVM_STATUS:-$HOME/forkvm-experiments.status}"
LOGDIR="${FORKVM_LOGDIR:-$HOME}"
URL="${FORKVM_URL:-http://127.0.0.1:7878}"
DATA="${FORKVM_DATA:-$HOME/forkvm-data}"
export FORKVM_URL="$URL"
# shellcheck source=llm_env.sh
source scripts/llm_env.sh || { echo "scripts/llm_env.sh missing: cannot set the LLM endpoint" >&2; exit 2; }
CALIB_ROUND="${CALIB_ROUND:-round2}"
CALIB_N="${CALIB_N:-1 4}"
CALIB_BUDGET="${CALIB_BUDGET:-}"            # tokens per task; empty = calib default (B_cal 100k)
CALIB_SEED="${CALIB_SEED:-0}"               # calibration seed (ADR-014: seeds 0 and 1, one round each)
RQ3_CONFIG="${RQ3_CONFIG:-configs/rq3.toml}"
MAX_LIVE_ENVS="${MAX_LIVE_ENVS:-8}"
STARTED_ORCH=0

if [ "$#" -gt 0 ]; then STAGES=("$@"); else STAGES=(env selfcheck calibration rq3 analyze); fi
mkdir -p "$LOGDIR" "$(dirname "$STATUS")"

say() { echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) $*" | tee -a "$STATUS"; }

orch_up() { curl -sf -m 5 "$URL/stats" > /dev/null; }

stage_env() {
  bash scripts/check_env.sh || return 1
  mountpoint -q "$DATA" || { echo "$DATA is not mounted: bash scripts/setup_storage.sh"; return 1; }
  scripts/agent.sh llm \
    || { echo "LLM probe failed (provider ${FORKVM_LLM_PROVIDER:-unset}; .env keys? Ollama up?)"; return 1; }
  cargo build --release -p forkvm-orch -p forkvm-bench || return 1
  if orch_up; then
    echo "orchestrator already answering at $URL; using it"
    return 0
  fi
  sg kvm -c "nohup target/release/forkvm-orch --data $DATA --listen ${URL#http://} --prewarm tierA \
    --max-live-envs $MAX_LIVE_ENVS > $LOGDIR/forkvm-orch.log 2>&1 &"
  for _ in $(seq 150); do orch_up && break; sleep 2; done
  orch_up || { echo "orchestrator did not answer within 300 s; see $LOGDIR/forkvm-orch.log"; return 1; }
  STARTED_ORCH=1
}

stage_selfcheck() { scripts/agent.sh grade --selfcheck; }

stage_calibration() {
  local args=() n rc
  for n in $CALIB_N; do args+=(--n "$n"); done
  [ -n "$CALIB_BUDGET" ] && args+=(--budget "$CALIB_BUDGET")
  args+=(--seed "$CALIB_SEED")
  scripts/agent.sh calib run --round "$CALIB_ROUND" "${args[@]}"
  rc=$?
  local dirs=()
  for n in $CALIB_N; do
    [ -d "results/rq3/calibration/$CALIB_ROUND-ir$n" ] && dirs+=("results/rq3/calibration/$CALIB_ROUND-ir$n")
  done
  if [ "${#dirs[@]}" -gt 0 ]; then
    scripts/agent.sh calib "${dirs[@]}" | tee "results/rq3/calibration/$CALIB_ROUND.md"
  fi
  return "$rc"
}

platform() { .venv/bin/python -c "import sys, tomllib; print(tomllib.load(open(sys.argv[1], 'rb'))['platform'])" "$RQ3_CONFIG"; }

stage_rq3() { scripts/agent.sh rq3 --config "$RQ3_CONFIG" --url "$URL"; }

stage_analyze() { scripts/agent.sh analyze "results/$(platform)/rq3"; }

finish() {
  if [ "$STARTED_ORCH" = 1 ]; then
    kill -TERM "$(pidof forkvm-orch)" 2> /dev/null && say "orchestrator stopped"
  fi
  say "ALL_DONE"
}
trap finish EXIT

say "chain start: stages ${STAGES[*]} (round $CALIB_ROUND, config $RQ3_CONFIG)"
for s in "${STAGES[@]}"; do
  case "$s" in
    env | selfcheck | calibration | rq3 | analyze) ;;
    *) say "$s FAILED (unknown stage)"; exit 2 ;;
  esac
  if [ "$s" = rq3 ] && [ "${CALIBRATION_ACCEPTED:-0}" != 1 ]; then
    say "rq3 SKIPPED (review results/rq3/calibration/$CALIB_ROUND.md, then rerun with CALIBRATION_ACCEPTED=1)"
    continue
  fi
  if [ "$s" != env ] && ! orch_up && [ "$s" != analyze ]; then
    say "$s FAILED (no orchestrator at $URL; run the env stage first)"
    exit 1
  fi
  log="$LOGDIR/forkvm-exp-$s.log"
  say "$s start (log $log)"
  if "stage_$s" >> "$log" 2>&1; then
    say "$s ok"
  else
    rc=$?
    say "$s FAILED (exit $rc, see $log)"
    case "$s" in env | selfcheck) exit 1 ;; esac
  fi
done
