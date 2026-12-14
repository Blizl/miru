#!/usr/bin/env bash
# Miru uninstaller: restores backed-up PAM / authselect & optional ChromeOS Lock files,
# removes Miru binaries/units/hooks across multi-distro PAM paths, and preserves
# master.key + templates unless --purge.

set -euo pipefail

STAGE_DIR=""
DRY_RUN=0
PURGE=0
TARGET_USER="${SUDO_USER:-$(id -un)}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --stage-dir) STAGE_DIR="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --purge) PURGE=1; shift ;;
    --user) TARGET_USER="$2"; shift 2 ;;
    -h|--help)
      echo "Usage: uninstall.sh [--stage-dir <DIR>] [--dry-run] [--purge] [--user <USER>]"
      exit 0
      ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done

IS_LIVE=1
[[ -n "$STAGE_DIR" ]] && { IS_LIVE=0; STAGE_DIR="${STAGE_DIR%/}"; }

if [[ "$IS_LIVE" -eq 1 && "$DRY_RUN" -eq 0 && "$EUID" -ne 0 ]]; then
  echo "Error: live uninstall requires root (use sudo/pkexec, or --stage-dir / --dry-run)." >&2
  exit 1
fi

TARGET_HOME="$(getent passwd "$TARGET_USER" 2>/dev/null | cut -d: -f6 || true)"
[[ -z "$TARGET_HOME" ]] && TARGET_HOME="${HOME:-/home/$TARGET_USER}"

log() { printf '[miru-uninstall] %s\n' "$*"; }
stage_path() { [[ "$IS_LIVE" -eq 1 ]] && printf '%s' "$1" || printf '%s%s' "$STAGE_DIR" "$1"; }
run_cmd() {
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '[dry-run] %s\n' "$*"
  else
    "$@"
  fi
}
remove_path() {
  local p="$1"
  [[ -e "$p" || -L "$p" ]] || return 0
  run_cmd rm -rf "$p"
}
restore_file() {
  local backup="$1" target="$2" mode="$3"
  [[ -f "$backup" ]] || return 1
  run_cmd install -D -m "$mode" "$backup" "$target"
  log "Restored $target from $backup"
}

if [[ "$IS_LIVE" -eq 1 && -d /run/systemd/system ]]; then
  if systemctl is-active --quiet mirud.service 2>/dev/null || systemctl is-enabled --quiet mirud.service 2>/dev/null; then
    run_cmd systemctl disable --now mirud.service
  fi
  run_cmd systemctl daemon-reload
fi

BACKUP_DIR="$(stage_path /etc/miru/backup)"

# 1. Restore PAM config (including Fedora authselect if active)
PAM_SVC="omarchy-lock-password"
[[ -f "$BACKUP_DIR/pam.service" ]] && PAM_SVC="$(tr -d '[:space:]' < "$BACKUP_DIR/pam.service")"

if [[ "$PAM_SVC" == "authselect" || -f "$BACKUP_DIR/authselect.pre-miru" ]]; then
  if [[ "$IS_LIVE" -eq 1 ]]; then
    MIRU_BIN="$(stage_path /usr/bin/miru)"
    if [[ -x "$MIRU_BIN" ]]; then
      run_cmd "$MIRU_BIN" unwire-pam >/dev/null 2>&1 || true
      log "Restored authselect PAM profile via miru unwire-pam."
    elif command -v authselect >/dev/null 2>&1 && [[ -f "$BACKUP_DIR/authselect.pre-miru" ]]; then
      read -r -a orig_profile_args < "$BACKUP_DIR/authselect.pre-miru"
      if [[ "${#orig_profile_args[@]}" -gt 0 ]]; then
        run_cmd authselect select "${orig_profile_args[@]}" --force || true
        log "Restored authselect profile: ${orig_profile_args[*]}"
      fi
    fi
  else
    log "Staged mode: skipping live authselect restoration."
  fi
else
  PAM_DST="$(stage_path "/etc/pam.d/$PAM_SVC")"
  PAM_BACKUP="$BACKUP_DIR/pam.${PAM_SVC}.pre-miru"
  if ! restore_file "$PAM_BACKUP" "$PAM_DST" 0644; then
    log "No PAM backup found at $PAM_BACKUP; leaving $PAM_DST untouched."
  fi
fi

# 2. Restore optional ChromeOS Lock files if backed up
PLUGIN_DST="$(stage_path "$TARGET_HOME/.config/omarchy/plugins/ivancorrea.chromeos-lock")"
PLUGIN_BACKUP="$BACKUP_DIR/chromeos-lock"
if [[ -d "$PLUGIN_BACKUP" ]]; then
  for fname in FaceUnlockModel.js Service.qml LockView.qml; do
    restore_file "$PLUGIN_BACKUP/$fname" "$PLUGIN_DST/$fname" 0644 || true
  done
  if [[ "$IS_LIVE" -eq 1 && "$DRY_RUN" -eq 0 && -d "$PLUGIN_DST" ]]; then
    chown -R "$TARGET_USER:$TARGET_USER" "$PLUGIN_DST" || true
  fi
fi

# 3. Remove staged binaries, multi-distro PAM modules, libs, units, hooks, indicator
remove_path "$(stage_path /usr/bin/mirud)"
remove_path "$(stage_path /usr/bin/miru)"
remove_path "$(stage_path /usr/bin/miru-enroll)"
remove_path "$(stage_path /usr/bin/miru-indicator)"
remove_path "$(stage_path /usr/lib/security/pam_miru.so)"
remove_path "$(stage_path /usr/lib/x86_64-linux-gnu/security/pam_miru.so)"
remove_path "$(stage_path /usr/lib/aarch64-linux-gnu/security/pam_miru.so)"
if [[ ! -L "$(stage_path /usr/lib64)" ]]; then
  remove_path "$(stage_path /usr/lib64/security/pam_miru.so)"
fi
remove_path "$(stage_path /usr/lib/miru)"
remove_path "$(stage_path /usr/lib/systemd/system/mirud.service)"
remove_path "$(stage_path /usr/lib/systemd/system-sleep/miru-prewarm)"
remove_path "$(stage_path /usr/share/miru/indicator)"
remove_path "$(stage_path /etc/miru/miru-lid.conf)"

# 4. Preserve master.key & templates unless --purge
if [[ "$PURGE" -eq 1 ]]; then
  remove_path "$(stage_path /etc/miru)"
  remove_path "$(stage_path /var/lib/miru)"
  remove_path "$(stage_path /run/miru)"
  log "Purged master.key, templates, config, models, and backups."
else
  log "Preserved master.key, master.key.tpm2, and templates (pass --purge to delete)."
fi

log "Uninstall complete."
