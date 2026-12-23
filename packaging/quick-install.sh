#!/usr/bin/env bash
# Multi-distro 1-line installer for prebuilt Miru packages
# (Arch/CachyOS/Omarchy, Debian/Ubuntu/Linux Mint/Pop!_OS, Fedora, and NixOS guidance).
#
# Usage:
#   curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash
#   curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash -s -- --no-pam

set -euo pipefail

REPO_URL="${MIRU_REPO_URL:-https://github.com/Blizl/miru}"
REQUESTED_VERSION=""
NO_PAM=0
WITH_LOCK_INDICATOR=0
PAM_SERVICE=""
LOCAL_DIST=""
SKIP_MODELS=0

usage() {
  cat <<'EOF'
Usage: install-miru.sh [OPTIONS]

Options:
  --version <TAG>        Install a specific release tag (e.g. v0.3.3) instead of latest
  --local-dist <DIR>     Install from a local dist directory (offline/container testing)
  --pam-service <NAME>   Pass --service <NAME> to `miru setup-pam`
  --no-pam               Skip automatic `miru setup-pam` lock-screen wiring
  --skip-models          Skip downloading ONNX models into /var/lib/miru/models
  --with-lock-indicator  Confirm opt-in /usr/bin/miru-indicator scan pill readiness
  -h, --help             Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || { echo "Error: --version requires an argument" >&2; exit 2; }
      REQUESTED_VERSION="$2"
      shift 2
      ;;
    --local-dist)
      [[ $# -ge 2 ]] || { echo "Error: --local-dist requires an argument" >&2; exit 2; }
      LOCAL_DIST="$2"
      shift 2
      ;;
    --pam-service)
      [[ $# -ge 2 ]] || { echo "Error: --pam-service requires an argument" >&2; exit 2; }
      PAM_SERVICE="$2"
      shift 2
      ;;
    --no-pam)
      NO_PAM=1
      shift
      ;;
    --skip-models)
      SKIP_MODELS=1
      shift
      ;;
    --with-lock-indicator)
      WITH_LOCK_INDICATOR=1
      shift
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

log() { printf '[miru-install] %s\n' "$*"; }
warn() { printf '[miru-install][WARN] %s\n' "$*" >&2; }

run_root() {
  if [[ "$EUID" -eq 0 ]]; then
    "$@"
  else
    sudo "$@"
  fi
}

# 1. Architecture check
raw_arch="$(uname -m)"
case "$raw_arch" in
  x86_64|amd64)
    arch="x86_64"
    deb_arch="amd64"
    nix_system="x86_64-linux"
    ;;
  aarch64|arm64)
    arch="aarch64"
    deb_arch="arm64"
    nix_system="aarch64-linux"
    ;;
  *)
    echo "Error: Miru supports x86_64 and experimental aarch64 Linux only (detected: $raw_arch)." >&2
    exit 1
    ;;
esac

if [[ "$arch" == "aarch64" ]]; then
  printf '[miru-install][EXPERIMENTAL] Snapdragon / aarch64 Linux laptops and tablets (including Surface Pro 12) are EXPERIMENTAL.\n'
  printf '[miru-install][EXPERIMENTAL] Integrated MIPI/SoC cameras require runtime packages such as libcamera, libcamera-tools, v4l-utils, gst-plugin-libcamera (Arch/Omarchy) or libcamera-tools, gstreamer1.0-libcamera, v4l-utils (Debian/Ubuntu/Fedora).\n'
fi

# 2. Detect distribution
OS_ID=""
OS_ID_LIKE=""
OS_RELEASE_FILE="${MIRU_OS_RELEASE:-/etc/os-release}"
if [[ -r "$OS_RELEASE_FILE" ]]; then
  {
    IFS= read -r OS_ID || true
    IFS= read -r OS_ID_LIKE || true
  } < <(
    # Parse os-release in an isolated subshell so none of its keys
    # (e.g. VERSION, NAME, ID, VERSION_ID) can clobber script variables.
    (
      set +u
      # shellcheck disable=SC1090,SC1091
      . "$OS_RELEASE_FILE"
      printf '%s\n%s\n' "${ID:-}" "${ID_LIKE:-}"
    )
  )
fi

DISTRO_FAMILY=""
if [[ "$OS_ID" == "nixos" || -f /etc/NIXOS ]]; then
  DISTRO_FAMILY="nixos"
elif command -v pacman >/dev/null 2>&1 || [[ "$OS_ID" =~ ^(arch|omarchy|cachyos|endeavouros|manjaro)$ ]]; then
  DISTRO_FAMILY="arch"
elif command -v apt-get >/dev/null 2>&1 && command -v dpkg >/dev/null 2>&1; then
  DISTRO_FAMILY="deb"
elif command -v dnf >/dev/null 2>&1 && command -v rpm >/dev/null 2>&1; then
  DISTRO_FAMILY="rpm"
else
  echo "Error: unsupported distribution (ID=${OS_ID:-unknown}, ID_LIKE=${OS_ID_LIKE:-none})." >&2
  echo "Supported package managers: pacman (Arch/CachyOS/Omarchy), apt-get (Debian/Ubuntu/Mint/Pop!_OS), dnf (Fedora), or NixOS." >&2
  exit 1
fi

if [[ "$DISTRO_FAMILY" == "nixos" ]]; then
  exp_note=""
  if [[ "$arch" == "aarch64" ]]; then
    exp_note=$'[miru-install][EXPERIMENTAL] aarch64-linux laptop/tablet support (including Snapdragon / Surface Pro 12) is experimental.\n'
  fi
  cat <<EOF
[miru-install] Detected NixOS (${nix_system})!
[miru-install] NixOS uses declarative flake configuration instead of mutating /usr.
${exp_note}[miru-install] Add Miru to your system flake.nix:

  {
    inputs.miru.url = "github:Blizl/miru";

    outputs = { nixpkgs, miru, ... }: {
      nixosConfigurations.<host> = nixpkgs.lib.nixosSystem {
        system = "${nix_system}";
        modules = [
          miru.nixosModules.default
          {
            services.miru = {
              enable = true;
              # Optional: enableGui = true;
              # Optional: pamServices = [ "gdm-password" "hyprlock" "swaylock" ];
            };
          }
        ];
      };
    };
  }

Then run:
  sudo nixos-rebuild switch --flake .#<host>
  sudo /run/current-system/sw/share/miru/fetch-models.sh --dir /var/lib/miru/models
EOF
  exit 0
fi

if ! command -v sha256sum >/dev/null 2>&1; then
  echo "Error: required tool 'sha256sum' not found." >&2
  exit 1
fi
if [[ -z "$LOCAL_DIST" ]] && ! command -v curl >/dev/null 2>&1; then
  echo "Error: required tool 'curl' not found." >&2
  exit 1
fi

# 3. Resolve version / package names
print_arch_aarch64_source_instructions() {
  cat <<EOF
[miru-install][EXPERIMENTAL] Prebuilt Arch Linux ARM / Omarchy (aarch64) package is not published for this release.
[miru-install] Build and install natively from source on Arch ARM / Omarchy using makepkg or install.sh:

  git clone ${REPO_URL}.git
  cd miru
  # Ensure onnxruntime 1.32.0 aarch64 wheel is staged into .cache/ort or benchmarks/.venv, then either:
  ./packaging/arch/build-pkg.sh --arch aarch64 && sudo pacman -U dist/miru-bin-*-1-aarch64.pkg.tar.zst
  # or:
  sudo ./packaging/install.sh

[miru-install] For integrated MIPI cameras, install: sudo pacman -S --needed libcamera libcamera-tools v4l-utils gst-plugin-libcamera
EOF
}

resolve_local_version() {
  local dir="$1"
  local family="$2"
  local f base
  case "$family" in
    arch)
      f="$(find "$dir" -maxdepth 1 -name "miru-bin-*-1-${arch}.pkg.tar.zst" | sort -V | tail -n1 || true)"
      base="$(basename "$f")"
      if [[ "$base" =~ ^miru-bin-(.+)-1-${arch}\.pkg\.tar\.zst$ ]]; then
        printf '%s\n' "${BASH_REMATCH[1]}"
        return 0
      fi
      ;;
    deb)
      f="$(find "$dir" -maxdepth 1 -name "miru_*-1_${deb_arch}.deb" | sort -V | tail -n1 || true)"
      base="$(basename "$f")"
      if [[ "$base" =~ ^miru_(.+)-1_${deb_arch}\.deb$ ]]; then
        printf '%s\n' "${BASH_REMATCH[1]}"
        return 0
      fi
      ;;
    rpm)
      f="$(find "$dir" -maxdepth 1 -name "miru-*-1.${arch}.rpm" ! -name 'miru-enroll-*' | sort -V | tail -n1 || true)"
      base="$(basename "$f")"
      if [[ "$base" =~ ^miru-(.+)-1\.${arch}\.rpm$ ]]; then
        printf '%s\n' "${BASH_REMATCH[1]}"
        return 0
      fi
      ;;
  esac
  return 1
}

if [[ -n "$REQUESTED_VERSION" ]]; then
  TAG="v${REQUESTED_VERSION#v}"
elif [[ -n "$LOCAL_DIST" ]]; then
  if [[ ! -d "$LOCAL_DIST" ]]; then
    echo "Error: --local-dist directory not found: $LOCAL_DIST" >&2
    exit 1
  fi
  LOCAL_DIST="$(cd "$LOCAL_DIST" && pwd)"
  PKG_VER_FOUND="$(resolve_local_version "$LOCAL_DIST" "$DISTRO_FAMILY" || true)"
  if [[ -z "$PKG_VER_FOUND" ]]; then
    if [[ "$DISTRO_FAMILY" == "arch" && "$arch" == "aarch64" ]]; then
      print_arch_aarch64_source_instructions
      exit 0
    fi
    echo "Error: could not resolve Miru package version for '$DISTRO_FAMILY' ($arch) in $LOCAL_DIST" >&2
    exit 1
  fi
  TAG="v${PKG_VER_FOUND#v}"
else
  log "Resolving latest Miru release tag..."
  effective_url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "${REPO_URL%/}/releases/latest")"
  effective_url="${effective_url%/}"
  TAG="${effective_url##*/}"
fi

if [[ -z "$TAG" || "$TAG" == "latest" || "$TAG" == "releases" || ! "$TAG" =~ ^v?[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]; then
  echo "Error: could not resolve a valid release tag (got '$TAG'). Pass --version <tag> explicitly." >&2
  exit 1
fi

PKG_VER="${TAG#v}"
BASE_DL="${REPO_URL%/}/releases/download/${TAG}"

case "$DISTRO_FAMILY" in
  arch)
    PKG_FILE="miru-bin-${PKG_VER}-1-${arch}.pkg.tar.zst"
    ENROLL_FILE=""
    if [[ "$arch" == "aarch64" ]]; then
      if [[ -n "$LOCAL_DIST" ]]; then
        if [[ ! -f "${LOCAL_DIST}/${PKG_FILE}" ]]; then
          print_arch_aarch64_source_instructions
          exit 0
        fi
      elif ! curl -fsSLI "${BASE_DL}/${PKG_FILE}" >/dev/null 2>&1; then
        print_arch_aarch64_source_instructions
        exit 0
      fi
    fi
    ;;
  deb)
    PKG_FILE="miru_${PKG_VER}-1_${deb_arch}.deb"
    ENROLL_FILE="miru-enroll_${PKG_VER}-1_${deb_arch}.deb"
    ;;
  rpm)
    PKG_FILE="miru-${PKG_VER}-1.${arch}.rpm"
    ENROLL_FILE="miru-enroll-${PKG_VER}-1.${arch}.rpm"
    ;;
esac

TMP_DIR="$(mktemp -d)"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT

fetch_and_verify() {
  local fname="$1"
  local optional="${2:-0}"
  local sha_file="${fname}.sha256"

  if [[ -n "$LOCAL_DIST" ]]; then
    if [[ ! -f "${LOCAL_DIST}/${fname}" ]]; then
      [[ "$optional" -eq 1 ]] && return 1
      echo "Error: missing package ${LOCAL_DIST}/${fname}" >&2
      exit 1
    fi
    cp -f "${LOCAL_DIST}/${fname}" "${TMP_DIR}/${fname}"
    if [[ -f "${LOCAL_DIST}/${sha_file}" ]]; then
      cp -f "${LOCAL_DIST}/${sha_file}" "${TMP_DIR}/${sha_file}"
      (cd "$TMP_DIR" && sha256sum -c "$sha_file")
    elif [[ -f "${LOCAL_DIST}/SHA256SUMS.txt" ]] && grep -qE "[[:space:]]${fname}$" "${LOCAL_DIST}/SHA256SUMS.txt"; then
      grep -E "[[:space:]]${fname}$" "${LOCAL_DIST}/SHA256SUMS.txt" > "${TMP_DIR}/${sha_file}"
      (cd "$TMP_DIR" && sha256sum -c "$sha_file")
    else
      echo "Error: missing checksum (${sha_file} or SHA256SUMS.txt entry) in ${LOCAL_DIST}" >&2
      exit 1
    fi
    return 0
  fi

  log "Downloading ${fname} (${TAG})..."
  if ! curl -fL --retry 3 --progress-bar "${BASE_DL}/${fname}" -o "${TMP_DIR}/${fname}"; then
    [[ "$optional" -eq 1 ]] && return 1
    exit 1
  fi
  if ! curl -fsSL --retry 3 "${BASE_DL}/${sha_file}" -o "${TMP_DIR}/${sha_file}"; then
    [[ "$optional" -eq 1 ]] && return 1
    exit 1
  fi
  log "Verifying SHA-256 checksum for ${fname}..."
  (cd "$TMP_DIR" && sha256sum -c "$sha_file")
  return 0
}

# 4. Stage & verify package(s), then install with distro package manager
fetch_and_verify "$PKG_FILE" 0
HAS_ENROLL=0
if [[ -n "$ENROLL_FILE" ]] && fetch_and_verify "$ENROLL_FILE" 1; then
  HAS_ENROLL=1
fi

case "$DISTRO_FAMILY" in
  arch)
    log "Installing ${PKG_FILE} via pacman..."
    run_root pacman -U --noconfirm "${TMP_DIR}/${PKG_FILE}"
    ;;
  deb)
    log "Installing ${PKG_FILE} via apt-get..."
    run_root env DEBIAN_FRONTEND=noninteractive apt-get update
    run_root env DEBIAN_FRONTEND=noninteractive apt-get install -y "${TMP_DIR}/${PKG_FILE}"
    if [[ "$HAS_ENROLL" -eq 1 ]]; then
      if apt-cache show libqt6quickcontrols2-6 >/dev/null 2>&1; then
        log "Installing companion GUI ${ENROLL_FILE}..."
        if ! run_root env DEBIAN_FRONTEND=noninteractive apt-get install -y "${TMP_DIR}/${ENROLL_FILE}"; then
          warn "Could not install ${ENROLL_FILE} (Qt 6 dependencies unavailable); CLI 'miru enroll' remains ready."
        fi
      else
        log "Qt 6 runtime packages not in apt cache; skipping optional ${ENROLL_FILE}."
      fi
    fi
    ;;
  rpm)
    log "Installing ${PKG_FILE} via dnf..."
    run_root dnf install -y "${TMP_DIR}/${PKG_FILE}"
    if [[ "$HAS_ENROLL" -eq 1 ]]; then
      if dnf -q list qt6-qtdeclarative >/dev/null 2>&1; then
        log "Installing companion GUI ${ENROLL_FILE}..."
        if ! run_root dnf install -y "${TMP_DIR}/${ENROLL_FILE}"; then
          warn "Could not install ${ENROLL_FILE} (Qt 6 dependencies unavailable); CLI 'miru enroll' remains ready."
        fi
      fi
    fi
    ;;
esac

# 5. Download & SHA-256 verify the 8 ONNX models unless --skip-models
if [[ "$SKIP_MODELS" -eq 0 ]]; then
  log "Fetching & verifying ONNX models into /var/lib/miru/models..."
  run_root /usr/share/miru/fetch-models.sh --dir /var/lib/miru/models
else
  log "Skipping model fetch (--skip-models)."
fi

# 6. Ensure /etc/miru/config.toml exists with physical camera pin & arch-matched ORT SHA-256,
#    or migrate shipped models-v2 PAD SHA-256s/weights -> models-v3 on upgrade.
if [[ ! -f /etc/miru/config.toml ]]; then
  log "Rendering /etc/miru/config.toml (camera auto-pin + ORT SHA-256 for ${arch})..."
  run_root python3 /usr/share/miru/render_config.py \
    --selection /usr/share/miru/selection.json \
    --template /usr/share/miru/config.toml.template \
    --models-dir /var/lib/miru/models \
    --arch "$arch" \
    --output /etc/miru/config.toml
  run_root chmod 0644 /etc/miru/config.toml
elif [[ "$SKIP_MODELS" -eq 0 ]] && [[ -f /usr/share/miru/selection.json ]]; then
  run_root python3 - /etc/miru/config.toml /usr/share/miru/selection.json <<'PY'
import hashlib
import json
import os
import pathlib
import re
import sys
import tempfile
import tomllib

cfg_path = pathlib.Path(sys.argv[1])
sel_path = pathlib.Path(sys.argv[2])
raw = cfg_path.read_text(encoding="utf-8")
cfg = tomllib.loads(raw)
sel = json.loads(sel_path.read_text(encoding="utf-8"))

V2_SHAS = {
    "4b14edfaf8f8d64b5b643bf05e02f788ebc852c0927610f45017e52abb9d612c",
    "d9b5653cc9b2722b44a153eb21cced5a07bf4cba8df94c498ff6ec6a8a45d0ea",
}
sel_by_name = {}
for m in sel.get("pad", {}).get("models", []):
    name = str(m.get("name", ""))
    if name and not name.endswith(".onnx"):
        name += ".onnx"
    if name:
        sel_by_name[name] = (float(m.get("weight", 0.0)), str(m.get("sha256", "")))

existing_pad = cfg.get("pad", {}).get("models", [])
has_v2_sha = any(str(m.get("sha256", "")).lower() in V2_SHAS for m in existing_pad)
if not has_v2_sha:
    sys.exit(0)

models_dir = pathlib.Path(cfg.get("paths", {}).get("models_dir", "/var/lib/miru/models"))
for mname in ("convnext_tiny_liveness.onnx", "dinov2_small_liveness.onnx"):
    expected = sel_by_name.get(mname, (0.0, ""))[1].lower()
    p = models_dir / mname
    if not expected or not p.is_file():
        sys.exit(0)
    if hashlib.sha256(p.read_bytes()).hexdigest().lower() != expected:
        sys.exit(0)

lines = raw.splitlines()
out = []
cur_model = None
in_pad_model = False
in_attention = False
for line in lines:
    stripped = line.strip()
    if stripped.startswith("["):
        in_pad_model = stripped == "[[pad.models]]"
        in_attention = stripped == "[attention]"
        cur_model = None
        out.append(line)
        continue
    if in_pad_model:
        m_name = re.match(r'^(\s*name\s*=\s*")([^"]+)(".*)$', line)
        if m_name:
            cur_model = m_name.group(2)
            out.append(line)
            continue
        if cur_model in sel_by_name:
            new_w, new_sha = sel_by_name[cur_model]
            if re.match(r"^\s*weight\s*=", line):
                out.append(f"weight = {new_w:.4f}")
                continue
            if re.match(r"^\s*sha256\s*=", line) and new_sha:
                out.append(f'sha256 = "{new_sha}"')
                continue
    elif in_attention:
        m_eye = re.match(r"^\s*eye_open_threshold\s*=\s*0\.50?\s*$", line)
        if m_eye:
            eye_thr = float(sel.get("attention", {}).get("eye_open_threshold", 0.30))
            out.append(f"eye_open_threshold = {eye_thr:.2f}")
            continue
    out.append(line)

updated = "\n".join(out) + "\n"
tomllib.loads(updated)
fd, tmp_name = tempfile.mkstemp(prefix=".config.toml.miru.", dir=str(cfg_path.parent))
try:
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(updated)
        f.flush()
        os.fsync(f.fileno())
    os.chmod(tmp_name, 0o644)
    os.replace(tmp_name, cfg_path)
except Exception:
    try:
        os.unlink(tmp_name)
    except OSError:
        pass
    raise
print("[miru-install] Migrated /etc/miru/config.toml PAD ensemble from models-v2 -> models-v3.")
PY
fi

# 7. Enable & (re)start mirud.service when systemd is active
if [[ -d /run/systemd/system ]]; then
  run_root systemctl daemon-reload
  if [[ "$SKIP_MODELS" -eq 1 ]]; then
    log "Enabling mirud.service (skipping start because --skip-models was set)..."
    run_root systemctl enable mirud.service
  else
    log "Enabling and starting mirud.service..."
    run_root systemctl enable mirud.service
    run_root systemctl restart mirud.service
  fi
else
  warn "systemd is not running (/run/systemd/system absent); skipping systemctl enable/restart mirud.service."
fi

# 8. Wire lock-screen PAM unless --no-pam
PAM_WIRED=0
if [[ "$NO_PAM" -eq 0 ]]; then
  log "Wiring lock-screen PAM (miru setup-pam)..."
  if [[ -n "$PAM_SERVICE" ]]; then
    if run_root /usr/bin/miru setup-pam --service "$PAM_SERVICE"; then
      PAM_WIRED=1
    else
      warn "miru setup-pam --service $PAM_SERVICE failed."
    fi
  else
    if run_root /usr/bin/miru setup-pam; then
      PAM_WIRED=1
    else
      warn "miru setup-pam did not auto-wire a PAM file (pass: sudo miru setup-pam --service <name>)."
    fi
  fi
else
  log "Skipping PAM wiring (--no-pam). Run 'sudo miru setup-pam' later to enable lock-screen unlock."
fi

if [[ "$WITH_LOCK_INDICATOR" -eq 1 ]]; then
  log "Opt-in scan indicator ready at /usr/bin/miru-indicator (run 'miru-indicator &' or add to compositor autostart)."
fi

target_user="${SUDO_USER:-${USER:-$(id -un)}}"
printf -v quoted_user '%q' "$target_user"
log "Miru ${TAG} installed!"
if [[ "$arch" == "aarch64" ]]; then
  printf '[miru-install][EXPERIMENTAL] For integrated Snapdragon MIPI cameras, ensure camera tools are installed:\n'
  if [[ "$DISTRO_FAMILY" == "arch" ]]; then
    printf '  sudo pacman -S --needed libcamera libcamera-tools v4l-utils gst-plugin-libcamera\n'
  elif [[ "$DISTRO_FAMILY" == "deb" ]]; then
    printf '  sudo apt-get install -y libcamera-tools gstreamer1.0-libcamera v4l-utils\n'
  elif [[ "$DISTRO_FAMILY" == "rpm" ]]; then
    printf '  sudo dnf install -y libcamera libcamera-tools gstreamer1-plugins-bad-free pipewire-gstreamer v4l-utils\n'
  fi
fi
printf '\n'
printf 'Next steps:\n'
if [[ "$PAM_WIRED" -eq 1 ]]; then
  printf '  - Lock-screen PAM: wired into your existing lock screen (check with: miru status)\n'
elif [[ "$NO_PAM" -eq 1 ]]; then
  printf '  - Lock-screen PAM: skipped (--no-pam). Enable later with: sudo miru setup-pam\n'
else
  printf '  - Lock-screen PAM: not auto-wired. Enable with: sudo miru setup-pam --service <name>\n'
fi
if command -v miru-enroll >/dev/null 2>&1; then
  printf '  - Enroll your face: miru-enroll --user %s\n' "$quoted_user"
  printf '    (CLI alternative: sudo miru enroll --user %s)\n' "$quoted_user"
else
  printf '  - Enroll your face: sudo miru enroll --user %s\n' "$quoted_user"
fi
printf '  - Lock-screen unlock: wake your lock screen (or press Enter with an empty password\n'
printf '    field if prompted). Typing your password works anytime as an instant fallback.\n'
printf '  - Optional scan pill: miru-indicator &  (for desktops without a built-in ring)\n'
printf '  - Verify or undo: miru status  |  sudo miru unwire-pam\n'
