#!/usr/bin/env bash
# Run a python/agent module from the repo root with the right import path.
#   scripts/agent.sh rollout --task mi-chunked-strict --n 1 --budget 100000
#   scripts/agent.sh calib run --round round3
# python/forkvm_sdk must come first on PYTHONPATH: otherwise `forkvm_sdk` resolves to
# that project folder as a namespace package and shadows the installed SDK.
# Relative paths in arguments are relative to the repo root.
set -euo pipefail
cd "$(dirname "$0")/.."
mod="$1"
shift
PYTHONPATH="python/forkvm_sdk:python${PYTHONPATH:+:$PYTHONPATH}" exec .venv/bin/python -m "agent.$mod" "$@"
