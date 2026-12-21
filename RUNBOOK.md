# RUNBOOK — running the remaining experiments

Exact commands, in order, for what is left after the code is done: M7 calibration, the M8
microVM acceptance test, smoke checks, RQ3 (M9) and its analysis. All commands are Linux
commands run in WSL2 from `~/forkvm` unless labelled **PowerShell**. State and decisions live in
`HANDOFF.md`; this file only says how to run things.

**Runtimes below are estimates**, not results. Where one comes from a measurement it says which
(calibration rounds 1–2, `results/rq3/calibration/`, 2026-11-22). Nothing in this file may be
quoted as a result (project rule "Numbers are measured").

## 0. Once per WSL restart

```bash
bash scripts/setup_storage.sh              # sudo: re-mounts the btrfs data fs at ~/forkvm-data
bash scripts/check_env.sh                  # must end with 0 FAILED (the WSL memory WARN is expected)
findmnt -no OPTIONS ~/forkvm-data           # must include discard=async (setup_storage.sh)
df -h /mnt/d ~/forkvm-data                  # runners refuse to start a cell below 10 GB free (FORKVM_MIN_FREE_GB)
```

Keep the host awake for every long run (**PowerShell**, as admin, while plugged in):
`powercfg /change standby-timeout-ac 0`. A host sleep aborted an M6 chain (HANDOFF "Overnight runs").

## 1. LLM endpoint (Ollama, local)

HANDOFF L4 records the setup the M7 calibration ran with: `llama-server -c 32768 -np 1` (32k
context, one request slot), weights in VRAM. Since ADR-017 the context is 8192 (KV f16, model and
flash attention unchanged). **Exception: round 5 with v2.2 finishes on 32768; use `scripts/resume_round5.sh`.** Start it with:

```bash
OLLAMA_CONTEXT_LENGTH=8192 OLLAMA_NUM_PARALLEL=1 OLLAMA_KEEP_ALIVE=30m \
  nohup ~/.local/ollama/bin/ollama serve > ~/forkvm-ollama.log 2>&1 &
curl -s localhost:11434/v1/models | head -c 200; echo
pgrep -fa llama-server | grep -o -- '-c [0-9]*\|-np [0-9]*'   # after the first request: -c 8192, -np 1 (ADR-017; rounds 1-5 ran -c 32768)
FORKVM_LLM_PROVIDER=ollama source scripts/llm_env.sh   # rounds 1-4 only (ADR-013)
```

**Since ADR-014 (2026-12-20) the provider is an API, not Ollama.** Put the keys in the
git-ignored `.env` (template `.env.example`; never commit, print or paste it), then in every
shell that runs agents:

```bash
source scripts/llm_env.sh          # FORKVM_LLM_PROVIDER=groq (default) + keys from .env
scripts/agent.sh llm               # 1 tiny request: provider, pinned + served model, usage, rate-limit headers
scripts/agent.sh llm --models      # model IDs the account can use
```

The provider's base URL, pinned model, concurrency and completion cap are in
`configs/llm.toml`. Do not change provider or model between calibration and RQ3.

The exact session-14 start command was not recorded; if `pgrep` shows other values, fix them
before any run. Do not change the model, quantisation or context between calibration and RQ3.

## 2. Orchestrator

```bash
cargo build --release -p forkvm-orch -p forkvm-bench
sg kvm -c "nohup target/release/forkvm-orch --data ~/forkvm-data --listen 127.0.0.1:7878 --prewarm tierA --max-live-envs 8 > ~/forkvm-orch.log 2>&1 &"
curl -s 127.0.0.1:7878/stats; echo
```

Stop it with `kill -TERM $(pidof forkvm-orch)` (never `pkill -f 'forkvm-orch --data'`: it matches
your own shell). `scripts/run_all_experiments.sh` starts and stops it itself if none is running.

## 3. Checks before spending hours

| Command | What it shows | Expected time |
|---|---|---|
| `cargo test --workspace` | Rust suite, no KVM | ~1 min incremental |
| `.venv/bin/pytest -q python/agent/tests python/forkvm_sdk/tests` | agent + SDK unit tests (KVM tests skip) | seconds |
| `sg kvm -c "FORKVM_KVM_TESTS=1 .venv/bin/pytest -q python/forkvm_sdk/tests"` | SDK on microVMs, incl. **M8 acceptance** `test_tree_search_vm.py` | minutes (unmeasured) |
| `scripts/agent.sh grade --selfcheck` | every task: buggy node fails hidden tests, reference passes | minutes (unmeasured) |
| `scripts/smoke.sh` | stages 1–3: unit tests, fake-backend grid, microVM grid with the mock LLM (12 cells) | stage 2 < 10 s; stage 3 unmeasured, ≲ 10 min |
| `scripts/smoke.sh --real-llm` | + stage 4: one IR-1 rollout on Ollama (B = 30k, 10 steps) | ≲ 10 min (T_max 600 s) |

Smoke outputs go to `results/smoke*/` (gitignored); they test the plumbing, not the agent.

## 4. M7: finish calibration

> **Superseded (2026-12-17):** rounds 1–3 are done and the tasks are frozen. The current plan
> (ADR-013 round-4 budget calibration, then RQ3 with the kept budgets) is HANDOFF "Next exact
> step". The text below is kept for reference.

Round 2 has IR-1 (1/10 resolved); its IR-4 aborted on an Ollama HTTP 500 and must be run:

```bash
scripts/agent.sh calib run --round round2 --n 4        # skips tasks already done; failures → failures.jsonl
scripts/agent.sh calib results/rq3/calibration/round2-ir1 results/rq3/calibration/round2-ir4
```

Measured in rounds 1–2 at B = 100k: IR-1 took 80 s per task on average (55–254 s), IR-4 116 s
(round 1). So a full IR-1 + IR-4 round is ≈ 35 min for 10 tasks, plus selfcheck and task-node
builds.

Then decide per HANDOFF "M7 plan" → calibration procedure: IR-4 resolving 2–6 of 10 → freeze the
tasks; otherwise change one knob per task in `scripts/make_tasks.py` (recorded in `task.json` →
`calibration`), rebuild, `scripts/agent.sh grade --selfcheck`, and run a new round
(`calib run --round round3`). Never change prompts, tools, budget definition or the protocol to
calibrate (SPEC §7). Record the decision in HANDOFF before step 5.

## 5. M9: RQ3

> Budgets follow ADR-013 (kept subset of {200k, 400k}); the 50k/100k/200k grid and the 360-cell
> count below are pre-ADR-013. Use HANDOFF "Next exact step" (d) for the exact commands.

The grid is `configs/rq3.toml`: 10 tasks × {IR-1, IR-4, IR-8, TS} × B ∈ {50k, 100k, 200k} × seeds
{0, 1, 2} = **360 cells**, run seed-major so partial runs hold complete comparisons.

```bash
scripts/agent.sh rq3 --config configs/rq3.toml --dry-run | tail -1   # cells still to run
scripts/agent.sh rq3 --config configs/rq3.toml                       # resumable: rerun after any stop
```

Or the whole chain with a status file (recommended; one chain at a time):

```bash
CALIBRATION_ACCEPTED=1 nohup scripts/run_all_experiments.sh env selfcheck rq3 analyze > /dev/null 2>&1 &
tail -f ~/forkvm-experiments.status            # "<time> <stage> start|ok|FAILED|SKIPPED", then ALL_DONE
tail -f ~/forkvm-exp-rq3.log                   # per-cell lines with an ETA
```

Runtime estimate (not measured for RQ3): IR cells scale with tokens spent; calibration's ≈ 80–116 s
per task at 100k suggests ≈ 1–5 min per IR cell across the three budgets, ≈ 11 h for the 270 IR
cells. TS has no measurement yet; each cell is capped by T_max = 900 s plus grading, so the 90 TS
cells take ≤ 25 h. Expect roughly 1–1.5 days in total; the hard upper bound is 360 × (900 s +
grading) ≈ 4 days. The ETA in the rq3 log replaces this estimate after the first cells.

Failures (LLM HTTP 500, spawn EAGAIN under memory pressure) are written to
`results/<platform>/rq3/failures.jsonl` and the grid continues; rerun the same command to retry
them. Never set `LLM_CACHE=1` for RQ3 (the runner refuses).

## 6. Analysis and plots

```bash
scripts/agent.sh analyze results/wsl2-nested/rq3
```

Writes `cells.csv`, `summary.csv`, `paired.csv`, `missing.txt`, `duplicates.txt`,
`rq3-resolved.png` in that directory, all rebuilt from `raw/*.jsonl` (MILESTONES M9 acceptance:
every grid cell is in `cells.csv` or in `missing.txt` with a reason). RQ1/RQ2 plots already exist
under `results/wsl2-nested/` (`python3 scripts/plot.py`, see `scripts/README.md`).

## 7. After the runs

- Commit `results/wsl2-nested/rq3/` (raw JSONL only if under 5 MB in total; otherwise commit the
  CSVs, plot and `missing.txt`, and say where the raw files are kept).
- Fill README "Results" and `paper/forkvm.md` (M10) from those files only.

## Troubleshooting

| Symptom | Cause / fix |
|---|---|
| binaries refuse to start: data dir not mounted | step 0 |
| `cannot import name … from 'forkvm_sdk' (unknown location)` | run agent modules through `scripts/agent.sh` (HANDOFF gotchas) |
| HTTP 429 from the orchestrator | `max_live_envs` reached; the agent retries (RetryPolicy); lower TS `parallel` if it persists |
| spawn fails with EAGAIN | vsock handshake slow under memory pressure (HANDOFF session 14); rerun; check `free -m` and Ollama's RSS (L6) |
| `LLM HTTP 500` | Ollama runner reset; the cell is logged as failed; rerun the command |
| a client script crashed and envs leaked | `python3 -c "from forkvm_sdk import Client; c=Client(); [c.destroy_env(e.id) for e in c.tree().envs]"` |
