#!/usr/bin/env bash
# Instant 1-command face-unlock engine switcher & rollback helper.
#
# Usage:
#   miru-switch status
#   miru-switch miru          # Enable mirud + pam_miru.so
#   miru-switch glance        # Roll back to glanced + pam_glance.so
#   miru-switch off           # Disable face unlock (password + fingerprint only)

set -euo pipefail

SCRIPT_PATH="$(readlink -f "${BASH_SOURCE[0]}")"
REPO_ROOT="$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)"
PAM_TARGET="/etc/pam.d/omarchy-lock-password"
PAM_MIRU="${REPO_ROOT}/packaging/pam/omarchy-lock-password"
PAM_GLANCE_BACKUP="/etc/miru/backup/pam.omarchy-lock-password.pre-miru"
PAM_GLANCE_LEGACY="/etc/faceunlock/backup/omarchy-lock-password.pre-faceunlock"
PAM_PASSWORD_BACKUP="/etc/pam.d/omarchy-lock-password.glance-backup"
PLUGIN_DIR="${HOME}/.config/omarchy/plugins/ivancorrea.chromeos-lock"

usage() {
  cat <<'EOF'
Usage: miru-switch <status|miru|glance|off>

Commands:
  status    Show active PAM module, daemon states, plugin branch, and lock status
  miru      Switch to Miru (mirud + pam_miru.so)
  glance    Switch back to Glance (glanced + pam_glance.so)
  off       Disable face unlock (password + fingerprint only)
EOF
}

apply_root() {
  local mode="$1"
  [[ "${EUID}" -eq 0 ]] || { echo "[switch] --apply-root requires root" >&2; exit 1; }

  case "${mode}" in
    miru|faceunlock)
      systemctl disable --now faceunlockd.service 2>/dev/null || true
      install -D -m 0644 "${PAM_MIRU}" "${PAM_TARGET}"
      systemctl enable --now mirud.service
      ;;
    glance)
      systemctl disable --now mirud.service 2>/dev/null || true
      systemctl disable --now faceunlockd.service 2>/dev/null || true
      if [[ -f "${PAM_GLANCE_BACKUP}" ]] && grep -q 'pam_glance\.so' "${PAM_GLANCE_BACKUP}" 2>/dev/null; then
        install -D -m 0644 "${PAM_GLANCE_BACKUP}" "${PAM_TARGET}"
      elif [[ -f "${PAM_GLANCE_LEGACY}" ]]; then
        install -D -m 0644 "${PAM_GLANCE_LEGACY}" "${PAM_TARGET}"
      elif [[ -f "/usr/lib/security/pam_glance.so" && -f "${PAM_PASSWORD_BACKUP}" ]]; then
        {
          echo "#%PAM-1.0"
          echo "auth       sufficient                  pam_glance.so"
          grep -v '^#%PAM-1\.0$' "${PAM_PASSWORD_BACKUP}"
        } > "${PAM_TARGET}"
        chmod 0644 "${PAM_TARGET}"
      else
        echo "[switch] Could not find Glance PAM backup" >&2
        exit 1
      fi
      ;;
    off|password-only)
      systemctl disable --now mirud.service 2>/dev/null || true
      systemctl disable --now faceunlockd.service 2>/dev/null || true
      if [[ -f "${PAM_PASSWORD_BACKUP}" ]]; then
        install -D -m 0644 "${PAM_PASSWORD_BACKUP}" "${PAM_TARGET}"
      else
        local tmp
        tmp="$(mktemp)"
        grep -vE 'pam_(miru|faceunlock|glance)\.so' "${PAM_TARGET}" > "${tmp}"
        install -D -m 0644 "${tmp}" "${PAM_TARGET}"
        rm -f "${tmp}"
      fi
      ;;
    *)
      echo "[switch] Unknown root mode: ${mode}" >&2
      exit 1
      ;;
  esac
}

run_root_step() {
  local mode="$1"
  local reason="$2"
  local cmd=("${SCRIPT_PATH}" --apply-root "${mode}")
  if [[ "${EUID}" -eq 0 ]]; then
    apply_root "${mode}"
    return
  fi
  if command -v omarchy-shell >/dev/null 2>&1; then
    omarchy-shell -q omarchy.polkit expect "${cmd[*]}" "${reason}" || true
  fi
  pkexec "${cmd[@]}"
}

switch_plugin_branch() {
  local branch="$1"
  [[ -d "${PLUGIN_DIR}/.git" ]] || return 0
  if [[ -n "$(git -C "${PLUGIN_DIR}" status --porcelain)" ]]; then
    echo "[switch][WARN] ${PLUGIN_DIR} has uncommitted edits; skipping branch switch." >&2
    return 0
  fi
  if git -C "${PLUGIN_DIR}" show-ref --verify --quiet "refs/heads/${branch}"; then
    git -C "${PLUGIN_DIR}" checkout -q "${branch}"
    echo "[switch] ChromeOS lock plugin branch: ${branch}"
  fi
}

show_status() {
  local pam_engine="none"
  if grep -q 'pam_miru\.so' "${PAM_TARGET}" 2>/dev/null; then
    pam_engine="pam_miru.so"
  elif grep -q 'pam_faceunlock\.so' "${PAM_TARGET}" 2>/dev/null; then
    pam_engine="pam_faceunlock.so"
  elif grep -q 'pam_glance\.so' "${PAM_TARGET}" 2>/dev/null; then
    pam_engine="pam_glance.so"
  fi
  local md_active md_enabled gl_active gl_enabled
  md_active="$(systemctl is-active mirud.service 2>/dev/null || true)"
  md_enabled="$(systemctl is-enabled mirud.service 2>/dev/null || true)"
  gl_active="$(systemctl --user is-active glanced.service 2>/dev/null || true)"
  gl_enabled="$(systemctl --user is-enabled glanced.service 2>/dev/null || true)"
  echo "PAM face module : ${pam_engine}"
  echo "mirud           : ${md_active:-inactive} (enabled: ${md_enabled:-no})"
  echo "glanced (user)  : ${gl_active:-inactive} (enabled: ${gl_enabled:-no})"
  if [[ -d "${PLUGIN_DIR}/.git" ]]; then
    echo "ChromeOS lock   : branch $(git -C "${PLUGIN_DIR}" branch --show-current) ($(git -C "${PLUGIN_DIR}" rev-parse --short HEAD))"
  fi
  if command -v omarchy-shell >/dev/null 2>&1; then
    echo "Shell lock      : $(omarchy-shell lock status 2>/dev/null || echo unavailable)"
  fi
}

if [[ "${1:-}" == "--apply-root" ]]; then
  shift
  apply_root "${1:-}"
  exit 0
fi

case "${1:-status}" in
  status) show_status ;;
  miru|faceunlock)
    systemctl --user disable --now glanced.service 2>/dev/null || true
    run_root_step "miru" "Switch face unlock engine to Miru (mirud)"
    switch_plugin_branch "faceunlock-v2"
    if command -v omarchy-restart-shell >/dev/null 2>&1; then
      omarchy-restart-shell
      sleep 1
    fi
    show_status
    ;;
  glance)
    run_root_step "glance" "Switch face unlock engine back to Glance"
    systemctl --user enable --now glanced.service
    switch_plugin_branch "face-unlock"
    if command -v omarchy-restart-shell >/dev/null 2>&1; then
      omarchy-restart-shell
      sleep 1
    fi
    show_status
    ;;
  off|password-only)
    systemctl --user disable --now glanced.service 2>/dev/null || true
    run_root_step "off" "Disable face unlock (password and fingerprint only)"
    if command -v omarchy-restart-shell >/dev/null 2>&1; then
      omarchy-restart-shell
      sleep 1
    fi
    show_status
    ;;
  -h|--help|help) usage ;;
  *) usage >&2; exit 1 ;;
esac
