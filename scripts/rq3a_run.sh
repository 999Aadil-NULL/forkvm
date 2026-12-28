#!/usr/bin/env bash
# RQ3a full run (ADR-019, amendments 1-2) with autosave. No analysis.
#
#   setsid nohup scripts/rq3a_run.sh > ~/forkvm-rq3a-autosave.log 2>&1 < /dev/null &
#
# Run 1: all five mechanisms (a2, a3, a, b, c), all traces and branch points,
#        (b), (c), (a3) 3 warm-up + 10, (a2) 3 + 10, (a) 3 repetitions.
# Run 2: (b), (c), (a3) again, 3 + 10 (ADR-019: two separate full runs).
# Resume after an interruption (bench order is trace by trace, point by point, so a
# point is the unit): RQ3A_RUN1_SEGMENTS="D1:10,20,24 D3,D4,L1,L2:" runs run 1 as
# separate bench calls (traces:points, empty points = all), RQ3A_SKIP_RUN1=1 skips it,
# RQ3A_SKIP_RUN2=1 skips run 2 (e.g. to redo invalid run-1 points afterwards);
# RQ3A_PART0=N numbers the segments from N+1 (rq3a-run1-part<N+1>, ...).
# A status line is written for every completed point (from the bench log).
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
SAVE_EVERY_S="${SAVE_EVERY_S:-3600}"
RUN1_SEGMENTS="${RQ3A_RUN1_SEGMENTS:-$TRACES:}"
SKIP_RUN1="${RQ3A_SKIP_RUN1:-0}"
SKIP_RUN2="${RQ3A_SKIP_RUN2:-0}"
POLL_S="${POLL_S:-30}"
MAX_BYTES=5000000
BENCH="${RQ3A_BENCH:-target/release/forkvm-bench}"
export GIT_TERMINAL_PROMPT=0

now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
say() {
  echo "$(now) $*" | tee -a "$STATUS"
  sync "$STATUS" 2> /dev/null || true
}

bench() { # bench <run> <name> <traces> [extra args]; segment markers go to the log
  local run="$1" name="$2" traces="$3" rc
  shift 3
  echo "## segment start run=$run name=$name traces=$traces args=$*" >> "$LOG"
  sg kvm -c "$BENCH rq3a --host-label wsl2-nested --image tierA --out $RAW --traces $traces \
    --warmup 3 --reps 10 --reps-a2 10 --reps-a 3 --run $run --name $name $*" >> "$LOG" 2>&1
  rc=$?
  echo "## segment end run=$run rc=$rc" >> "$LOG"
  return $rc
}

# Completed points, from the log: within a segment a point is complete once the bench
# has moved on to the next point, or the segment ended with rc=0.
points_done() {
  python3 - "$LOG" << 'PY'
import re, sys
done, cur, run = [], None, None
for ln in open(sys.argv[1], errors="replace"):
    m = re.match(r"## segment start run=(\d+)", ln)
    if m:
        run, cur = m[1], None
        continue
    m = re.match(r"## segment end run=\d+ rc=(\d+)", ln)
    if m:
        if cur and m[1] == "0":
            done.append(cur)
        cur = None
        continue
    m = re.match(r"rq3a: (\S+) t=(\d+) \S+ rep ", ln)
    if m and run:
        key = f"run {run} {m[1]} t={m[2]}"
        if key != cur:
            if cur:
                done.append(cur)
            cur = key
for k in done:
    print(k)
PY
}

announce_points() {
  local k
  while read -r k; do
    grep -qF "point complete: $k" "$STATUS" 2> /dev/null || say "point complete: $k"
  done < <(points_done)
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
  sync
  timeout 300 git push -q || { say "push failed; retried at the next save"; return 1; }
  say "pushed $(git log -1 --format='%h %s')"
}

rows() { cat "$RAW"/wsl2-nested/*.csv 2> /dev/null | grep -vc '^trace,' || true; }

mkdir -p "$RAW"
say "RQ3a full run start (traces $TRACES; log $LOG)"
(
  if [ "$SKIP_RUN1" != 1 ]; then
    i=0
    for seg in $RUN1_SEGMENTS; do
      i=$((i + 1))
      tr="${seg%%:*}" pts="${seg#*:}"
      name=rq3a-run1
      [ "$RUN1_SEGMENTS" = "$TRACES:" ] || name="rq3a-run1-part$((i + ${RQ3A_PART0:-0}))"
      bench 1 "$name" "$tr" ${pts:+--points $pts} || { say "run1 FAILED (segment $seg)"; exit 1; }
    done
    say "run1 ok"
  fi
  if [ "$SKIP_RUN2" != 1 ]; then
    bench 2 rq3a-run2 "$TRACES" --variants b,c,a3 && say "run2 ok" || { say "run2 FAILED"; exit 1; }
  fi
) &
runner=$!
last="$(date +%s)"
while kill -0 "$runner" 2> /dev/null; do
  announce_points
  if [ $(($(date +%s) - last)) -ge "$SAVE_EVERY_S" ]; then
    last="$(date +%s)"
    collect && save "RQ3a raw snapshot, $(rows) child rows"
  fi
  sleep "$POLL_S"
done
wait "$runner"
rc=$?
announce_points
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
