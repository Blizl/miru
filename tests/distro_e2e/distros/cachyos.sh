#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/../lib/common.sh"
source "$SCRIPT_DIR/../lib/run_systemd_container.sh"

TMP_CF="$(mktemp /tmp/miru_cf_cachyos.XXXXXX)"
trap 'rm -f "$TMP_CF"' EXIT

cat > "$TMP_CF" <<'EOF'
FROM docker.io/cachyos/cachyos:latest
RUN sed -i -E 's/^[[:space:]]*#[[:space:]]*(DisableSandbox(Network)?)[[:space:]]*$/\1/' /etc/pacman.conf \
    && { grep -Eq '^[[:space:]]*DisableSandbox[[:space:]]*$' /etc/pacman.conf || sed -i '/^\[options\]/a DisableSandbox' /etc/pacman.conf; } \
    && { grep -Eq '^[[:space:]]*DisableSandboxNetwork[[:space:]]*$' /etc/pacman.conf || sed -i '/^\[options\]/a DisableSandboxNetwork' /etc/pacman.conf; } \
    && pacman -Syu --noconfirm \
    && pacman -S --noconfirm --needed \
      systemd rust gcc pkgconf pam libjpeg-turbo python curl libarchive \
    && ldd --version | head -n1 \
    && pacman -Sw --noconfirm sddm kscreenlocker \
    && bsdtar -C / -xf /var/cache/pacman/pkg/sddm-*.pkg.tar.zst etc/pam.d/sddm \
    && { bsdtar -C / -xf /var/cache/pacman/pkg/kscreenlocker-*.pkg.tar.zst etc/pam.d/kde 2>/dev/null \
         || { bsdtar -C / -xf /var/cache/pacman/pkg/kscreenlocker-*.pkg.tar.zst usr/lib/pam.d/kde \
              && install -Dm0644 /usr/lib/pam.d/kde /etc/pam.d/kde; }; } \
    && pacman -Scc --noconfirm \
    && test -f /etc/pam.d/sddm \
    && test -f /etc/pam.d/kde
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF

run_systemd_container_distro \
  "cachyos" \
  "arch" \
  "sddm" \
  "/usr/lib/security/pam_miru.so" \
  "$TMP_CF" \
  "kde"
