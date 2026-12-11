#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DIST_DIR="$REPO_ROOT/dist"
SELECTION_PATH="$REPO_ROOT/benchmarks/selection.json"

log() { printf '[miru-pkg] %s\n' "$*"; }

# 1. Build Rust workspace release binaries (mirud, miru, libpam_miru.so)
log "Building Rust release binaries..."
(cd "$REPO_ROOT" && cargo build --release --workspace)

# 2. Build Qt Quick onboarding GUI (miru-enroll)
log "Building Qt 6 miru-enroll..."
cmake -S "$REPO_ROOT/onboarding" -B "$REPO_ROOT/onboarding/build" -DCMAKE_BUILD_TYPE=Release
cmake --build "$REPO_ROOT/onboarding/build" -j"$(nproc)"

# 3. Locate and verify libonnxruntime.so* against benchmarks/selection.json BEFORE makepkg
expected_ort_sha="$(python3 - "$SELECTION_PATH" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print(data.get("execution_provider", {}).get("ort_dylib_sha256", "").strip().lower())
PY
)"
if [[ -z "$expected_ort_sha" ]]; then
  echo "Error: ort_dylib_sha256 missing in $SELECTION_PATH" >&2
  exit 1
fi

ort_so=""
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
  echo "Error: could not locate libonnxruntime.so* matching ort_dylib_sha256=$expected_ort_sha" >&2
  exit 1
fi
log "Verified ONNX Runtime dylib: $ort_so (sha256=$expected_ort_sha)"

# 4. Build Arch package with makepkg in a clean temporary PKGDEST
WORK_TMP="$(mktemp -d)"
cleanup() {
  rm -rf "$WORK_TMP"
  rm -rf "$SCRIPT_DIR/pkg" "$SCRIPT_DIR/src"
}
trap cleanup EXIT

log "Running makepkg -f ..."
(
  cd "$SCRIPT_DIR"
  PKGDEST="$WORK_TMP" BUILDDIR="$WORK_TMP/build" makepkg -f --noconfirm
)

pkg_file="$(find "$WORK_TMP" -maxdepth 1 -name 'miru-bin-*-x86_64.pkg.tar.zst' | head -n1)"
if [[ -z "$pkg_file" || ! -f "$pkg_file" ]]; then
  echo "Error: makepkg did not produce miru-bin-*-x86_64.pkg.tar.zst" >&2
  exit 1
fi
pkg_base="$(basename "$pkg_file")"

# 5. Populate dist/ with package, .sha256, install-miru.sh, and SHA256SUMS.txt
mkdir -p "$DIST_DIR"
cp -f "$pkg_file" "$DIST_DIR/$pkg_base"
cp -f "$REPO_ROOT/packaging/quick-install.sh" "$DIST_DIR/install-miru.sh"
chmod 0755 "$DIST_DIR/install-miru.sh"

(
  cd "$DIST_DIR"
  sha256sum "$pkg_base" > "${pkg_base}.sha256"
  sha256sum "$pkg_base" "install-miru.sh" > SHA256SUMS.txt
)

# 6. Verify packaged artifact, SHA-256 checksums, and unstripped libonnxruntime.so inside archive
log "Verifying SHA-256 checksums in $DIST_DIR ..."
(
  cd "$DIST_DIR"
  sha256sum -c "${pkg_base}.sha256"
  sha256sum -c SHA256SUMS.txt
)

log "Listing package contents (pacman -Qlp)..."
pacman -Qlp "$DIST_DIR/$pkg_base"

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
log "Built and verified: $DIST_DIR/$pkg_base"
