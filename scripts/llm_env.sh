# LLM provider for every calibration/RQ3 run (ADR-014). Source it, do not execute it:
#   source scripts/llm_env.sh                          # provider ollama (default, ADR-015)
#   FORKVM_LLM_PROVIDER=gemini source scripts/llm_env.sh
# The provider names a section of configs/llm.toml (base URL, pinned model, key variable).
# API keys: read from the local, git-ignored .env (GROQ_API_KEY=..., GEMINI_API_KEY=...).
# Only those two names are taken from .env; the file is parsed, never executed, and
# values are never printed. Keys already in the environment win.
# Calibration and RQ3 must use one provider and model: never change it between them.
# Smoke mode sets FORKVM_LLM_BASE_URL=mock:// itself; Ollama: FORKVM_LLM_PROVIDER=ollama.
_forkvm_env="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/.env"
if [ -f "$_forkvm_env" ]; then
  while IFS='=' read -r _k _v || [ -n "$_k" ]; do
    _k="${_k%$'\r'}"; _v="${_v%$'\r'}"
    _v="${_v#\"}"; _v="${_v%\"}"; _v="${_v#\'}"; _v="${_v%\'}"
    case "$_k" in
      GROQ_API_KEY | GEMINI_API_KEY)
        if [ -n "$_v" ] && [ -z "${!_k:-}" ]; then export "$_k=$_v"; fi ;;
    esac
  done < "$_forkvm_env"
fi
unset _forkvm_env _k _v
: "${FORKVM_LLM_PROVIDER:=ollama}"   # ADR-015 (2): qwen2.5-coder:7b; groq on hold (ADR-014 fit check)
export FORKVM_LLM_PROVIDER
