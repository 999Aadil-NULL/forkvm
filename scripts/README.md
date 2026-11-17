# Setup (Windows 11 + WSL2)

## 1. Windows side — run in **PowerShell**

```powershell
wsl --update
wsl --install -d Ubuntu-24.04      # skip if already installed
notepad $env:USERPROFILE\.wslconfig
```

Contents of `.wslconfig` (adjust to the machine; leave Windows at least 4 GB):

```ini
[wsl2]
nestedVirtualization=true
memory=12GB
processors=8
```

Then `wsl --shutdown` and reopen Ubuntu. Virtualization (Intel VT-x / AMD SVM) must be enabled in the BIOS. ARM laptops are not supported.

## 2. Linux side — run inside WSL2

```bash
sudo apt update
sudo apt install -y build-essential git curl python3-venv btrfs-progs xfsprogs \
    squashfs-tools e2fsprogs acl iproute2 musl-tools
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
rustup target add x86_64-unknown-linux-musl
```

### Device permissions

Firecracker (running as you) needs `/dev/kvm`, and creates the userfaultfd
itself (F9), so it also needs `/dev/userfaultfd`:

```bash
sudo usermod -aG kvm $USER     # effective only in new login sessions (after `wsl --shutdown`)
printf '%s\n' \
  "KERNEL==\"kvm\", RUN+=\"/usr/bin/setfacl -m u:$USER:rw /dev/kvm\"" \
  "KERNEL==\"userfaultfd\", RUN+=\"/usr/bin/setfacl -m u:$USER:rw /dev/userfaultfd\"" \
  | sudo tee /etc/udev/rules.d/99-forkvm.rules
sudo udevadm control --reload-rules
sudo setfacl -m u:$USER:rw /dev/kvm /dev/userfaultfd   # apply now, without waiting for an event
```

Why a udev rule and not just `setfacl`: KVM emits a udev `change` event every
time a VM is created or destroyed, and udev then re-applies the device's
permissions, **erasing a manually added ACL on `/dev/kvm` after the first VM
exits** (observed 2026-11-16). The rule re-adds the ACL on every event and at
boot.

**The ACL rule is not enough for parallel VM creation.** udev resets the
permissions first and runs `setfacl` afterwards, so there is a short window
without the ACL; with 8 concurrent spawns an `open("/dev/kvm")` hit it
(observed 2026-11-16). Group access is never removed, so run KVM tests and
anything that forks VMs with the `kvm` group:

```bash
sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m3_fork -- --nocapture"
```

After the next `wsl --shutdown` your login session has the group already and
plain `cargo test` works.

### Before `wsl --shutdown`: stop the orchestrator

Stop a running `forkvm-orch` with **Ctrl+C** (or SIGTERM) before
`wsl --shutdown`. A clean stop syncs the data dir and records every node in
`synced.json`. `wsl --shutdown` tears the VM down like a host crash: nodes
created since the last background sync (every 30 s by default) are
quarantined at the next start, and while any node is quarantined no layer is
reclaimed (ARCHITECTURE §3.5). Quarantined nodes cannot be accepted; remove
them with:

```bash
cargo run -p forkvm-orch -- discard-quarantined --data ~/forkvm-data   # refuses while an orchestrator runs
```

## 3. Project scripts

| Script | Status | Purpose |
|---|---|---|
| `check_env.sh` | no sudo | PASS/FAIL per requirement |
| `get_firecracker.sh` | no sudo | install Firecracker v1.18.0 + snapshot-editor into `~/.local/bin` (sha256-checked) |
| `setup_storage.sh` | calls sudo | 40 GiB sparse btrfs loop filesystem at `~/forkvm-data`; **re-run after every `wsl --shutdown`** (re-mounts) |
| `build_image.sh <name>` | calls sudo | CI 6.1 kernel + Ubuntu 24.04 rootfs (pinned CI prefix) + python3/pip/pytest/git + `forkvm-agent` service → `~/forkvm-data/images/<name>/` |
| `update_agent.sh <name>` | no sudo | rebuild the agent and replace it inside an existing image (debugfs) |

First-time order:

```bash
cd ~/forkvm
bash scripts/get_firecracker.sh
bash scripts/setup_storage.sh
bash scripts/build_image.sh base
bash scripts/check_env.sh                   # all PASS
```

```bash
cargo test --workspace                      # works before any of the M0 scripts exist
FORKVM_REQUIRE_UFFD=1 cargo test -p forkvm-pager
bash scripts/check_env.sh
```
