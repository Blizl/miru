#!/usr/bin/env bash
# Fetch and SHA-256 verify ONLY the 8 default production ONNX models declared in
# benchmarks/selection.json (SCRFD-2.5G, ArcFace w600k_r50, MiniFASNetV2,
# MiniFASNetV1SE, DINOv2-v2.2 liveness [nguyenkhoa/dinov2_Liveness_detection_v2.2],
# ViT-Base liveness, Molkaatb-ViT INT8 liveness [Molkaatb/Liveness_Vit],
# and OCEC-M eyes-open; mobilevitv2_liveness.onnx has been removed).
#
# Usage:
#   ./packaging/fetch-models.sh                         # Download from release URL into ./models
#   ./packaging/fetch-models.sh --dir /path/to/models   # Custom destination directory
#   ./packaging/fetch-models.sh --bundle-release ./dist # Copy verified local models + SHA256SUMS.txt for GitHub Releases

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
if [[ -f "$SCRIPT_DIR/selection.json" ]]; then
  SELECTION_PATH="$SCRIPT_DIR/selection.json"
else
  SELECTION_PATH="$REPO_ROOT/benchmarks/selection.json"
fi
DEST_DIR="$REPO_ROOT/models"
BUNDLE_DIR=""

# Override via env when mirroring or hosting your own GitHub Release model pack.
# Example: MIRU_MODELS_URL="https://github.com/<owner>/<repo>/releases/download/models-v1"
MODELS_BASE_URL="${MIRU_MODELS_URL:-${FACEUNLOCK_MODELS_URL:-}}"

usage() {
  cat <<'EOF'
Usage: fetch-models.sh [OPTIONS]

Downloads and SHA-256 verifies the 8 default production ONNX models from
selection.json (SCRFD-2.5G, w600k_r50, MiniFASNetV2, MiniFASNetV1SE,
DINOv2-v2.2 liveness, ViT-Base liveness, Molkaatb-ViT INT8 liveness, OCEC-M eyes-open).

Options:
  --dir <PATH>             Destination directory (default: <repo>/models)
  --url <BASE_URL>         Base URL hosting the pre-exported .onnx release assets
                           (also configurable via MIRU_MODELS_URL / FACEUNLOCK_MODELS_URL)
  --bundle-release <DIR>   Collect verified local .onnx files + SHA256SUMS.txt
                           into <DIR> for uploading to a GitHub Release
  -h, --help               Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dir)
      DEST_DIR="$2"
      shift 2
      ;;
    --url)
      MODELS_BASE_URL="$2"
      shift 2
      ;;
    --bundle-release)
      BUNDLE_DIR="$2"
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

if [[ ! -f "$SELECTION_PATH" ]]; then
  echo "Error: missing $SELECTION_PATH" >&2
  exit 1
fi

list_models() {
  python3 - "$SELECTION_PATH" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
seen = set()
items = []
for section in ("detector", "recognizer", "attention"):
    s = data.get(section, {})
    if isinstance(s, dict) and s.get("model"):
        name = s["model"]
        if not name.endswith(".onnx"):
            name += ".onnx"
        items.append((name, s.get("sha256", ""), s.get("upstream_url", "")))
pad = data.get("pad", {})
if isinstance(pad, dict):
    for m in pad.get("models", []):
        if isinstance(m, dict) and m.get("name"):
            name = m["name"]
            if not name.endswith(".onnx"):
                name += ".onnx"
            items.append((name, m.get("sha256", ""), m.get("upstream_url", "")))
for name, sha, upstream in items:
    if name not in seen:
        seen.add(name)
        print(f"{name}\t{sha or '-'}\t{upstream or '-'}")
PY
}

find_local_verified() {
  local fname="$1"
  local expected_sha="$2"
  for candidate_dir in "$DEST_DIR" "$REPO_ROOT/models" "$REPO_ROOT/benchmarks/assets/models" "$REPO_ROOT/.cache/models" "/var/lib/miru/models" "/var/lib/faceunlock/models"; do
    local p="$candidate_dir/$fname"
    if [[ -f "$p" ]]; then
      if [[ -z "$expected_sha" ]]; then
        echo "$p"
        return 0
      fi
      local got
      got="$(sha256sum "$p" | awk '{print $1}')"
      if [[ "$got" == "$expected_sha" ]]; then
        echo "$p"
        return 0
      fi
    fi
  done
  return 1
}

download_and_verify() {
  local url="$1"
  local tmp="$2"
  local expected_sha="$3"
  local fname="$4"

  rm -f "$tmp"
  echo "[models] Downloading $fname from $url ..."
  if ! curl -fL --retry 3 --progress-bar "$url" -o "$tmp"; then
    rm -f "$tmp"
    return 1
  fi

  if [[ -n "$expected_sha" ]]; then
    local got
    got="$(sha256sum "$tmp" | awk '{print $1}')"
    if [[ "$got" != "$expected_sha" ]]; then
      rm -f "$tmp"
      echo "[models] SHA-256 mismatch for $fname from $url (expected $expected_sha, got $got)" >&2
      return 1
    fi
  fi
  return 0
}

if [[ -n "$BUNDLE_DIR" ]]; then
  mkdir -p "$BUNDLE_DIR"
  : > "$BUNDLE_DIR/SHA256SUMS.txt"
  while IFS=$'\t' read -r fname expected_sha _upstream_url; do
    [[ -n "$fname" ]] || continue
    [[ "$expected_sha" == "-" ]] && expected_sha=""
    src="$(find_local_verified "$fname" "$expected_sha" || true)"
    if [[ -z "$src" ]]; then
      echo "Error: verified $fname (sha256=$expected_sha) not found locally." >&2
      exit 1
    fi
    cp -f "$src" "$BUNDLE_DIR/$fname"
    printf '%s  %s\n' "$expected_sha" "$fname" >> "$BUNDLE_DIR/SHA256SUMS.txt"
    echo "[bundle] OK $fname ($(du -h "$BUNDLE_DIR/$fname" | awk '{print $1}'))"
  done < <(list_models)
  echo "[bundle] Ready to publish: gh release create models-v1 \"$BUNDLE_DIR\"/*"
  exit 0
fi

mkdir -p "$DEST_DIR"

# Auto-detect GitHub Release URL from git origin remote if MIRU_MODELS_URL / FACEUNLOCK_MODELS_URL is unset,
# falling back to the upstream Blizl/miru models-v1 release for packaged installs (no .git directory).
if [[ -z "$MODELS_BASE_URL" ]] && command -v git >/dev/null 2>&1; then
  origin_url="$(git -C "$REPO_ROOT" remote get-url origin 2>/dev/null || true)"
  if [[ "$origin_url" =~ github\.com[:/]([^/]+)/([^/.]+)(\.git)?$ ]]; then
    MODELS_BASE_URL="https://github.com/${BASH_REMATCH[1]}/${BASH_REMATCH[2]}/releases/download/models-v1"
  fi
fi
if [[ -z "$MODELS_BASE_URL" ]]; then
  MODELS_BASE_URL="https://github.com/Blizl/miru/releases/download/models-v1"
fi

missing=0
total_models=0
while IFS=$'\t' read -r fname expected_sha upstream_url; do
  [[ -n "$fname" ]] || continue
  [[ "$expected_sha" == "-" ]] && expected_sha=""
  [[ "$upstream_url" == "-" ]] && upstream_url=""
  total_models=$((total_models + 1))

  existing="$(find_local_verified "$fname" "$expected_sha" || true)"
  if [[ -n "$existing" ]]; then
    if [[ "$existing" != "$DEST_DIR/$fname" ]]; then
      cp -f "$existing" "$DEST_DIR/$fname"
    fi
    echo "[models] Verified local $fname"
    continue
  fi

  tmp="$DEST_DIR/.${fname}.part.$$"
  fetched=0

  if [[ -n "$MODELS_BASE_URL" ]]; then
    url="${MODELS_BASE_URL%/}/$fname"
    if download_and_verify "$url" "$tmp" "$expected_sha" "$fname"; then
      fetched=1
    else
      echo "[models] Primary release fetch failed for $fname ($url)" >&2
    fi
  fi

  if [[ "$fetched" -eq 0 && -n "$upstream_url" ]]; then
    echo "[models] Trying per-model upstream fallback for $fname ..."
    if download_and_verify "$upstream_url" "$tmp" "$expected_sha" "$fname"; then
      fetched=1
    else
      echo "[models] Upstream fallback failed for $fname ($upstream_url)" >&2
    fi
  fi

  if [[ "$fetched" -eq 0 ]]; then
    rm -f "$tmp"
    echo "[models] Missing $fname and could not fetch from release or upstream URL." >&2
    missing=1
    continue
  fi

  mv -f "$tmp" "$DEST_DIR/$fname"
  echo "[models] Verified $fname"
done < <(list_models)

if [[ "$missing" -ne 0 ]]; then
  echo "[models] One or more default models could not be fetched. Set MIRU_MODELS_URL / FACEUNLOCK_MODELS_URL to your release mirror or export locally via benchmarks/fetch_assets.py." >&2
  exit 1
fi

echo "[models] All $total_models default production models are verified in $DEST_DIR"
