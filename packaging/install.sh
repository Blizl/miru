#!/usr/bin/env bash
# Miru installer: supports live root installation across Linux distributions
# (Omarchy stock lock, ChromeOS Lock, Hyprlock, Swaylock, COSMIC, Cinnamon, GDM, SDDM, KDE, LightDM)
# as well as staged (--stage-dir) and --dry-run testing.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

STAGE_DIR=""
DRY_RUN=0
NO_BUILD=0
ASSUME_YES=0
WITH_CHROMEOS_LOCK="auto"
WITH_LOCK_INDICATOR=0
PAM_SERVICE=""
TARGET_USER="${SUDO_USER:-$(id -un)}"

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --stage-dir <DIR>      Stage all installed files under <DIR> instead of /
                         (does not touch live host services, /etc, or /usr)
  --dry-run              Print planned actions without writing files
  --no-build             Skip cargo/cmake release build (expect binaries already built)
  --yes                  Non-interactive (stop conflicting daemons if active)
  --user <USER>          Target desktop user (default: $SUDO_USER or current user)
  --pam-service <NAME>   PAM service in /etc/pam.d/ to wire (default: auto-detect
                         omarchy-lock-password, hyprlock, swaylock, cosmic-greeter,
                         cinnamon-screensaver, gdm-password, sddm, kde, lightdm)
  --with-chromeos-lock   Force-install ChromeOS Lock plugin integration
  --no-chromeos-lock     Skip ChromeOS Lock plugin integration
  --with-lock-indicator  Install /usr/bin/miru-indicator opt-in scan indicator
  -h, --help             Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --stage-dir)
      STAGE_DIR="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --no-build)
      NO_BUILD=1
      shift
      ;;
    --yes|-y)
      ASSUME_YES=1
      shift
      ;;
    --user)
      TARGET_USER="$2"
      shift 2
      ;;
    --pam-service)
      PAM_SERVICE="$2"
      shift 2
      ;;
    --with-chromeos-lock)
      WITH_CHROMEOS_LOCK="yes"
      shift
      ;;
    --no-chromeos-lock)
      WITH_CHROMEOS_LOCK="no"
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

IS_LIVE=1
if [[ -n "$STAGE_DIR" ]]; then
  IS_LIVE=0
  STAGE_DIR="${STAGE_DIR%/}"
fi

if [[ "$IS_LIVE" -eq 1 && "$DRY_RUN" -eq 0 && "$EUID" -ne 0 ]]; then
  echo "Error: live installation requires root (use sudo/pkexec, or pass --stage-dir / --dry-run)." >&2
  exit 1
fi

TARGET_HOME="$(getent passwd "$TARGET_USER" 2>/dev/null | cut -d: -f6 || true)"
if [[ -z "$TARGET_HOME" ]]; then
  TARGET_HOME="${HOME:-/home/$TARGET_USER}"
fi

log() { printf '[miru-install] %s\n' "$*"; }
warn() { printf '[miru-install][WARN] %s\n' "$*" >&2; }

stage_path() {
  local abs_path="$1"
  if [[ "$IS_LIVE" -eq 1 ]]; then
    printf '%s' "$abs_path"
  else
    printf '%s%s' "$STAGE_DIR" "$abs_path"
  fi
}

run_cmd() {
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '[dry-run] %s\n' "$*"
  else
    "$@"
  fi
}

make_dir() {
  local mode="$1"
  local dir="$2"
  run_cmd install -d -m "$mode" "$dir"
}

install_file() {
  local mode="$1"
  local src="$2"
  local dst="$3"
  run_cmd install -D -m "$mode" "$src" "$dst"
}

detect_pam_security_dir() {
  local host_arch
  host_arch="$(uname -m)"
  if [[ "$host_arch" == "aarch64" || "$host_arch" == "arm64" ]] && [[ -d /usr/lib/aarch64-linux-gnu/security ]]; then
    printf '%s' "/usr/lib/aarch64-linux-gnu/security"
  elif [[ -d /usr/lib/x86_64-linux-gnu/security ]]; then
    printf '%s' "/usr/lib/x86_64-linux-gnu/security"
  elif [[ -d /usr/lib/aarch64-linux-gnu/security ]]; then
    printf '%s' "/usr/lib/aarch64-linux-gnu/security"
  elif [[ ! -L /usr/lib64 && -d /usr/lib64/security ]]; then
    printf '%s' "/usr/lib64/security"
  else
    printf '%s' "/usr/lib/security"
  fi
}

detect_pam_service() {
  if [[ -n "$PAM_SERVICE" ]]; then
    printf '%s' "$PAM_SERVICE"
    return 0
  fi
  for svc in omarchy-lock-password hyprlock swaylock cosmic-greeter cinnamon-screensaver gdm-password sddm kde lightdm; do
    if [[ -f "/etc/pam.d/$svc" ]]; then
      printf '%s' "$svc"
      return 0
    fi
  done
  printf '%s' "omarchy-lock-password"
}

inject_pam_miru() {
  local pam_file="$1"
  local tmp
  tmp="$(mktemp)"
  python3 - "$pam_file" "$tmp" <<'PY'
import pathlib, re, sys
src = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
lines = src.splitlines()
filtered = [
    ln for ln in lines
    if not re.search(r"\bpam_(miru|faceunlock|glance)\.so\b", ln)
]
miru_line = "auth       sufficient                  pam_miru.so"
out = []
inserted = False

has_common_auth = any(re.match(r"^\s*@include\s+common-auth\b", ln) for ln in filtered)
if has_common_auth:
    for ln in filtered:
        if not inserted and re.match(r"^\s*@include\s+common-auth\b", ln):
            out.append(miru_line)
            inserted = True
        out.append(ln)
else:
    for ln in filtered:
        out.append(ln)
        if not inserted and ln.strip().startswith("#%PAM"):
            out.append(miru_line)
            inserted = True
    if not inserted:
        out.insert(0, miru_line)

pathlib.Path(sys.argv[2]).write_text("\n".join(out) + "\n", encoding="utf-8")
PY
  install -D -m 0644 "$tmp" "$pam_file"
  rm -f "$tmp"
}

HOST_ARCH="$(uname -m)"
if [[ "$HOST_ARCH" == "arm64" ]]; then
  HOST_ARCH="aarch64"
fi
if [[ "$HOST_ARCH" == "aarch64" ]]; then
  printf '[miru-install][EXPERIMENTAL] Snapdragon / aarch64 Linux laptops and tablets (including Surface Pro 12) are EXPERIMENTAL.\n'
  printf '[miru-install][EXPERIMENTAL] Integrated MIPI/SoC cameras require libcamera-tools (cam), gstreamer1.0-libcamera (or pipewire-gstreamer), and v4l-utils.\n'
fi

PAM_SECURITY_DIR="$(detect_pam_security_dir)"
log "Repo root: $REPO_ROOT"
log "Stage root: ${STAGE_DIR:-/}"
log "Host arch: $HOST_ARCH"
log "PAM security dir: $PAM_SECURITY_DIR"
log "Target user: $TARGET_USER (home: $TARGET_HOME)"

# 0. Optional build
if [[ "$NO_BUILD" -eq 0 ]]; then
  if [[ "$DRY_RUN" -eq 1 ]]; then
    echo "[dry-run] cargo build --release --workspace"
    echo "[dry-run] cmake --build $REPO_ROOT/onboarding/build"
  else
    log "Building Rust release binaries..."
    (cd "$REPO_ROOT" && cargo build --release --workspace)
    if [[ -f "$REPO_ROOT/onboarding/CMakeLists.txt" ]] && command -v cmake >/dev/null 2>&1; then
      log "Building native Qt Quick onboarding app (miru-enroll)..."
      cmake -S "$REPO_ROOT/onboarding" -B "$REPO_ROOT/onboarding/build" -DCMAKE_BUILD_TYPE=Release
      cmake --build "$REPO_ROOT/onboarding/build" -j"$(nproc)"
    fi
  fi
fi

# 1. Stage binaries & PAM module
BUILD_DIR="$REPO_ROOT/target/release"
for b in mirud miru libpam_miru.so; do
  if [[ -f "$BUILD_DIR/$b" ]]; then
    case "$b" in
      mirud) install_file 0755 "$BUILD_DIR/$b" "$(stage_path /usr/bin/mirud)" ;;
      miru) install_file 0755 "$BUILD_DIR/$b" "$(stage_path /usr/bin/miru)" ;;
      libpam_miru.so) install_file 0755 "$BUILD_DIR/$b" "$(stage_path "$PAM_SECURITY_DIR/pam_miru.so")" ;;
    esac
  else
    if [[ "$IS_LIVE" -eq 1 && "$DRY_RUN" -eq 0 ]]; then
      echo "Error: required binary $BUILD_DIR/$b not found." >&2
      exit 1
    else
      warn "Binary $BUILD_DIR/$b not present yet; skipping copy in non-live/dry-run mode."
    fi
  fi
done

ENROLL_GUI_BIN="$REPO_ROOT/onboarding/build/miru-enroll"
if [[ -f "$ENROLL_GUI_BIN" ]]; then
  install_file 0755 "$ENROLL_GUI_BIN" "$(stage_path /usr/bin/miru-enroll)"
fi

# 2. Stage ONNX Runtime shared libraries into <stage>/usr/lib/miru/
LIB_DST="$(stage_path /usr/lib/miru)"
make_dir 0755 "$LIB_DST"
RUNTIME_LIBS_FOUND=0
HAS_ORT_UNVERSIONED=0
ORT_VERSIONED_LIBS=()
for search_dir in \
  "$REPO_ROOT/.cache/ort" \
  "$REPO_ROOT/.cache/openvino" \
  "$REPO_ROOT"/benchmarks/.venv/lib/python*/site-packages/onnxruntime/capi \
  "$REPO_ROOT"/benchmarks/.venv/lib/python*/site-packages/openvino/libs \
  /usr/lib/faceunlock; do
  if [[ -d "$search_dir" ]]; then
    while IFS= read -r -d '' libfile; do
      RUNTIME_LIBS_FOUND=1
      lib_base="$(basename "$libfile")"
      install_file 0755 "$libfile" "$LIB_DST/$lib_base"
      if [[ "$lib_base" == "libonnxruntime.so" ]]; then
        HAS_ORT_UNVERSIONED=1
      elif [[ "$lib_base" == libonnxruntime.so.* && "$lib_base" != *.so ]]; then
        ORT_VERSIONED_LIBS+=("$lib_base")
      fi
    done < <(find "$search_dir" -maxdepth 1 \( -type f -o -type l \) \( -name 'libonnxruntime*.so*' -o -name 'libopenvino*.so*' -o -name 'libtbb*.so*' \) -print0 2>/dev/null)
    [[ "$RUNTIME_LIBS_FOUND" -eq 1 ]] && break
  fi
done
if [[ "$RUNTIME_LIBS_FOUND" -eq 1 ]]; then
  ort_ver=""
  if [[ -d "$LIB_DST" && "$DRY_RUN" -eq 0 ]]; then
    ort_ver="$(find "$LIB_DST" -maxdepth 1 -name 'libonnxruntime.so.*' ! -name '*.so' | sort -V | tail -n1 || true)"
    [[ -n "$ort_ver" ]] && ort_ver="$(basename "$ort_ver")"
  elif [[ "${#ORT_VERSIONED_LIBS[@]}" -gt 0 ]]; then
    ort_ver="$(printf '%s\n' "${ORT_VERSIONED_LIBS[@]}" | sort -V | tail -n1 || true)"
  fi
  if [[ -n "$ort_ver" && "$HAS_ORT_UNVERSIONED" -eq 0 ]]; then
    run_cmd ln -sf "$ort_ver" "$LIB_DST/libonnxruntime.so"
  fi
fi

# 3. Create runtime, config, backup, and state directories
ETC_DIR="$(stage_path /etc/miru)"
BACKUP_DIR="$(stage_path /etc/miru/backup)"
MODELS_DIR="$(stage_path /var/lib/miru/models)"
TEMPLATES_DIR="$(stage_path /var/lib/miru/templates)"
PREFS_DIR="$(stage_path /var/lib/miru/prefs)"
RUN_DIR="$(stage_path /run/miru)"

make_dir 0755 "$ETC_DIR"
make_dir 0700 "$BACKUP_DIR"
make_dir 0755 "$MODELS_DIR"
make_dir 0700 "$TEMPLATES_DIR"
make_dir 0755 "$PREFS_DIR"
make_dir 0755 "$RUN_DIR"

# Generate (or preserve / migrate) ChaCha20Poly1305 master key (TPM 2.0 when /dev/tpmrm0 exists, 0400 plaintext fallback otherwise)
MASTER_KEY="$ETC_DIR/master.key"
SEALED_KEY="$(stage_path /var/lib/miru/master.key.tpm2)"
if [[ -e "$MASTER_KEY" ]]; then
  log "Preserving existing master key at $MASTER_KEY"
elif [[ -e "$SEALED_KEY" ]]; then
  log "Preserving existing TPM 2.0 sealed master key at $SEALED_KEY"
elif [[ "$IS_LIVE" -eq 1 && "$DRY_RUN" -eq 0 && -f /etc/faceunlock/master.key ]]; then
  install -D -m 0400 /etc/faceunlock/master.key "$MASTER_KEY"
  chown root:root "$MASTER_KEY"
  log "Migrated existing master key from /etc/faceunlock/master.key"
  if [[ -d /var/lib/faceunlock/templates ]]; then
    for tf in /var/lib/faceunlock/templates/*.bin; do
      [[ -f "$tf" ]] || continue
      install -D -m 0600 "$tf" "$TEMPLATES_DIR/$(basename "$tf")"
      log "Migrated existing template $(basename "$tf")"
    done
  fi
elif [[ -e /dev/tpmrm0 ]]; then
  log "Detected /dev/tpmrm0; skipping plaintext $MASTER_KEY (mirud will seal into $SEALED_KEY)"
else
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '[dry-run] generate 32-byte CSPRNG key at %s (mode 0400)\n' "$MASTER_KEY"
  else
    tmp_key="$(mktemp "${MASTER_KEY}.tmp.XXXXXX")"
    dd if=/dev/urandom of="$tmp_key" bs=32 count=1 status=none
    chmod 0400 "$tmp_key"
    mv -n "$tmp_key" "$MASTER_KEY"
    [[ "$IS_LIVE" -eq 1 ]] && chown root:root "$MASTER_KEY"
    log "Generated new master key at $MASTER_KEY (0400)"
  fi
fi

# 4. Fetch & stage the 7 default production models from benchmarks/selection.json
SELECTION_PATH="$REPO_ROOT/benchmarks/selection.json"
if [[ -f "$SELECTION_PATH" ]]; then
  if [[ "$DRY_RUN" -eq 0 && -x "$SCRIPT_DIR/fetch-models.sh" ]]; then
    "$SCRIPT_DIR/fetch-models.sh" --dir "$REPO_ROOT/models" || warn "fetch-models.sh did not populate all models; checking local caches."
  fi
  log "Resolving models from $SELECTION_PATH"
  while IFS=$'\t' read -r model_name expected_sha; do
    [[ -n "$model_name" ]] || continue
    found_model=""
    for mdir in "$REPO_ROOT/models" "$REPO_ROOT/benchmarks/assets/models" "$REPO_ROOT/.cache/models" "/var/lib/miru/models" "/var/lib/faceunlock/models"; do
      if [[ -f "$mdir/$model_name" ]]; then
        found_model="$mdir/$model_name"
        break
      elif [[ -f "$mdir/${model_name}.onnx" ]]; then
        found_model="$mdir/${model_name}.onnx"
        break
      fi
    done
    if [[ -n "$found_model" ]]; then
      if [[ -n "$expected_sha" && "$DRY_RUN" -eq 0 ]]; then
        actual_sha="$(sha256sum "$found_model" | awk '{print $1}')"
        if [[ "$actual_sha" != "$expected_sha" ]]; then
          echo "Error: SHA-256 mismatch for $found_model (expected $expected_sha, got $actual_sha)" >&2
          exit 1
        fi
      fi
      install_file 0644 "$found_model" "$MODELS_DIR/$(basename "$found_model")"
    else
      warn "Selected model '$model_name' not found in local cache; skipping copy."
    fi
  done < <(python3 - "$SELECTION_PATH" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
for section in ("detector", "recognizer", "attention"):
    s = data.get(section, {})
    if isinstance(s, dict) and s.get("model"):
        print(f"{s['model']}\t{s.get('sha256', '')}")
pad = data.get("pad", {})
if isinstance(pad, dict):
    for m in pad.get("models", []):
        if isinstance(m, dict) and m.get("name"):
            print(f"{m['name']}\t{m.get('sha256', '')}")
PY
  )
fi

# 5. Render /etc/miru/config.toml (auto-pins physical USB/MIPI camera from sysfs/libcamera)
CFG_DST="$(stage_path /etc/miru/config.toml)"
if [[ "$DRY_RUN" -eq 1 ]]; then
  printf '[dry-run] render %s (selection=%s arch=%s)\n' "$CFG_DST" "$SELECTION_PATH" "$HOST_ARCH"
else
  python3 "$SCRIPT_DIR/config/render_config.py" \
    --selection "$SELECTION_PATH" \
    --template "$SCRIPT_DIR/config/config.toml.template" \
    --models-dir "/var/lib/miru/models" \
    --arch "$HOST_ARCH" \
    --output "$CFG_DST"
  chmod 0644 "$CFG_DST"
  log "Wrote config to $CFG_DST"
fi

# 5b. Migrate legacy plaintext master.key into TPM 2.0 on live upgrades when /dev/tpmrm0 is accessible
if [[ "$IS_LIVE" -eq 1 && -f "$MASTER_KEY" && -e /dev/tpmrm0 ]]; then
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '[dry-run] /usr/bin/miru --config %s migrate-tpm-key\n' "$CFG_DST"
  elif [[ -x /usr/bin/miru ]]; then
    if /usr/bin/miru --config "$CFG_DST" migrate-tpm-key >/dev/null 2>&1; then
      log "Migrated plaintext master.key into TPM 2.0 (/var/lib/miru/master.key.tpm2)"
    else
      warn "TPM 2.0 key migration skipped or failed; preserving plaintext $MASTER_KEY"
    fi
  fi
fi

# 6. Multi-distro PAM integration (idempotent injection with backup)
DETECTED_PAM="$(detect_pam_service)"
PAM_DST="$(stage_path "/etc/pam.d/$DETECTED_PAM")"
PAM_BACKUP="$BACKUP_DIR/pam.${DETECTED_PAM}.pre-miru"
log "PAM target service: $DETECTED_PAM ($PAM_DST)"

if [[ "$DRY_RUN" -eq 1 ]]; then
  printf '[dry-run] backup /etc/pam.d/%s -> %s and inject pam_miru.so\n' "$DETECTED_PAM" "$PAM_BACKUP"
else
  printf '%s\n' "$DETECTED_PAM" > "$BACKUP_DIR/pam.service"
  if [[ -f "$PAM_DST" ]]; then
    if [[ ! -e "$PAM_BACKUP" ]]; then
      if [[ -f /etc/faceunlock/backup/omarchy-lock-password.pre-faceunlock && "$DETECTED_PAM" == "omarchy-lock-password" ]]; then
        install -D -m 0644 /etc/faceunlock/backup/omarchy-lock-password.pre-faceunlock "$PAM_BACKUP"
      else
        install -D -m 0644 "$PAM_DST" "$PAM_BACKUP"
      fi
      log "Backed up PAM config to $PAM_BACKUP"
    fi
    inject_pam_miru "$PAM_DST"
  elif [[ "$IS_LIVE" -eq 0 && -f "/etc/pam.d/$DETECTED_PAM" ]]; then
    install -D -m 0644 "/etc/pam.d/$DETECTED_PAM" "$PAM_BACKUP"
    install -D -m 0644 "/etc/pam.d/$DETECTED_PAM" "$PAM_DST"
    inject_pam_miru "$PAM_DST"
  else
    install -D -m 0644 "$SCRIPT_DIR/pam/omarchy-lock-password" "$PAM_DST"
  fi
fi

# 7. Install systemd unit, sleep prewarm hook, optional Hyprland snippet, and scan indicator
install_file 0644 "$SCRIPT_DIR/systemd/mirud.service" "$(stage_path /usr/lib/systemd/system/mirud.service)"
install_file 0755 "$SCRIPT_DIR/systemd/miru-resume.sh" "$(stage_path /usr/lib/systemd/system-sleep/miru-prewarm)"
install_file 0644 "$SCRIPT_DIR/hypr/miru-lid.conf" "$(stage_path /etc/miru/miru-lid.conf)"
install_file 0644 "$SCRIPT_DIR/indicator/miru-indicator.qml" "$(stage_path /usr/share/miru/indicator/miru-indicator.qml)"
install_file 0755 "$SCRIPT_DIR/indicator/miru-indicator" "$(stage_path /usr/share/miru/indicator/miru-indicator)"
if [[ "$WITH_LOCK_INDICATOR" -eq 1 ]]; then
  make_dir 0755 "$(stage_path /usr/bin)"
  run_cmd ln -sf /usr/share/miru/indicator/miru-indicator "$(stage_path /usr/bin/miru-indicator)"
  log "Installed opt-in /usr/bin/miru-indicator"
fi

# 8. Optional ChromeOS Lock integration (ONLY if already installed or --with-chromeos-lock)
HOST_PLUGIN_DIR="$TARGET_HOME/.config/omarchy/plugins/ivancorrea.chromeos-lock"
INSTALL_CHROMEOS=0
if [[ "$WITH_CHROMEOS_LOCK" == "yes" ]]; then
  INSTALL_CHROMEOS=1
elif [[ "$WITH_CHROMEOS_LOCK" == "auto" && -d "$HOST_PLUGIN_DIR" ]]; then
  INSTALL_CHROMEOS=1
fi

if [[ "$INSTALL_CHROMEOS" -eq 1 ]]; then
  PLUGIN_DST="$(stage_path "$HOST_PLUGIN_DIR")"
  PLUGIN_BACKUP="$BACKUP_DIR/chromeos-lock"
  make_dir 0755 "$PLUGIN_DST"
  make_dir 0700 "$PLUGIN_BACKUP"
  for fname in FaceUnlockModel.js Service.qml LockView.qml; do
    if [[ -f "$PLUGIN_DST/$fname" && ! -e "$PLUGIN_BACKUP/$fname" ]]; then
      install_file 0644 "$PLUGIN_DST/$fname" "$PLUGIN_BACKUP/$fname"
    elif [[ "$IS_LIVE" -eq 0 && ! -f "$PLUGIN_DST/$fname" && -f "$HOST_PLUGIN_DIR/$fname" && ! -e "$PLUGIN_BACKUP/$fname" ]]; then
      install_file 0644 "$HOST_PLUGIN_DIR/$fname" "$PLUGIN_BACKUP/$fname"
    fi
    install_file 0644 "$SCRIPT_DIR/chromeos-lock/$fname" "$PLUGIN_DST/$fname"
  done
  if [[ "$IS_LIVE" -eq 1 && "$DRY_RUN" -eq 0 ]]; then
    chown -R "$TARGET_USER:$TARGET_USER" "$PLUGIN_DST" || true
  fi
  log "Wired optional ChromeOS Lock integration in $PLUGIN_DST"
else
  log "ChromeOS Lock plugin not installed; using standard PAM ($DETECTED_PAM) directly."
fi

# 9. Stop legacy/conflicting daemons and start mirud.service (LIVE ROOT MODE ONLY)
if [[ "$IS_LIVE" -eq 1 ]]; then
  if systemctl is-active --quiet faceunlockd.service 2>/dev/null || systemctl is-enabled --quiet faceunlockd.service 2>/dev/null; then
    log "Stopping legacy faceunlockd.service..."
    run_cmd systemctl disable --now faceunlockd.service || true
  fi
  if command -v systemctl >/dev/null 2>&1; then
    if systemctl --machine="${TARGET_USER}@.host" --user is-active --quiet glanced.service 2>/dev/null; then
      warn "glanced.service is active for '$TARGET_USER' and may compete for /dev/video0."
      if [[ "$DRY_RUN" -eq 0 && "$ASSUME_YES" -eq 1 ]]; then
        systemctl --machine="${TARGET_USER}@.host" --user disable --now glanced.service || true
      fi
    fi
  fi
  if [[ -d /run/systemd/system ]]; then
    run_cmd systemctl daemon-reload
    run_cmd systemctl enable mirud.service
    run_cmd systemctl restart mirud.service
  else
    warn "systemd not running (/run/systemd/system absent); skipping systemctl enable/start."
  fi
else
  log "Staged install complete under $STAGE_DIR (live system services untouched)."
fi
