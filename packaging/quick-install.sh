#!/usr/bin/env bash
# 1-line installer for prebuilt miru-bin Arch Linux packages.
# Usage:
#   curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash
#   curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash -s -- --no-pam

set -euo pipefail

REPO_URL="${MIRU_REPO_URL:-https://github.com/Blizl/miru}"
VERSION=""
NO_PAM=0
WITH_LOCK_INDICATOR=0

usage() {
  cat <<'EOF'
Usage: install-miru.sh [OPTIONS]

Options:
  --version <TAG>        Install a specific release tag (e.g. v0.1.0) instead of latest
  --no-pam               Skip automatic `miru setup-pam` lock-screen wiring
  --with-lock-indicator  Confirm opt-in /usr/bin/miru-indicator scan pill readiness
  -h, --help             Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || { echo "Error: --version requires an argument" >&2; exit 2; }
      VERSION="$2"
      shift 2
      ;;
    --no-pam)
      NO_PAM=1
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

# 1. Platform checks
arch="$(uname -m)"
if [[ "$arch" != "x86_64" ]]; then
  echo "Error: miru-bin prebuilt packages support x86_64 only (detected: $arch)." >&2
  exit 1
fi

if ! command -v pacman >/dev/null 2>&1; then
  echo "Error: pacman not found. miru-bin targets Arch Linux / Omarchy (use packaging/install.sh on other distros)." >&2
  exit 1
fi

for tool in curl sha256sum; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Error: required tool '$tool' not found." >&2
    exit 1
  fi
done

# 2. Resolve release tag via GitHub HTTP redirect Location (avoids GitHub API rate limits)
if [[ -n "$VERSION" ]]; then
  TAG="v${VERSION#v}"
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
PKG_FILE="miru-bin-${PKG_VER}-1-x86_64.pkg.tar.zst"
SHA_FILE="${PKG_FILE}.sha256"
BASE_DL="${REPO_URL%/}/releases/download/${TAG}"

# 3. Download & SHA-256 verify package (fail closed)
TMP_DIR="$(mktemp -d)"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT

log "Downloading $PKG_FILE ($TAG)..."
curl -fL --retry 3 --progress-bar "${BASE_DL}/${PKG_FILE}" -o "${TMP_DIR}/${PKG_FILE}"
curl -fsSL --retry 3 "${BASE_DL}/${SHA_FILE}" -o "${TMP_DIR}/${SHA_FILE}"

log "Verifying SHA-256 checksum..."
(
  cd "$TMP_DIR"
  sha256sum -c "$SHA_FILE"
)

# 4. Install Arch package
log "Installing ${PKG_FILE} via pacman..."
run_root pacman -U --noconfirm "${TMP_DIR}/${PKG_FILE}"

# 5. Download & SHA-256 verify the 7 ONNX models
log "Fetching & verifying ONNX models into /var/lib/miru/models..."
run_root /usr/share/miru/fetch-models.sh --dir /var/lib/miru/models

# 6. Ensure /etc/miru/config.toml exists with live USB pin
if [[ ! -f /etc/miru/config.toml ]]; then
  log "Rendering /etc/miru/config.toml with USB camera pin..."
  run_root python3 /usr/share/miru/render_config.py \
    --selection /usr/share/miru/selection.json \
    --template /usr/share/miru/config.toml.template \
    --models-dir /var/lib/miru/models \
    --output /etc/miru/config.toml
  run_root chmod 0644 /etc/miru/config.toml
fi

# 7. Enable & start mirud.service when systemd is active
if [[ -d /run/systemd/system ]]; then
  log "Enabling and starting mirud.service..."
  run_root systemctl enable --now mirud.service
else
  warn "systemd is not running (/run/systemd/system absent); skipping systemctl enable --now mirud.service."
fi

# 8. Wire lock-screen PAM unless --no-pam
if [[ "$NO_PAM" -eq 0 ]]; then
  log "Wiring lock-screen PAM (miru setup-pam)..."
  if ! run_root /usr/bin/miru setup-pam; then
    warn "miru setup-pam did not auto-wire a PAM file (pass: sudo miru setup-pam --service <name>)."
  fi
else
  log "Skipping PAM wiring (--no-pam). Run 'sudo miru setup-pam' later to enable lock-screen unlock."
fi

if [[ "$WITH_LOCK_INDICATOR" -eq 1 ]]; then
  log "Opt-in scan indicator ready at /usr/bin/miru-indicator (run 'miru-indicator &' or add to compositor autostart)."
fi

target_user="${SUDO_USER:-${USER:-$(id -un)}}"
log "Miru ${TAG} installed! Next: enroll your face with:"
printf '  miru-enroll --user %q\n' "$target_user"
