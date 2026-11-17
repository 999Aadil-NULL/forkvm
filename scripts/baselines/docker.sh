#!/usr/bin/env bash
# Docker baseline for forkvm-bench (SPEC §2 RQ1): one container from an
# equivalent image, `docker create` + `docker start` until a command runs
# inside it (the analogue of "agent answers Ping").
# Output, one line: "ok <milliseconds>" or "not_runnable <reason>".
# Usage: docker.sh [image]   (default ubuntu:24.04; pulled outside the timing)
set -u
IMAGE="${1:-ubuntu:24.04}"
nr() { echo "not_runnable $*"; exit 0; }
command -v docker >/dev/null 2>&1 || nr "docker CLI not found"
info=$(docker info --format '{{.ServerVersion}}' 2>&1) || nr "docker daemon unreachable: $(echo "$info" | tr '\n,' '  ' | cut -c1-200)"
docker image inspect "$IMAGE" >/dev/null 2>&1 || docker pull -q "$IMAGE" >/dev/null 2>&1 || nr "cannot pull $IMAGE"
t0=$(date +%s%N)
id=$(docker create "$IMAGE" sleep infinity 2>&1) || nr "docker create failed: $(echo "$id" | tr '\n,' '  ' | cut -c1-200)"
if ! docker start "$id" >/dev/null 2>&1 || ! docker exec "$id" true >/dev/null 2>&1; then
    docker rm -f "$id" >/dev/null 2>&1
    nr "docker start/exec failed"
fi
t1=$(date +%s%N)
docker rm -f "$id" >/dev/null 2>&1
echo "ok $(( (t1 - t0) / 1000000 ))"
