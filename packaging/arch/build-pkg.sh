#!/usr/bin/env bash
# Build Arch Linux / Arch Linux ARM (Omarchy) miru-bin .pkg.tar.zst packages.
# Supports --arch <x86_64|aarch64|all> (default: host uname -m).
# When building aarch64 on x86_64 (or when makepkg is absent), builds inside
# rootless podman (--arch arm64) using docker.io/menci/archlinuxarm:latest.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DIST_DIR="$REPO_ROOT/dist"
SELECTION_PATH="$REPO_ROOT/benchmarks/selection.json"
REQ_ARCH="${MIRU_ARCH:-}"
ARCH_X86_IMAGE="${MIRU_ARCH_IMAGE:-docker.io/library/archlinux:latest}"
ARCH_ARM_IMAGE="${MIRU_ARCH_ARM_IMAGE:-docker.io/menci/archlinuxarm:latest}"
MIN_FREE_BYTES=$((10 * 1024 * 1024 * 1024))

usage() {
  cat <<'EOF'
Usage: build-pkg.sh [OPTIONS]

Options:
  --arch <x86_64|aarch64|all>  Target architecture (defaults to host uname -m)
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

normalize_arch() {
  case "$1" in
    x86_64|amd64) printf '%s' "x86_64" ;;
    aarch64|arm64) printf '%s' "aarch64" ;;
    *) printf '%s' "$1" ;;
  esac
}

HOST_ARCH="$(normalize_arch "$(uname -m)")"
if [[ -z "$REQ_ARCH" ]]; then
  ARCHES=("$HOST_ARCH")
else
  case "$REQ_ARCH" in
    x86_64|amd64) ARCHES=("x86_64") ;;
    aarch64|arm64) ARCHES=("aarch64") ;;
    all) ARCHES=("x86_64" "aarch64") ;;
    *)
      echo "Error: unsupported --arch '$REQ_ARCH' (expected x86_64, aarch64, or all)" >&2
      exit 2
      ;;
  esac
fi

log() { printf '[miru-pkg] %s\n' "$*"; }

USED_PODMAN=0
WORK_TMP="$(mktemp -d)"
cleanup() {
  local rc=$?
  if [[ "$USED_PODMAN" -eq 1 ]]; then
    log "Pruning podman build containers/images/volumes and temp files..."
    podman rm -af >/dev/null 2>&1 || true
    podman rmi -af >/dev/null 2>&1 || true
    podman system prune -af --volumes >/dev/null 2>&1 || true
  fi
  rm -rf "$WORK_TMP"
  rm -rf "$SCRIPT_DIR/pkg" "$SCRIPT_DIR/src"
  exit "$rc"
}
trap cleanup EXIT

extract_ort_meta() {
  local target_arch="$1"
  python3 - "$SELECTION_PATH" "$target_arch" <<'PY'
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
}

finalize_dist_pkg() {
  local pkg_file="$1"
  local expected_ort_sha="$2"
  local pkg_base
  pkg_base="$(basename "$pkg_file")"

  mkdir -p "$DIST_DIR"
  cp -f "$pkg_file" "$DIST_DIR/$pkg_base"
  cp -f "$REPO_ROOT/packaging/quick-install.sh" "$DIST_DIR/install-miru.sh"
  chmod 0755 "$DIST_DIR/install-miru.sh"

  (
    cd "$DIST_DIR"
    sha256sum "$pkg_base" > "${pkg_base}.sha256"
    sum_targets=()
    for f in *.pkg.tar.zst *.deb *.rpm install-miru.sh; do
      [[ -e "$f" ]] && sum_targets+=("$f")
    done
    sha256sum "${sum_targets[@]}" > SHA256SUMS.txt
    sha256sum -c "${pkg_base}.sha256"
    sha256sum -c SHA256SUMS.txt
  )

  if command -v pacman >/dev/null 2>&1 && command -v bsdtar >/dev/null 2>&1; then
    log "Listing package contents (pacman -Qlp)..."
    pacman -Qlp "$DIST_DIR/$pkg_base"

    local packaged_ort_entry packaged_ort_sha
    packaged_ort_entry="$(pacman -Qlp "$DIST_DIR/$pkg_base" | awk '{print $2}' | grep -E '^/usr/lib/miru/libonnxruntime\.so\.' | head -n1)"
    if [[ -z "$packaged_ort_entry" ]]; then
      echo "Error: versioned /usr/lib/miru/libonnxruntime.so.* missing from package" >&2
      exit 1
    fi
    packaged_ort_sha="$(bsdtar -xOf "$DIST_DIR/$pkg_base" "${packaged_ort_entry#/}" | sha256sum | awk '{print $1}')"
    if [[ "$packaged_ort_sha" != "$expected_ort_sha" ]]; then
      echo "Error: packaged $packaged_ort_entry SHA-256 mismatch ($packaged_ort_sha != $expected_ort_sha)" >&2
      exit 1
    fi
    log "Verified packaged $packaged_ort_entry matches ort_dylib_sha256=$expected_ort_sha"
  fi
  log "Built and verified: $DIST_DIR/$pkg_base"
}

build_native() {
  local target_arch="$1"
  local expected_ort_sha="$2"

  # 1. Build Rust workspace release binaries (mirud, miru, libpam_miru.so)
  log "Building Rust release binaries ($target_arch)..."
  (cd "$REPO_ROOT" && cargo build --release --workspace)

  # 2. Build Qt Quick onboarding GUI (miru-enroll)
  log "Building Qt 6 miru-enroll ($target_arch)..."
  cmake -S "$REPO_ROOT/onboarding" -B "$REPO_ROOT/onboarding/build" -DCMAKE_BUILD_TYPE=Release
  cmake --build "$REPO_ROOT/onboarding/build" -j"$(nproc)"

  # 3. Locate and verify libonnxruntime.so* against benchmarks/selection.json BEFORE makepkg
  local ort_so=""
  for search_dir in \
    "$REPO_ROOT/target/release" \
    "$REPO_ROOT/.cache/ort" \
    "$REPO_ROOT"/benchmarks/.venv/lib/python*/site-packages/onnxruntime/capi; do
    [[ -d "$search_dir" ]] || continue
    while IFS= read -r -d '' cand; do
      actual_sha="$(sha256sum "$cand" | awk '{print $1}')"
      if [[ "$actual_sha" == "$expected_ort_sha" ]]; then
        ort_so="$cand"
        break 2
      fi
    done < <(find "$search_dir" -maxdepth 1 \( -type f -o -type l \) -name 'libonnxruntime.so*' -print0)
  done

  if [[ -z "$ort_so" ]]; then
    echo "Error: could not locate libonnxruntime.so* matching ort_dylib_sha256=$expected_ort_sha for $target_arch" >&2
    exit 1
  fi
  log "Verified ONNX Runtime dylib: $ort_so (sha256=$expected_ort_sha)"

  # 4. Build Arch package with makepkg in a clean temporary PKGDEST
  local out_tmp="$WORK_TMP/native-$target_arch"
  mkdir -p "$out_tmp/build"
  log "Running makepkg -f ..."
  (
    cd "$SCRIPT_DIR"
    PKGEXT=.pkg.tar.zst PKGDEST="$out_tmp" BUILDDIR="$out_tmp/build" makepkg -f --noconfirm
  )

  local pkg_file
  pkg_file="$(find "$out_tmp" -maxdepth 1 -name "miru-bin-*-${target_arch}.pkg.tar.zst" | head -n1)"
  if [[ -z "$pkg_file" || ! -f "$pkg_file" ]]; then
    echo "Error: makepkg did not produce miru-bin-*-${target_arch}.pkg.tar.zst" >&2
    exit 1
  fi

  finalize_dist_pkg "$pkg_file" "$expected_ort_sha"
}

build_in_podman() {
  local target_arch="$1"
  local expected_ort_sha="$2"
  local ort_whl_url="$3"
  local ort_whl_sha="$4"

  local avail_bytes
  avail_bytes="$(df -PB1 / | awk 'NR==2 {print $4}')"
  if [[ -z "$avail_bytes" ]] || (( avail_bytes < MIN_FREE_BYTES )); then
    echo "Error: insufficient free space on / (${avail_bytes:-0} bytes < 10 GiB)." >&2
    exit 1
  fi
  log "Disk check passed: $(numfmt --to=iec-i --suffix=B "$avail_bytes") free on /"

  if ! command -v podman >/dev/null 2>&1; then
    echo "Error: podman is required to build $target_arch Arch packages on $HOST_ARCH." >&2
    exit 1
  fi

  local podman_arch base_image
  case "$target_arch" in
    x86_64)
      podman_arch="amd64"
      base_image="$ARCH_X86_IMAGE"
      ;;
    aarch64)
      podman_arch="arm64"
      base_image="$ARCH_ARM_IMAGE"
      log "[EXPERIMENTAL] Building Arch Linux ARM / Omarchy (aarch64) package inside $base_image..."
      ;;
  esac

  local out_tmp="$WORK_TMP/out-$target_arch"
  mkdir -p "$out_tmp"
  USED_PODMAN=1

  log "Building Arch package ($target_arch) inside $base_image (podman --arch $podman_arch)..."
  podman run --rm -i \
    --arch "$podman_arch" \
    --network=host \
    -v "$REPO_ROOT:/src:ro" \
    -v "$out_tmp:/out:rw" \
    -e "EXPECTED_ORT_SHA=$expected_ort_sha" \
    -e "ORT_WHL_URL=$ort_whl_url" \
    -e "ORT_WHL_SHA=$ort_whl_sha" \
    -e "TARGET_ARCH=$target_arch" \
    "$base_image" \
    bash -s <<'CONTAINER_EOF'
set -euo pipefail

echo "[container] Arch=$(uname -m) Initializing pacman & installing Arch build dependencies..."
grep -q '^DisableSandbox' /etc/pacman.conf || sed -i '/^\[options\]/a DisableSandbox' /etc/pacman.conf
if [[ ! -d /etc/pacman.d/gnupg/private-keys-v1.d ]] || ! pacman -Sy --noconfirm >/dev/null 2>&1; then
  pacman-key --init
  if [[ "$(uname -m)" == "aarch64" ]]; then
    pacman-key --populate archlinuxarm
  else
    pacman-key --populate archlinux
  fi
fi

pacman -Syu --noconfirm --needed \
  base-devel rust clang lld cmake \
  qt6-base qt6-declarative libjpeg-turbo pam \
  python curl unzip zstd

echo "[container] Copying clean source tree to /tmp/work..."
mkdir -p /tmp/work/benchmarks /tmp/work/.cache/ort
cp -a /src/Cargo.toml /src/Cargo.lock /src/LICENSE /src/THIRD_PARTY_NOTICES.md /tmp/work/
cp -a /src/crates /src/onboarding /src/packaging /tmp/work/
cp -a /src/benchmarks/selection.json /tmp/work/benchmarks/selection.json
rm -rf /tmp/work/onboarding/build /tmp/work/target

echo "[container] Building Rust workspace release binaries..."
(cd /tmp/work && cargo build --release --workspace --locked)

echo "[container] Building Qt 6 miru-enroll..."
cmake -S /tmp/work/onboarding -B /tmp/work/onboarding/build -DCMAKE_BUILD_TYPE=Release
cmake --build /tmp/work/onboarding/build -j"$(nproc)"

echo "[container] Resolving and verifying libonnxruntime.so.1.32.0..."
ORT_FOUND=0
for search_dir in \
  /src/.cache/ort \
  /src/benchmarks/.venv/lib/python*/site-packages/onnxruntime/capi; do
  [[ -d "$search_dir" ]] || continue
  cand="$search_dir/libonnxruntime.so.1.32.0"
  if [[ -f "$cand" ]]; then
    got_sha="$(sha256sum "$cand" | awk '{print $1}')"
    if [[ "$got_sha" == "$EXPECTED_ORT_SHA" ]]; then
      cp -fL "$cand" /tmp/work/.cache/ort/libonnxruntime.so.1.32.0
      if [[ -f "$search_dir/libonnxruntime_providers_shared.so" ]]; then
        cp -fL "$search_dir/libonnxruntime_providers_shared.so" /tmp/work/.cache/ort/libonnxruntime_providers_shared.so
      fi
      ORT_FOUND=1
      break
    fi
  fi
done

if [[ "$ORT_FOUND" -eq 0 ]]; then
  echo "[container] Downloading pinned onnxruntime-1.32.0 wheel ($TARGET_ARCH)..."
  curl -fsSL --retry 3 "$ORT_WHL_URL" -o /tmp/ort.whl
  echo "${ORT_WHL_SHA}  /tmp/ort.whl" | sha256sum -c -
  python3 - /tmp/ort.whl /tmp/work/.cache/ort <<'PY'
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

ACTUAL_ORT_SHA="$(sha256sum /tmp/work/.cache/ort/libonnxruntime.so.1.32.0 | awk '{print $1}')"
if [[ "$ACTUAL_ORT_SHA" != "$EXPECTED_ORT_SHA" ]]; then
  echo "Error: libonnxruntime.so.1.32.0 SHA-256 mismatch ($ACTUAL_ORT_SHA != $EXPECTED_ORT_SHA)" >&2
  exit 1
fi

echo "[container] Building package via makepkg as unprivileged builder..."
id builder >/dev/null 2>&1 || useradd -m -s /bin/bash builder
mkdir -p /tmp/makepkg-build /tmp/pkg-out
chown -R builder:builder /tmp/work /tmp/makepkg-build /tmp/pkg-out
su -s /bin/bash builder -c 'cd /tmp/work/packaging/arch && PKGEXT=.pkg.tar.zst PKGDEST=/tmp/pkg-out BUILDDIR=/tmp/makepkg-build makepkg -f --noconfirm'

PKG_OUT="$(find /tmp/pkg-out -maxdepth 1 -name "miru-bin-*-${TARGET_ARCH}.pkg.tar.zst" | head -n1)"
if [[ -z "$PKG_OUT" || ! -f "$PKG_OUT" ]]; then
  echo "Error: makepkg did not produce miru-bin-*-${TARGET_ARCH}.pkg.tar.zst" >&2
  exit 1
fi
cp -f "$PKG_OUT" "/out/$(basename "$PKG_OUT")"

echo "[container] Verifying package contents and unstripped ORT SHA-256..."
pacman -Qlp "$PKG_OUT"
PACKAGED_ORT_ENTRY="$(pacman -Qlp "$PKG_OUT" | awk '{print $2}' | grep -E '^/usr/lib/miru/libonnxruntime\.so\.' | head -n1)"
if [[ -z "$PACKAGED_ORT_ENTRY" ]]; then
  echo "Error: versioned /usr/lib/miru/libonnxruntime.so.* missing from package" >&2
  exit 1
fi
PACKAGED_ORT_SHA="$(bsdtar -xOf "$PKG_OUT" "${PACKAGED_ORT_ENTRY#/}" | sha256sum | awk '{print $1}')"
if [[ "$PACKAGED_ORT_SHA" != "$EXPECTED_ORT_SHA" ]]; then
  echo "Error: packaged $PACKAGED_ORT_ENTRY SHA-256 mismatch ($PACKAGED_ORT_SHA != $EXPECTED_ORT_SHA)" >&2
  exit 1
fi
echo "[container] Verified packaged $PACKAGED_ORT_ENTRY SHA-256=$PACKAGED_ORT_SHA"
CONTAINER_EOF

  local pkg_file
  pkg_file="$(find "$out_tmp" -maxdepth 1 -name "miru-bin-*-${target_arch}.pkg.tar.zst" | head -n1)"
  if [[ -z "$pkg_file" || ! -f "$pkg_file" ]]; then
    echo "Error: container build did not produce miru-bin-*-${target_arch}.pkg.tar.zst" >&2
    exit 1
  fi

  finalize_dist_pkg "$pkg_file" "$expected_ort_sha"
}

for target_arch in "${ARCHES[@]}"; do
  if [[ "$target_arch" != "x86_64" && "$target_arch" != "aarch64" ]]; then
    echo "Error: unsupported architecture '$target_arch' (expected x86_64 or aarch64)" >&2
    exit 2
  fi

  {
    IFS= read -r expected_ort_sha
    IFS= read -r ort_whl_url
    IFS= read -r ort_whl_sha
  } < <(extract_ort_meta "$target_arch")

  if [[ -z "$expected_ort_sha" || -z "$ort_whl_url" || -z "$ort_whl_sha" ]]; then
    echo "Error: missing ORT pinning metadata for '$target_arch' in $SELECTION_PATH" >&2
    exit 1
  fi

  if [[ "$target_arch" == "$HOST_ARCH" ]] && command -v makepkg >/dev/null 2>&1 && [[ "${MIRU_FORCE_CONTAINER:-0}" != "1" ]]; then
    build_native "$target_arch" "$expected_ort_sha"
  else
    build_in_podman "$target_arch" "$expected_ort_sha" "$ort_whl_url" "$ort_whl_sha"
  fi
done
