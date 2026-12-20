#!/usr/bin/env bash
# Smoke mode: the whole RQ3 pipeline on tiny grids, to catch plumbing errors before the
# real experiments. Checks the pipeline, not the agent; no smoke number is a result.
#
#   scripts/smoke.sh               # stages 1-3 (stage 3 only if an orchestrator answers)
#   scripts/smoke.sh --real-llm    # + stage 4: 1 task x 1 rollout against the configured provider (ADR-014)
#
# 1. unit tests (no VM, no LLM)
# 2. fake backend + mock LLM: configs/rq3-smoke-fake.toml (toy tasks, in-memory envs)
#    -> results/smoke-fake/rq3/
# 3. microVMs + mock LLM: configs/rq3-smoke.toml (2 real tasks, 1 seed) -> results/smoke/rq3/
# 4. real LLM: agent.rollout IR-1 on mi-chunked-strict, B=30000, 10 steps -> results/smoke/real-llm/
# Each stage starts from an empty output directory. Exit status is non-zero if a stage that
# ran failed; skipped stages are reported as SKIPPED.
set -uo pipefail
cd "$(dirname "$0")/.."
URL="${FORKVM_URL:-http://127.0.0.1:7878}"
REAL_LLM=0
[ "${1:-}" = "--real-llm" ] && REAL_LLM=1
status=0
step() { echo; echo "=== $*"; }
mark() { if [ "$1" = 0 ]; then echo "--- $2: OK"; else echo "--- $2: FAILED (exit $1)"; status=1; fi; }

step "1/4 unit tests"
.venv/bin/pytest -q -p no:warnings python/agent/tests python/forkvm_sdk/tests
mark $? "unit tests"

step "2/4 fake backend + mock LLM"
rm -rf results/smoke-fake
FORKVM_LLM_BASE_URL=mock:// FORKVM_LLM_MODEL=mock scripts/agent.sh rq3 --config configs/rq3-smoke-fake.toml
mark $? "fake backend"

step "3/4 microVMs + mock LLM"
if curl -sf -m 5 "$URL/stats" > /dev/null; then
  rm -rf results/smoke/rq3
  FORKVM_LLM_BASE_URL=mock:// FORKVM_LLM_MODEL=mock scripts/agent.sh rq3 --config configs/rq3-smoke.toml --url "$URL"
  mark $? "microVMs + mock LLM"
else
  echo "--- SKIPPED: no orchestrator at $URL (start one: RUNBOOK.md, step 2)"
fi

step "4/4 real LLM, 1 task x 1 rollout"
if [ "$REAL_LLM" = 1 ]; then
  if ! curl -sf -m 5 "$URL/stats" > /dev/null; then
    echo "--- SKIPPED: no orchestrator at $URL"
  elif ! (source scripts/llm_env.sh && scripts/agent.sh llm > /dev/null); then
    echo "--- SKIPPED: LLM probe failed (source scripts/llm_env.sh; .env keys, or Ollama for provider ollama)"
  else
    rm -rf results/smoke/real-llm
    # shellcheck source=llm_env.sh
    source scripts/llm_env.sh
    scripts/agent.sh rollout --task mi-chunked-strict --n 1 --budget 30000 --steps 10 --tmax-s 600 \
      --out results/smoke/real-llm --url "$URL"
    mark $? "real LLM rollout"
  fi
else
  echo "--- SKIPPED: pass --real-llm to run it"
fi
echo
[ "$status" = 0 ] && echo "SMOKE OK" || echo "SMOKE FAILED"
exit "$status"
