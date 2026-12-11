#!/usr/bin/env bash
# Build Fedora 42 .rpm packages (+ SELinux miru.pp) inside rootless podman.
# Outputs:
#   dist/miru-0.1.0-1.x86_64.rpm
#   dist/miru-enroll-0.1.0-1.x86_64.rpm
#   dist/*.sha256, dist/SHA256SUMS.txt, dist/install-miru.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DIST_DIR="$REPO_ROOT/dist"
PKG_VER="0.1.0"
PKG_REL="1"
RPM_ARCH="x86_64"
BASE_IMAGE="${MIRU_RPM_IMAGE:-quay.io/fedora/fedora:42}"
MIN_FREE_BYTES=$((10 * 1024 * 1024 * 1024))

log() { printf '[miru-rpm] %s\n' "$*"; }

# 1. Fail-closed disk budget check (>= 10 GiB free on /)
avail_bytes="$(df -PB1 / | awk 'NR==2 {print $4}')"
if [[ -z "$avail_bytes" ]] || (( avail_bytes < MIN_FREE_BYTES )); then
  echo "Error: insufficient free space on / (${avail_bytes:-0} bytes < 10 GiB)." >&2
  exit 1
fi
log "Disk check passed: $(numfmt --to=iec-i --suffix=B "$avail_bytes") free on /"

if ! command -v podman >/dev/null 2>&1; then
  echo "Error: podman is required to build Fedora RPM packages." >&2
  exit 1
fi

WORK_TMP="$(mktemp -d)"
OUT_TMP="$WORK_TMP/out"
mkdir -p "$OUT_TMP"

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

# 2. Extract expected ORT SHA-256 from benchmarks/selection.json
EXPECTED_ORT_SHA="$(python3 - "$REPO_ROOT/benchmarks/selection.json" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print(data.get("execution_provider", {}).get("ort_dylib_sha256", "").strip().lower())
PY
)"
if [[ -z "$EXPECTED_ORT_SHA" ]]; then
  echo "Error: ort_dylib_sha256 missing in benchmarks/selection.json" >&2
  exit 1
fi

log "Building .rpm packages + SELinux miru.pp inside $BASE_IMAGE (CARGO_TARGET_DIR=/tmp/cargo-target)..."
podman run --rm -i \
  --network=host \
  -v "$REPO_ROOT:/src:ro" \
  -v "$OUT_TMP:/out:rw" \
  -e "EXPECTED_ORT_SHA=$EXPECTED_ORT_SHA" \
  -e "PKG_VER=$PKG_VER" \
  -e "PKG_REL=$PKG_REL" \
  -e "RPM_ARCH=$RPM_ARCH" \
  "$BASE_IMAGE" \
  bash -s <<'CONTAINER_EOF'
set -euo pipefail
export CARGO_TARGET_DIR=/tmp/cargo-target
export CARGO_HOME=/tmp/cargo-home
export RUSTUP_HOME=/tmp/rustup-home

echo "[container] Installing Fedora 42 build dependencies..."
dnf install -y --setopt=install_weak_deps=False \
  rpm-build cpio gcc gcc-c++ make pkgconfig \
  curl ca-certificates python3 \
  pam-devel turbojpeg-devel \
  selinux-policy-devel policycoreutils checkpolicy \
  cmake qt6-qtbase-devel qt6-qtdeclarative-devel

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

echo "[container] Compiling SELinux policy module (miru.pp)..."
(cd /tmp/work/packaging/selinux && make -f /usr/share/selinux/devel/Makefile miru.pp)
test -s /tmp/work/packaging/selinux/miru.pp

RPM_ENROLL_FLAG="--with enroll"
echo "[container] Building Qt 6 miru-enroll..."
if cmake -S /tmp/work/onboarding -B /tmp/onboarding-build -DCMAKE_BUILD_TYPE=Release && \
   cmake --build /tmp/onboarding-build -j"$(nproc)"; then
  echo "[container] Qt 6 miru-enroll built cleanly."
else
  echo "[container][WARN] Qt 6 miru-enroll build failed; building main miru RPM without miru-enroll."
  RPM_ENROLL_FLAG="--without enroll"
fi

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
  ORT_WHL_URL="https://files.pythonhosted.org/packages/a3/81/55845186c20cba59f614991f4065dea148e48eeb9749893768c85ce64327/onnxruntime-1.32.0-cp312-cp312-manylinux_2_28_x86_64.whl"
  ORT_WHL_SHA="99e1074c4b2197accd5073052a465361be17b89c093b8ffb6e6bd8f986c52df8"
  echo "[container] Downloading pinned onnxruntime-1.32.0 wheel..."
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

echo "[container] Running rpmbuild -bb ..."
mkdir -p /tmp/rpmbuild/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
rpmbuild -bb \
  --define "_topdir /tmp/rpmbuild" \
  --define "_miru_srcdir /tmp/work" \
  --define "_miru_bindir /tmp/cargo-target/release" \
  --define "_miru_ortdir /tmp/ort" \
  --define "_miru_selinuxdir /tmp/work/packaging/selinux" \
  --define "_miru_enrolldir /tmp/onboarding-build" \
  $RPM_ENROLL_FLAG \
  /tmp/work/packaging/rpm/miru.spec

MAIN_RPM="/tmp/rpmbuild/RPMS/${RPM_ARCH}/miru-${PKG_VER}-${PKG_REL}.${RPM_ARCH}.rpm"
ENROLL_RPM="/tmp/rpmbuild/RPMS/${RPM_ARCH}/miru-enroll-${PKG_VER}-${PKG_REL}.${RPM_ARCH}.rpm"

cp -f "$MAIN_RPM" "/out/miru-${PKG_VER}-${PKG_REL}.${RPM_ARCH}.rpm"
if [[ -f "$ENROLL_RPM" ]]; then
  cp -f "$ENROLL_RPM" "/out/miru-enroll-${PKG_VER}-${PKG_REL}.${RPM_ARCH}.rpm"
fi

echo "[container] Verifying RPM metadata, file list, and unstripped ORT SHA-256..."
rpm -qip "$MAIN_RPM"
rpm -qlp "$MAIN_RPM"
if [[ -f "$ENROLL_RPM" ]]; then
  rpm -qip "$ENROLL_RPM"
  rpm -qlp "$ENROLL_RPM"
fi

PACKAGED_ORT_SHA="$(rpm2cpio "$MAIN_RPM" | cpio -i --to-stdout ./usr/lib/miru/libonnxruntime.so.1.32.0 2>/dev/null | sha256sum | awk '{print $1}')"
if [[ "$PACKAGED_ORT_SHA" != "$EXPECTED_ORT_SHA" ]]; then
  echo "Error: packaged libonnxruntime.so.1.32.0 SHA-256 mismatch ($PACKAGED_ORT_SHA != $EXPECTED_ORT_SHA)" >&2
  exit 1
fi
echo "[container] Verified packaged ORT SHA-256=$PACKAGED_ORT_SHA"
CONTAINER_EOF

MAIN_BASE="miru-${PKG_VER}-${PKG_REL}.${RPM_ARCH}.rpm"
ENROLL_BASE="miru-enroll-${PKG_VER}-${PKG_REL}.${RPM_ARCH}.rpm"

mkdir -p "$DIST_DIR"
cp -f "$OUT_TMP/$MAIN_BASE" "$DIST_DIR/$MAIN_BASE"
if [[ -f "$OUT_TMP/$ENROLL_BASE" ]]; then
  cp -f "$OUT_TMP/$ENROLL_BASE" "$DIST_DIR/$ENROLL_BASE"
fi
cp -f "$REPO_ROOT/packaging/quick-install.sh" "$DIST_DIR/install-miru.sh"
chmod 0755 "$DIST_DIR/install-miru.sh"

(
  cd "$DIST_DIR"
  sha256sum "$MAIN_BASE" > "${MAIN_BASE}.sha256"
  if [[ -f "$ENROLL_BASE" ]]; then
    sha256sum "$ENROLL_BASE" > "${ENROLL_BASE}.sha256"
  fi
  sum_targets=()
  for f in *.pkg.tar.zst *.deb *.rpm install-miru.sh; do
    [[ -e "$f" ]] && sum_targets+=("$f")
  done
  sha256sum "${sum_targets[@]}" > SHA256SUMS.txt
  sha256sum -c "${MAIN_BASE}.sha256"
  if [[ -f "$ENROLL_BASE" ]]; then
    sha256sum -c "${ENROLL_BASE}.sha256"
  fi
  sha256sum -c SHA256SUMS.txt
)

log "Built and verified: $DIST_DIR/$MAIN_BASE"
