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

sudo usermod -aG kvm $USER                      # then close and reopen the terminal
sudo setfacl -m u:$USER:rw /dev/userfaultfd     # repeat after every `wsl --shutdown`
```

To make the last line permanent, add to `/etc/wsl.conf`:

```ini
[boot]
systemd=true
command = /bin/sh -c 'setfacl -m u:YOUR_USER:rw /dev/userfaultfd'
```

## 3. Project scripts

| Script | Status | Purpose |
|---|---|---|
| `check_env.sh` | exists | PASS/FAIL per requirement |
| `get_firecracker.sh` | M0, to write | install Firecracker v1.18.0 + snapshot-editor |
| `setup_storage.sh` | M0, to write | btrfs loop filesystem at `~/forkvm-data` |
| `build_image.sh` | M0, to write | guest kernel + rootfs with the agent |

```bash
cd ~/forkvm
cargo test --workspace                      # works before any of the M0 scripts exist
FORKVM_REQUIRE_UFFD=1 cargo test -p forkvm-pager
bash scripts/check_env.sh
```
