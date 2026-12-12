#!/usr/bin/env bash
# Build Debian 12 (bookworm, glibc 2.36) .deb packages inside rootless podman.
# Supports --arch <x86_64|aarch64|all> (default: x86_64; aarch64 is experimental).
# Outputs:
#   dist/miru_0.1.3-1_<amd64|arm64>.deb
#   dist/miru-enroll_0.1.3-1_<amd64|arm64>.deb
#   dist/*.sha256, dist/SHA256SUMS.txt, dist/install-miru.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DIST_DIR="$REPO_ROOT/dist"
PKG_VER="0.1.3"
PKG_REL="1"
REQ_ARCH="${MIRU_ARCH:-x86_64}"
BASE_IMAGE="${MIRU_DEB_IMAGE:-docker.io/library/debian:bookworm}"
MIN_FREE_BYTES=$((10 * 1024 * 1024 * 1024))

usage() {
  cat <<'EOF'
Usage: build-deb.sh [OPTIONS]

Options:
  --arch <x86_64|aarch64|all>  Target architecture (default: x86_64; arm64/amd64 aliases accepted)
  -h, --help                   Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      [[ $# -ge 2 ]] || { echo "Error: --arch requires an argument" >&2; exit 2; }
      REQ_ARCH="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$REQ_ARCH" in
  x86_64|amd64) ARCHES=("x86_64") ;;
  aarch64|arm64) ARCHES=("aarch64") ;;
  all) ARCHES=("x86_64" "aarch64") ;;
  *)
    echo "Error: unsupported --arch '$REQ_ARCH' (expected x86_64, aarch64, or all)" >&2
    exit 2
    ;;
esac

log() { printf '[miru-deb] %s\n' "$*"; }

# 1. Fail-closed disk budget check (>= 10 GiB free on /)
avail_bytes="$(df -PB1 / | awk 'NR==2 {print $4}')"
if [[ -z "$avail_bytes" ]] || (( avail_bytes < MIN_FREE_BYTES )); then
  echo "Error: insufficient free space on / (${avail_bytes:-0} bytes < 10 GiB)." >&2
  exit 1
fi
log "Disk check passed: $(numfmt --to=iec-i --suffix=B "$avail_bytes") free on /"

if ! command -v podman >/dev/null 2>&1; then
  echo "Error: podman is required to build Debian packages." >&2
  exit 1
fi

WORK_TMP="$(mktemp -d)"
cleanup() {
  local rc=$?
  log "Pruning podman build containers/images/volumes and temp files..."
  podman rm -af >/dev/null 2>&1 || true
  podman rmi -af >/dev/null 2>&1 || true
  podman system prune -af --volumes >/dev/null 2>&1 || true
  rm -rf "$WORK_TMP"
  exit "$rc"
}
trap cleanup EXIT

build_one_arch() {
  local target_arch="$1"
  local podman_arch deb_arch pam_libdir
  case "$target_arch" in
    x86_64)
      podman_arch="amd64"
      deb_arch="amd64"
      pam_libdir="x86_64-linux-gnu"
      ;;
    aarch64)
      podman_arch="arm64"
      deb_arch="arm64"
      pam_libdir="aarch64-linux-gnu"
      log "[EXPERIMENTAL] Building experimental Snapdragon / aarch64 Debian packages..."
      ;;
  esac

  local out_tmp="$WORK_TMP/out-$target_arch"
  mkdir -p "$out_tmp"

  local expected_ort_sha ort_whl_url ort_whl_sha
  {
    IFS= read -r expected_ort_sha
    IFS= read -r ort_whl_url
    IFS= read -r ort_whl_sha
  } < <(python3 - "$REPO_ROOT/benchmarks/selection.json" "$target_arch" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
arch = sys.argv[2].strip().lower()
ep = data.get("execution_provider", {})
by_arch = ep.get("ort_dylib_sha256_by_arch", {})
sha = (by_arch.get(arch) if isinstance(by_arch, dict) else None) or ep.get("ort_dylib_sha256", "")
whl = ep.get("ort_wheel_by_arch", {}).get(arch, {})
print(str(sha).strip().lower())
print(str(whl.get("url", "")).strip())
print(str(whl.get("sha256", "")).strip().lower())
PY
  )

  if [[ -z "$expected_ort_sha" || -z "$ort_whl_url" || -z "$ort_whl_sha" ]]; then
    echo "Error: missing ORT pinning metadata for '$target_arch' in benchmarks/selection.json" >&2
    exit 1
  fi

  log "Building .deb packages for $target_arch ($deb_arch) inside $BASE_IMAGE (podman --arch $podman_arch)..."
  podman run --rm -i \
    --arch "$podman_arch" \
    --network=host \
    -v "$REPO_ROOT:/src:ro" \
    -v "$out_tmp:/out:rw" \
    -e "EXPECTED_ORT_SHA=$expected_ort_sha" \
    -e "ORT_WHL_URL=$ort_whl_url" \
    -e "ORT_WHL_SHA=$ort_whl_sha" \
    -e "PKG_VER=$PKG_VER" \
    -e "PKG_REL=$PKG_REL" \
    -e "DEB_ARCH=$deb_arch" \
    -e "PAM_LIBDIR=$pam_libdir" \
    "$BASE_IMAGE" \
    bash -s <<'CONTAINER_EOF'
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
export CARGO_TARGET_DIR=/tmp/cargo-target
export CARGO_HOME=/tmp/cargo-home
export RUSTUP_HOME=/tmp/rustup-home

echo "[container] Arch=$(uname -m) DEB_ARCH=$DEB_ARCH Installing Debian Bookworm build dependencies..."
apt-get update
apt-get install -y --no-install-recommends \
  curl ca-certificates build-essential pkg-config \
  libpam0g-dev libturbojpeg0-dev dpkg-dev python3 \
  cmake qt6-base-dev qt6-declarative-dev

echo "[container] Installing rustup stable toolchain (>= 1.85)..."
curl -fsSL https://sh.rustup.rs -o /tmp/rustup-init.sh
sh /tmp/rustup-init.sh -y --default-toolchain stable --profile minimal --no-modify-path
export PATH="$CARGO_HOME/bin:$PATH"
rustc --version
cargo --version

echo "[container] Copying clean source tree to /tmp/work..."
mkdir -p /tmp/work/benchmarks
cp -a /src/Cargo.toml /src/Cargo.lock /src/LICENSE /src/THIRD_PARTY_NOTICES.md /tmp/work/
cp -a /src/crates /src/onboarding /src/packaging /tmp/work/
cp -a /src/benchmarks/selection.json /tmp/work/benchmarks/selection.json
rm -rf /tmp/work/onboarding/build

echo "[container] Building Rust workspace release binaries..."
(cd /tmp/work && cargo build --release --workspace --locked)

echo "[container] Building Qt 6 miru-enroll..."
cmake -S /tmp/work/onboarding -B /tmp/onboarding-build -DCMAKE_BUILD_TYPE=Release
cmake --build /tmp/onboarding-build -j"$(nproc)"

echo "[container] Resolving and verifying libonnxruntime.so.1.32.0..."
mkdir -p /tmp/ort
ORT_FOUND=0
for search_dir in \
  /src/.cache/ort \
  /src/benchmarks/.venv/lib/python*/site-packages/onnxruntime/capi; do
  [[ -d "$search_dir" ]] || continue
  cand="$search_dir/libonnxruntime.so.1.32.0"
  if [[ -f "$cand" ]]; then
    got_sha="$(sha256sum "$cand" | awk '{print $1}')"
    if [[ "$got_sha" == "$EXPECTED_ORT_SHA" ]]; then
      cp -fL "$cand" /tmp/ort/libonnxruntime.so.1.32.0
      if [[ -f "$search_dir/libonnxruntime_providers_shared.so" ]]; then
        cp -fL "$search_dir/libonnxruntime_providers_shared.so" /tmp/ort/libonnxruntime_providers_shared.so
      fi
      ORT_FOUND=1
      break
    fi
  fi
done

if [[ "$ORT_FOUND" -eq 0 ]]; then
  echo "[container] Downloading pinned onnxruntime-1.32.0 wheel ($DEB_ARCH)..."
  curl -fsSL --retry 3 "$ORT_WHL_URL" -o /tmp/ort/ort.whl
  echo "${ORT_WHL_SHA}  /tmp/ort/ort.whl" | sha256sum -c -
  python3 - /tmp/ort/ort.whl /tmp/ort <<'PY'
import pathlib, shutil, sys, zipfile
whl = pathlib.Path(sys.argv[1])
out_dir = pathlib.Path(sys.argv[2])
with zipfile.ZipFile(whl) as zf:
    for member in ("onnxruntime/capi/libonnxruntime.so.1.32.0", "onnxruntime/capi/libonnxruntime_providers_shared.so"):
        if member in zf.namelist():
            dst = out_dir / pathlib.Path(member).name
            with zf.open(member) as src, dst.open("wb") as out:
                shutil.copyfileobj(src, out)
PY
fi

ACTUAL_ORT_SHA="$(sha256sum /tmp/ort/libonnxruntime.so.1.32.0 | awk '{print $1}')"
if [[ "$ACTUAL_ORT_SHA" != "$EXPECTED_ORT_SHA" ]]; then
  echo "Error: libonnxruntime.so.1.32.0 SHA-256 mismatch ($ACTUAL_ORT_SHA != $EXPECTED_ORT_SHA)" >&2
  exit 1
fi

echo "[container] Staging primary package miru_${PKG_VER}-${PKG_REL}_${DEB_ARCH}.deb..."
STAGE_MAIN="/tmp/pkg-miru"
rm -rf "$STAGE_MAIN"
mkdir -p "$STAGE_MAIN/DEBIAN"

install -Dm0755 /tmp/cargo-target/release/mirud "$STAGE_MAIN/usr/bin/mirud"
install -Dm0755 /tmp/cargo-target/release/miru "$STAGE_MAIN/usr/bin/miru"
install -Dm0755 /tmp/cargo-target/release/libpam_miru.so "$STAGE_MAIN/usr/lib/${PAM_LIBDIR}/security/pam_miru.so"

install -Dm0755 /tmp/ort/libonnxruntime.so.1.32.0 "$STAGE_MAIN/usr/lib/miru/libonnxruntime.so.1.32.0"
if [[ -f /tmp/ort/libonnxruntime_providers_shared.so ]]; then
  install -Dm0755 /tmp/ort/libonnxruntime_providers_shared.so "$STAGE_MAIN/usr/lib/miru/libonnxruntime_providers_shared.so"
fi
ln -sf libonnxruntime.so.1.32.0 "$STAGE_MAIN/usr/lib/miru/libonnxruntime.so"

install -Dm0644 /tmp/work/packaging/systemd/mirud.service "$STAGE_MAIN/usr/lib/systemd/system/mirud.service"
install -Dm0755 /tmp/work/packaging/systemd/miru-resume.sh "$STAGE_MAIN/usr/lib/systemd/system-sleep/miru-prewarm"

install -Dm0644 /tmp/work/benchmarks/selection.json "$STAGE_MAIN/usr/share/miru/selection.json"
install -Dm0644 /tmp/work/packaging/config/config.toml.template "$STAGE_MAIN/usr/share/miru/config.toml.template"
install -Dm0755 /tmp/work/packaging/config/render_config.py "$STAGE_MAIN/usr/share/miru/render_config.py"
install -Dm0755 /tmp/work/packaging/fetch-models.sh "$STAGE_MAIN/usr/share/miru/fetch-models.sh"
install -Dm0755 /tmp/work/packaging/switch-engine.sh "$STAGE_MAIN/usr/share/miru/switch-engine.sh"
install -Dm0644 /tmp/work/packaging/hypr/miru-lid.conf "$STAGE_MAIN/usr/share/miru/miru-lid.conf"
install -Dm0644 /tmp/work/packaging/pam/omarchy-lock-password "$STAGE_MAIN/usr/share/miru/pam/omarchy-lock-password"

for fname in FaceUnlockModel.js LockView.qml Service.qml; do
  install -Dm0644 "/tmp/work/packaging/chromeos-lock/$fname" "$STAGE_MAIN/usr/share/miru/chromeos-lock/$fname"
done

install -Dm0644 /tmp/work/packaging/indicator/miru-indicator.qml "$STAGE_MAIN/usr/share/miru/indicator/miru-indicator.qml"
install -Dm0755 /tmp/work/packaging/indicator/miru-indicator "$STAGE_MAIN/usr/share/miru/indicator/miru-indicator"
ln -sf /usr/share/miru/indicator/miru-indicator "$STAGE_MAIN/usr/bin/miru-indicator"

install -Dm0644 /tmp/work/LICENSE "$STAGE_MAIN/usr/share/doc/miru/LICENSE"
install -Dm0644 /tmp/work/THIRD_PARTY_NOTICES.md "$STAGE_MAIN/usr/share/doc/miru/THIRD_PARTY_NOTICES.md"

installed_kb_main="$(du -sk "$STAGE_MAIN/usr" | awk '{print $1}')"
sed -e "s/^Architecture: .*/Architecture: ${DEB_ARCH}/" \
    -e "s/^Version: .*/Version: ${PKG_VER}-${PKG_REL}/" \
    /tmp/work/packaging/deb/control > "$STAGE_MAIN/DEBIAN/control"
printf 'Installed-Size: %s\n' "$installed_kb_main" >> "$STAGE_MAIN/DEBIAN/control"
install -Dm0755 /tmp/work/packaging/deb/postinst "$STAGE_MAIN/DEBIAN/postinst"
install -Dm0755 /tmp/work/packaging/deb/prerm "$STAGE_MAIN/DEBIAN/prerm"
install -Dm0755 /tmp/work/packaging/deb/postrm "$STAGE_MAIN/DEBIAN/postrm"

MAIN_DEB="/out/miru_${PKG_VER}-${PKG_REL}_${DEB_ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE_MAIN" "$MAIN_DEB"

echo "[container] Staging companion package miru-enroll_${PKG_VER}-${PKG_REL}_${DEB_ARCH}.deb..."
STAGE_ENROLL="/tmp/pkg-miru-enroll"
rm -rf "$STAGE_ENROLL"
mkdir -p "$STAGE_ENROLL/DEBIAN"

install -Dm0755 /tmp/onboarding-build/miru-enroll "$STAGE_ENROLL/usr/bin/miru-enroll"
install -Dm0644 /tmp/work/LICENSE "$STAGE_ENROLL/usr/share/doc/miru-enroll/LICENSE"

installed_kb_enroll="$(du -sk "$STAGE_ENROLL/usr" | awk '{print $1}')"
sed -e "s/^Architecture: .*/Architecture: ${DEB_ARCH}/" \
    -e "s/^Version: .*/Version: ${PKG_VER}-${PKG_REL}/" \
    -e "s/miru (= [^)]*)/miru (= ${PKG_VER}-${PKG_REL})/" \
    /tmp/work/packaging/deb/control-enroll > "$STAGE_ENROLL/DEBIAN/control"
printf 'Installed-Size: %s\n' "$installed_kb_enroll" >> "$STAGE_ENROLL/DEBIAN/control"

ENROLL_DEB="/out/miru-enroll_${PKG_VER}-${PKG_REL}_${DEB_ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE_ENROLL" "$ENROLL_DEB"

echo "[container] Verifying .deb metadata, contents, and unstripped ORT SHA-256..."
dpkg-deb -I "$MAIN_DEB"
dpkg-deb -c "$MAIN_DEB"
dpkg-deb -I "$ENROLL_DEB"
dpkg-deb -c "$ENROLL_DEB"

PACKAGED_ORT_SHA="$(dpkg-deb --fsys-tarfile "$MAIN_DEB" | tar -xOf - ./usr/lib/miru/libonnxruntime.so.1.32.0 | sha256sum | awk '{print $1}')"
if [[ "$PACKAGED_ORT_SHA" != "$EXPECTED_ORT_SHA" ]]; then
  echo "Error: packaged libonnxruntime.so.1.32.0 SHA-256 mismatch ($PACKAGED_ORT_SHA != $EXPECTED_ORT_SHA)" >&2
  exit 1
fi
echo "[container] Verified packaged ORT SHA-256=$PACKAGED_ORT_SHA"
CONTAINER_EOF

  local main_base="miru_${PKG_VER}-${PKG_REL}_${deb_arch}.deb"
  local enroll_base="miru-enroll_${PKG_VER}-${PKG_REL}_${deb_arch}.deb"

  mkdir -p "$DIST_DIR"
  cp -f "$out_tmp/$main_base" "$DIST_DIR/$main_base"
  cp -f "$out_tmp/$enroll_base" "$DIST_DIR/$enroll_base"
  cp -f "$REPO_ROOT/packaging/quick-install.sh" "$DIST_DIR/install-miru.sh"
  chmod 0755 "$DIST_DIR/install-miru.sh"

  (
    cd "$DIST_DIR"
    sha256sum "$main_base" > "${main_base}.sha256"
    sha256sum "$enroll_base" > "${enroll_base}.sha256"
    sum_targets=()
    for f in *.pkg.tar.zst *.deb *.rpm install-miru.sh; do
      [[ -e "$f" ]] && sum_targets+=("$f")
    done
    sha256sum "${sum_targets[@]}" > SHA256SUMS.txt
    sha256sum -c "${main_base}.sha256"
    sha256sum -c "${enroll_base}.sha256"
    sha256sum -c SHA256SUMS.txt
  )

  log "Built and verified: $DIST_DIR/$main_base and $DIST_DIR/$enroll_base"
}

for arch in "${ARCHES[@]}"; do
  build_one_arch "$arch"
done
