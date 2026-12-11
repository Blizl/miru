#!/usr/bin/env bash
# Prepare reusable QEMU/KVM host container + shared test-camera mirud binaries + fixtures
# in /tmp/miru_vid_shared so all 7 distro graphical lock-screen video runs are fast and lean.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
HOST_IMAGE="localhost/miru-qemu-host:local"

log() { printf '[vid-prep] %s\n' "$*"; }

# Disk guard >= 10 GiB free on /
avail_gb="$(df -BG --output=avail / | tail -n1 | tr -dc '0-9')"
if [[ -z "$avail_gb" ]] || (( avail_gb < 10 )); then
  echo "Error: need >= 10 GiB free on /, have ${avail_gb:-0} GiB" >&2
  exit 1
fi
log "Disk OK: ${avail_gb} GiB free on /"

mkdir -p "$SHARED_DIR/bin" "$SHARED_DIR/fixtures"

# 1. Generate deterministic synthetic face fixtures (enroll + bonafide + mock_sysfs)
log "Generating deterministic synthetic face fixtures..."
python3 "$REPO_ROOT/tests/distro_e2e/gen_fixtures.py" --out-dir "$SHARED_DIR/fixtures" >/dev/null

# 2. Build Arch/CachyOS test-camera mirud locally (takes ~5s using existing Cargo cache)
if [[ ! -x "$SHARED_DIR/bin/mirud-arch" ]]; then
  log "Building Arch/CachyOS test-camera mirud on host..."
  (cd "$REPO_ROOT" && CARGO_TARGET_DIR=/tmp/miru_vid_shared/cargo-arch cargo build --release --locked -p face-daemon --features test-camera)
  install -m 0755 /tmp/miru_vid_shared/cargo-arch/release/mirud "$SHARED_DIR/bin/mirud-arch"
  rm -rf /tmp/miru_vid_shared/cargo-arch
fi

# 3. Build Debian 12 (glibc 2.36) test-camera mirud once (reused for Debian 12, Ubuntu 24.04, Mint 22, Pop!_OS 24.04)
if [[ ! -x "$SHARED_DIR/bin/mirud-deb" ]]; then
  log "Building Debian 12 (glibc 2.36) test-camera mirud..."
  podman run --rm -i --network=host \
    -v "$REPO_ROOT:/src:ro" \
    -v "$SHARED_DIR/bin:/out:rw" \
    docker.io/library/debian:bookworm bash -s <<'EOF'
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
export CARGO_HOME=/tmp/cargo-home
export RUSTUP_HOME=/tmp/rustup-home
export CARGO_TARGET_DIR=/tmp/cargo-target
apt-get update -qq
apt-get install -y -qq --no-install-recommends curl ca-certificates build-essential pkg-config libpam0g-dev libturbojpeg0-dev
curl -fsSL https://sh.rustup.rs -o /tmp/rustup.sh
sh /tmp/rustup.sh -y --default-toolchain stable --profile minimal --no-modify-path >/dev/null 2>&1
export PATH="$CARGO_HOME/bin:$PATH"
mkdir -p /tmp/miru-src
cp -a /src/Cargo.toml /src/Cargo.lock /src/crates /tmp/miru-src/
cd /tmp/miru-src
cargo build --release --locked -p face-daemon --features test-camera
install -m 0755 /tmp/cargo-target/release/mirud /out/mirud-deb
EOF
  podman rmi -f docker.io/library/debian:bookworm >/dev/null 2>&1 || true
fi

# 4. Build Fedora 43 test-camera mirud once + build reusable QEMU/KVM host container image
if [[ ! -x "$SHARED_DIR/bin/mirud-fedora" ]]; then
  log "Building Fedora 43 test-camera mirud..."
  podman run --rm -i --network=host \
    -v "$REPO_ROOT:/src:ro" \
    -v "$SHARED_DIR/bin:/out:rw" \
    quay.io/fedora/fedora:43 bash -s <<'EOF'
set -euo pipefail
export CARGO_HOME=/tmp/cargo-home
export RUSTUP_HOME=/tmp/rustup-home
export CARGO_TARGET_DIR=/tmp/cargo-target
dnf install -y -q --setopt=install_weak_deps=False curl ca-certificates gcc pkgconf-pkg-config pam-devel turbojpeg-devel
curl -fsSL https://sh.rustup.rs -o /tmp/rustup.sh
sh /tmp/rustup.sh -y --default-toolchain stable --profile minimal --no-modify-path >/dev/null 2>&1
export PATH="$CARGO_HOME/bin:$PATH"
mkdir -p /tmp/miru-src
cp -a /src/Cargo.toml /src/Cargo.lock /src/crates /tmp/miru-src/
cd /tmp/miru-src
cargo build --release --locked -p face-daemon --features test-camera
install -m 0755 /tmp/cargo-target/release/mirud /out/mirud-fedora
EOF
fi

if ! podman image exists "$HOST_IMAGE"; then
  log "Building reusable QEMU/KVM host container image ($HOST_IMAGE)..."
  TMP_CTX="$(mktemp -d /tmp/miru_qemu_ctx.XXXXXX)"
  cat > "$TMP_CTX/Containerfile" <<'EOF'
FROM quay.io/fedora/fedora:43
RUN dnf install -y --setopt=install_weak_deps=False \
      qemu-system-x86 qemu-img qemu-device-display-virtio-vga qemu-device-display-virtio-gpu \
      qemu-device-usb-redirect edk2-ovmf \
      xorriso openssh-clients python3 curl ca-certificates tar zstd \
    && dnf clean all && rm -rf /var/cache/dnf /var/cache/libdnf5
EOF
  podman build -t "$HOST_IMAGE" "$TMP_CTX"
  rm -rf "$TMP_CTX"
  podman rmi -f quay.io/fedora/fedora:43 >/dev/null 2>&1 || true
fi

ls -lh "$SHARED_DIR/bin/"
df -h / /tmp
log "Shared prep complete!"
