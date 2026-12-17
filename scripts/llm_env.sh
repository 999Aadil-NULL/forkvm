# LLM endpoint settings for every RQ3/calibration run (RUNBOOK step 1; HANDOFF L1-L4).
# Source it, do not execute it:   source scripts/llm_env.sh
# Values already set in the environment win (e.g. the mock endpoint in smoke.sh).
# Calibration and RQ3 must use these exact values: never change the model between them.
: "${FORKVM_LLM_BASE_URL:=http://localhost:11434/v1}"
: "${FORKVM_LLM_MODEL:=qwen2.5-coder:7b}"
: "${FORKVM_LLM_API_KEY:=ollama}"
export FORKVM_LLM_BASE_URL FORKVM_LLM_MODEL FORKVM_LLM_API_KEY
