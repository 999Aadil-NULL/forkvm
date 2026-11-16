#!/usr/bin/env bash
# ForkVM environment check. Run inside WSL2 from the repo root:
#   bash scripts/check_env.sh
# Prints PASS/FAIL/WARN per item; exits non-zero if any FAIL.
set -u

DATA="${FORKVM_DATA:-$HOME/forkvm-data}"
IMAGE="${FORKVM_IMAGE:-base}"
FC_WANT="1.18.0"
fails=0

pass() { printf 'PASS  %s\n' "$1"; }
warn() { printf 'WARN  %s\n      -> %s\n' "$1" "$2"; }
fail() { printf 'FAIL  %s\n      -> %s\n' "$1" "$2"; fails=$((fails + 1)); }

# --- platform ---------------------------------------------------------------
if grep -qi microsoft /proc/version 2>/dev/null; then
  pass "running inside WSL2 ($(uname -r))"
else
  warn "not WSL2 ($(uname -r))" "fine on bare-metal Linux; label benchmark runs accordingly"
fi

case "$PWD" in
  /mnt/[a-z]/*) fail "repo is on the Windows filesystem ($PWD)" "move it to ~/forkvm inside WSL" ;;
  *) pass "repo is on the Linux filesystem" ;;
esac

if [ "$(uname -m)" = "x86_64" ]; then pass "architecture x86_64"; else
  fail "architecture $(uname -m)" "ForkVM is developed for x86_64"; fi

# --- KVM --------------------------------------------------------------------
if [ "$(grep -Ec '(vmx|svm)' /proc/cpuinfo)" -gt 0 ]; then
  pass "CPU virtualization flags visible (nested virtualization on)"
else
  fail "no vmx/svm flag in /proc/cpuinfo" "PowerShell: set nestedVirtualization=true under [wsl2] in %USERPROFILE%\\.wslconfig, then wsl --shutdown; enable VT-x/SVM in BIOS"
fi

if [ -e /dev/kvm ]; then
  if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then pass "/dev/kvm is readable and writable"; else
    fail "/dev/kvm exists but is not accessible" "see scripts/README.md, Device permissions (udev rule: a plain setfacl is reset after the first VM exits)"; fi
else
  fail "/dev/kvm missing" "see nested virtualization hint above; then wsl --update"
fi

# --- userfaultfd ------------------------------------------------------------
if [ -e /dev/userfaultfd ]; then
  if [ -r /dev/userfaultfd ] && [ -w /dev/userfaultfd ]; then pass "/dev/userfaultfd accessible"; else
    fail "/dev/userfaultfd not accessible to $USER" "sudo setfacl -m u:\$USER:rw /dev/userfaultfd   (repeat after each WSL restart, or add to /etc/wsl.conf [boot] command)"; fi
else
  if [ "$(cat /proc/sys/vm/unprivileged_userfaultfd 2>/dev/null || echo 0)" = "1" ]; then
    pass "unprivileged userfaultfd syscall enabled"
  else
    fail "no /dev/userfaultfd and vm.unprivileged_userfaultfd != 1" "sudo sysctl -w vm.unprivileged_userfaultfd=1"
  fi
fi

# --- tools ------------------------------------------------------------------
if command -v firecracker >/dev/null 2>&1; then
  v="$(firecracker --version 2>/dev/null | head -1 | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
  if [ "$v" = "$FC_WANT" ]; then pass "firecracker v$v"; else
    fail "firecracker v${v:-unknown}, want v$FC_WANT" "bash scripts/get_firecracker.sh"; fi
else
  fail "firecracker not on PATH" "bash scripts/get_firecracker.sh"
fi

if command -v snapshot-editor >/dev/null 2>&1; then pass "snapshot-editor present"; else
  fail "snapshot-editor not on PATH" "it ships in the Firecracker release tarball; bash scripts/get_firecracker.sh"; fi

if command -v cargo >/dev/null 2>&1; then
  pass "rust toolchain: $(rustc --version 2>/dev/null)"
  if rustup target list --installed 2>/dev/null | grep -q x86_64-unknown-linux-musl; then
    pass "musl target installed (static guest agent)"
  else
    fail "musl target missing" "rustup target add x86_64-unknown-linux-musl && sudo apt install -y musl-tools"
  fi
else
  fail "cargo not found" "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
fi

for t in git curl python3 unsquashfs mkfs.ext4 setfacl; do
  if command -v "$t" >/dev/null 2>&1; then pass "tool: $t"; else
    fail "tool missing: $t" "sudo apt install -y git curl python3-venv squashfs-tools e2fsprogs acl"; fi
done

# --- storage ----------------------------------------------------------------
if [ -d "$DATA" ] && [ -w "$DATA" ]; then
  fstype="$(stat -f -c %T "$DATA" 2>/dev/null)"
  bs="$(stat -f -c %S "$DATA" 2>/dev/null)"
  pass "data dir $DATA exists (fs: $fstype, block size: $bs)"
  if [ "$bs" = "4096" ]; then pass "filesystem block size is 4096 (layer ingest invariant I1)"; else
    fail "filesystem block size is $bs, need 4096" "recreate the data filesystem with 4 KiB blocks"; fi
  src="$DATA/.reflink_probe_src"; dst="$DATA/.reflink_probe_dst"
  head -c 1048576 /dev/zero > "$src" 2>/dev/null
  if cp --reflink=always "$src" "$dst" 2>/dev/null; then pass "reflink copies work in $DATA"; else
    fail "reflink not supported in $DATA" "bash scripts/setup_storage.sh (btrfs or xfs reflink=1 loop filesystem)"; fi
  # sparse-file extent reporting, needed for zero-copy layer ingest (D6)
  sp="$DATA/.sparse_probe"; rm -f "$sp"
  truncate -s 1048576 "$sp" && printf 'x' | dd of="$sp" bs=4096 seek=100 conv=notrunc status=none
  blocks="$(stat -c %b "$sp")"
  if [ "$blocks" -le 16 ]; then pass "sparse files stay sparse (allocated 512B-blocks: $blocks)"; else
    fail "sparse probe allocated $blocks blocks" "filesystem does not keep holes; layer ingest would be wrong"; fi
  rm -f "$src" "$dst" "$sp"
else
  fail "data dir $DATA missing or not writable" "bash scripts/setup_storage.sh"
fi

# --- images -----------------------------------------------------------------
for f in vmlinux rootfs.ext4; do
  if [ -s "$DATA/images/$IMAGE/$f" ]; then pass "image file: images/$IMAGE/$f"; else
    fail "missing $DATA/images/$IMAGE/$f" "bash scripts/build_image.sh $IMAGE"; fi
done

# --- memory -----------------------------------------------------------------
mem_gb=$(( $(grep MemTotal /proc/meminfo | awk '{print $2}') / 1048576 ))
if [ "$mem_gb" -ge 8 ]; then pass "WSL memory: ${mem_gb} GiB"; else
  warn "WSL memory: ${mem_gb} GiB" "PowerShell: raise memory= under [wsl2] in .wslconfig (8 GiB+ recommended)"; fi

echo
if [ "$fails" -eq 0 ]; then echo "ALL CHECKS PASSED"; else echo "$fails check(s) FAILED"; fi
exit "$fails"
