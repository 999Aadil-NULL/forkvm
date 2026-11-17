#!/usr/bin/env bash
# Docker + CRIU baseline for forkvm-bench (SPEC §2 RQ1, HANDOFF A11):
# checkpoint a running container once (outside the timing), then time
# `docker start --checkpoint` until a command runs in the restored container.
# Output, one line: "ok <milliseconds>" or "not_runnable <reason>".
# Needs: criu installed (sudo apt install criu), Docker with experimental
# features enabled. Usage: criu.sh [image]
set -u
IMAGE="${1:-ubuntu:24.04}"
nr() { echo "not_runnable $*"; exit 0; }
command -v criu >/dev/null 2>&1 || nr "criu not installed (sudo apt install criu)"
command -v docker >/dev/null 2>&1 || nr "docker CLI not found"
exp=$(docker version --format '{{.Server.Experimental}}' 2>&1) || nr "docker daemon unreachable: $(echo "$exp" | tr '\n,' '  ' | cut -c1-200)"
[ "$exp" = "true" ] || nr "docker experimental features are off (needed for docker checkpoint)"
id=$(docker run -d "$IMAGE" sleep infinity 2>&1) || nr "docker run failed"
cp_out=$(docker checkpoint create "$id" fvbench 2>&1) || { docker rm -f "$id" >/dev/null 2>&1; nr "docker checkpoint create failed: $(echo "$cp_out" | tr '\n,' '  ' | cut -c1-200)"; }
t0=$(date +%s%N)
if ! docker start --checkpoint fvbench "$id" >/dev/null 2>&1 || ! docker exec "$id" true >/dev/null 2>&1; then
    docker rm -f "$id" >/dev/null 2>&1
    nr "restore from checkpoint failed"
fi
t1=$(date +%s%N)
docker rm -f "$id" >/dev/null 2>&1
echo "ok $(( (t1 - t0) / 1000000 ))"
