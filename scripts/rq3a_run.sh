#!/usr/bin/env bash
# RQ3a full run (ADR-019, amendments 1-2) with autosave. No analysis.
#
#   setsid nohup scripts/rq3a_run.sh > ~/forkvm-rq3a-autosave.log 2>&1 < /dev/null &
#
# Run 1: all five mechanisms (a2, a3, a, b, c), all traces and branch points,
#        (b), (c), (a3) 3 warm-up + 10, (a2) 3 + 10, (a) 3 repetitions.
# Run 2: (b), (c), (a3) again, 3 + 10 (ADR-019: two separate full runs).
# Needs the data fs mounted, the pass-1 scripts in $FORKVM_DATA/rq3a/traces, no
# orchestrator or other bench on the machine. Every $SAVE_EVERY_S (default 2 h)
# commits and pushes results/wsl2-nested/rq3a/{raw.tar.xz,status.txt}; at the end
# the same plus a HANDOFF entry at the `rq3a-run-record` marker.
set -uo pipefail
cd "$(dirname "$0")/.."

OUT="${RQ3A_OUT:-results/wsl2-nested/rq3a}"
RAW="$OUT/raw" # gitignored; committed as raw.tar.xz
TRACES="${RQ3A_TRACES:-D1,D3,D4,L1,L2}"
STATUS="${RQ3A_STATUS:-$HOME/forkvm-rq3a.status}"
LOG="${RQ3A_LOG:-$HOME/forkvm-rq3a.log}"
SAVE_EVERY_S="${SAVE_EVERY_S:-7200}"
POLL_S="${POLL_S:-30}"
MAX_BYTES=5000000
BENCH="${RQ3A_BENCH:-target/release/forkvm-bench}"
export GIT_TERMINAL_PROMPT=0

now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
say() { echo "$(now) $*" | tee -a "$STATUS"; }

bench() { # bench <run> <name> [extra args]
  local run="$1" name="$2"
  shift 2
  sg kvm -c "$BENCH rq3a --host-label wsl2-nested --image tierA --out $RAW --traces $TRACES \
    --warmup 3 --reps 10 --reps-a2 10 --reps-a 3 --run $run --name $name $*" >> "$LOG" 2>&1
}

collect() {
  local tmp="$OUT/raw.tar.xz.tmp"
  [ -d "$RAW" ] || return 1
  tar cJf "$tmp" -C "$RAW" . && xz -t "$tmp" || { rm -f "$tmp"; return 1; }
  if [ "$(stat -c %s "$tmp")" -gt "$MAX_BYTES" ]; then
    say "NOT SAVED: archive $(stat -c %s "$tmp") bytes > $MAX_BYTES, left at $tmp"
    return 1
  fi
  mv "$tmp" "$OUT/raw.tar.xz"
  sed "s#$HOME#~#g" "$STATUS" > "$OUT/status.txt"
}

save() { # save <subject> [extra paths]
  local subject="$1"
  shift
  local paths=("$OUT/raw.tar.xz" "$OUT/status.txt" "$@")
  git add -- "${paths[@]}" || return 1
  git diff --cached --quiet -- "${paths[@]}" || git commit -qm "$subject" \
    -m "RQ3a (ADR-019) run in progress or finished; raw rows, mismatches, metadata and status only. No analysis." \
    -- "${paths[@]}" || return 1
  git push -q || { say "push failed; retried at the next save"; return 1; }
  say "pushed $(git log -1 --format='%h %s')"
}

rows() { cat "$RAW"/wsl2-nested/*.csv 2> /dev/null | grep -vc '^trace,' || true; }

mkdir -p "$RAW"
say "RQ3a full run start (traces $TRACES; log $LOG)"
(
  bench 1 rq3a-run1 && echo "run1 ok" >> "$STATUS" || { echo "run1 FAILED" >> "$STATUS"; exit 1; }
  bench 2 rq3a-run2 --variants b,c,a3 && echo "run2 ok" >> "$STATUS" || { echo "run2 FAILED" >> "$STATUS"; exit 1; }
) &
runner=$!
last="$(date +%s)"
while kill -0 "$runner" 2> /dev/null; do
  if [ $(($(date +%s) - last)) -ge "$SAVE_EVERY_S" ]; then
    last="$(date +%s)"
    collect && save "RQ3a raw snapshot, $(rows) child rows"
  fi
  sleep "$POLL_S"
done
wait "$runner"
rc=$?
leaked="$(pgrep -c firecracker || true)"
if [ "$rc" = 0 ]; then state=complete; else state="STOPPED (exit $rc)"; fi
say "RQ3a full run $state: $(rows) child rows; firecracker processes left: $leaked"
ENTRY="- **RQ3a full run $state** ($(now), written by \`scripts/rq3a_run.sh\`): $(rows) child rows, $(grep -h ',error,' "$RAW"/wsl2-nested/*.csv 2> /dev/null | wc -l) error rows, $leaked Firecracker processes left. Raw rows in \`$OUT/raw.tar.xz\`. **Analysis not run.**" python3 - << 'PY'
import os
from pathlib import Path

p, mark = Path("HANDOFF.md"), "<!-- rq3a-run-record -->"
s = p.read_text()
if mark in s:
    p.write_text(s.replace(mark, os.environ["ENTRY"] + "\n" + mark, 1))
PY
collect
for _ in 1 2 3 4 5; do
  save "RQ3a full run ${state%% *}: $(rows) child rows" HANDOFF.md && break
  sleep 300
done
say "ALL_DONE"
