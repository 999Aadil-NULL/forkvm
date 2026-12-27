#!/usr/bin/env bash
# Run (or resume) the RQ3 grid and save its raw data to git while it runs. No analysis.
#
#   setsid nohup scripts/rq3_autosave.sh > ~/forkvm-autosave.log 2>&1 < /dev/null &
#
# Needs the data fs, Ollama and the orchestrator up (HANDOFF "Startup checklist").
# Every $SAVE_EVERY_S (default 2 h) commits and pushes, from results/<platform>/rq3 only:
#   raw.tar.xz   raw/*.jsonl whose last record is the `result` (a file still being written is skipped)
#   status.txt   this run's lines of the experiments status file
#   memory.csv, grid.json, failures.jsonl
# When the runner exits: the same with every raw file, plus an entry in HANDOFF.md at the
# `rq3-run-record` marker (cells done, failures, Ollama restarts), then push.
# A failed commit or push is logged and retried at the next save; the runner is never touched.
set -uo pipefail
cd "$(dirname "$0")/.."

CONFIG="${RQ3_CONFIG:-configs/rq3.toml}"
OUT="${RQ3_OUT:-results/wsl2-nested/rq3}"
STATUS="${FORKVM_STATUS:-$HOME/forkvm-experiments.status}"
LOG="${RQ3_LOG:-$HOME/forkvm-exp-rq3.log}"
SINCE="${RQ3_SINCE:-2026-12-21T09:47}" # start of the RQ3 chain; earlier status lines are not RQ3
SAVE_EVERY_S="${SAVE_EVERY_S:-7200}"
LABEL="${RQ3_LABEL:-RQ3}" # e.g. "RQ3 TS-persist follow-up" (ADR-018)
POLL_S="${POLL_S:-20}"
MAX_BYTES=5000000 # raw data over 5 MB is not committed
export GIT_TERMINAL_PROMPT=0

now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
say() { echo "$(now) $*" >> "$STATUS"; }
note() { echo "$(now) $*"; }
has_result() { tail -n 1 "$1" | grep -q '"type": "result"'; }

# grid_left: "<cells left> <cells in the grid>"
grid_left() {
  scripts/agent.sh rq3 --config "$CONFIG" --dry-run | tail -1 | sed -nE 's/^([0-9]+) of ([0-9]+) cells to run.*/\1 \2/p'
}

# collect <all|finished>: refresh raw.tar.xz and status.txt
collect() {
  local f list tmp="$OUT/raw.tar.xz.tmp"
  list="$(mktemp)"
  for f in "$OUT"/raw/*.jsonl; do
    if [ "$1" = all ] || has_result "$f"; then echo "raw/${f##*/}" >> "$list"; fi
  done
  if grep -rqE 'gsk_[A-Za-z0-9]{20}|AIza[A-Za-z0-9_-]{30}' "$OUT"; then
    note "NOT SAVED: something in $OUT looks like an API key"
    rm -f "$list"
    return 1
  fi
  tar cJf "$tmp" -C "$OUT" -T "$list" && xz -t "$tmp" || { rm -f "$list" "$tmp"; return 1; }
  note "archive: $(wc -l < "$list") files, $(stat -c %s "$tmp") bytes"
  rm -f "$list"
  if [ "$(stat -c %s "$tmp")" -gt "$MAX_BYTES" ]; then
    note "NOT SAVED: archive over $MAX_BYTES bytes, left at $tmp"
    return 1
  fi
  mv "$tmp" "$OUT/raw.tar.xz"
  awk -v s="$SINCE" '$1 >= s' "$STATUS" | sed "s#$HOME#~#g" > "$OUT/status.txt"
}

# save <subject> <body> <extra paths...>: commit only these paths, then push
save() {
  local subject="$1" body="$2" p
  shift 2
  local paths=("$@")
  for p in raw.tar.xz status.txt memory.csv grid.json failures.jsonl; do
    [ -f "$OUT/$p" ] && paths+=("$OUT/$p")
  done
  git add -- "${paths[@]}" || return 1
  if ! git diff --cached --quiet -- "${paths[@]}"; then
    git commit -qm "$subject" -m "$body" -- "${paths[@]}" || return 1
  fi
  git push -q || { note "push failed; retried at the next save"; return 1; }
  note "pushed $(git log -1 --format='%h %s')"
}

record() { # one HANDOFF entry above the marker
  ENTRY="$1" python3 - << 'PY'
import os
from pathlib import Path

p, mark = Path("HANDOFF.md"), "<!-- rq3-run-record -->"
s = p.read_text()
if mark not in s:
    raise SystemExit("HANDOFF.md has no rq3-run-record marker")
p.write_text(s.replace(mark, os.environ["ENTRY"] + "\n" + mark, 1))
PY
}

# shellcheck source=llm_env.sh
source scripts/llm_env.sh
say "$LABEL start (autosave, no analysis; config $CONFIG; log $LOG)"
if [ -n "${RQ3_CMD:-}" ]; then
  bash -c "$RQ3_CMD" >> "$LOG" 2>&1 & # tests only
else
  scripts/agent.sh rq3 --config "$CONFIG" --no-analyze >> "$LOG" 2>&1 &
fi
runner=$!
note "runner pid $runner"
last="${LAST_SAVE:-$(date +%s)}" # epoch of the previous snapshot
while kill -0 "$runner" 2> /dev/null; do
  if [ $(($(date +%s) - last)) -ge "$SAVE_EVERY_S" ]; then
    last="$(date +%s)"
    read -r left total < <(grid_left)
    collect finished && save "$LABEL raw snapshot, $((total - left)) of $total cells" \
      "M9: run in progress; raw records, status and memory log only. No analysis."
  fi
  sleep "$POLL_S"
done
wait "$runner"
rc=$?

read -r left total < <(grid_left)
fails=0
[ -f "$OUT/failures.jsonl" ] && fails="$(wc -l < "$OUT/failures.jsonl")"
restarts="$(awk -v s="$SINCE" '$1 >= s' "$STATUS" | grep -c 'ollama restarted between cells')"
if [ "$left" = 0 ]; then state=complete; else state="STOPPED EARLY, resume it"; fi
say "$LABEL $state (runner exit $rc): $((total - left)) of $total cells, $fails failed attempts, $restarts Ollama restarts"
record "- **$LABEL $state** ($(now), written by \`scripts/rq3_autosave.sh\`): $((total - left)) of $total cells done, $left missing; $fails failed cell attempts (\`failures.jsonl\`); $restarts Ollama restarts between cells; runner exit code $rc. Raw data, status and memory log are in \`$OUT/\`. **Analysis not run.**"
collect all
for _ in 1 2 3 4 5; do
  save "$LABEL ${state%%,*}: $((total - left)) of $total cells" \
    "M9: raw records, status, memory log and HANDOFF run record. No analysis." HANDOFF.md && break
  sleep "${RETRY_S:-300}"
done
say "ALL_DONE"
