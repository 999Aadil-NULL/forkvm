#!/usr/bin/env bash
# Run a python/agent module from the repo root with the right import path.
#   scripts/agent.sh rollout --task mi-chunked-strict --n 1 --budget 100000
#   scripts/agent.sh calib run --round round3
# python/forkvm_sdk must come first on PYTHONPATH: otherwise `forkvm_sdk` resolves to
# that project folder as a namespace package and shadows the installed SDK.
# Relative paths in arguments are relative to the repo root.
# LLM settings: source scripts/llm_env.sh first (checked below for modules that need them).
set -euo pipefail
cd "$(dirname "$0")/.."
mod="$1"
shift
# Modules that call the LLM fail loudly here if the endpoint is not configured
# (source scripts/llm_env.sh first; run_all_experiments.sh does it for you).
needs_llm=0
case "$mod" in
  rollout | tree_search | llm) needs_llm=1 ;;
  rq3) [[ " $* " == *" --dry-run "* ]] || needs_llm=1 ;;
  calib) [ "${1:-}" = run ] && needs_llm=1 ;;
esac
if [ "$needs_llm" = 1 ]; then
  # FORKVM_LLM_PROVIDER (configs/llm.toml; key checked in llm.from_env), or an
  # explicit FORKVM_LLM_BASE_URL + FORKVM_LLM_MODEL (Ollama without a provider, mock).
  if [ -z "${FORKVM_LLM_PROVIDER:-}" ] && { [ -z "${FORKVM_LLM_BASE_URL:-}" ] || [ -z "${FORKVM_LLM_MODEL:-}" ]; }; then
    echo "agent.sh $mod: no LLM configured (FORKVM_LLM_PROVIDER unset). Run: source scripts/llm_env.sh" >&2
    exit 2
  fi
fi
PYTHONPATH="python/forkvm_sdk:python${PYTHONPATH:+:$PYTHONPATH}" exec .venv/bin/python -m "agent.$mod" "$@"
