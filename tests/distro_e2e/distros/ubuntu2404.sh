#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/../lib/common.sh"
source "$SCRIPT_DIR/../lib/run_systemd_container.sh"

TMP_CF="$(mktemp /tmp/miru_cf_ubuntu2404.XXXXXX)"
trap 'rm -f "$TMP_CF"' EXIT

cat > "$TMP_CF" <<'EOF'
FROM docker.io/library/ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      systemd systemd-sysv udev dbus \
      libpam-runtime libpam0g libpam-modules libpam-gnome-keyring libpam-systemd \
      libturbojpeg libturbojpeg0-dev python3 curl ca-certificates gcc libc6-dev libpam0g-dev pkg-config \
    && mkdir -p /tmp/gdm-dl \
    && (cd /tmp/gdm-dl && apt-get download gdm3 && dpkg-deb --fsys-tarfile gdm3_*.deb | tar -C / -xf - ./etc/pam.d/gdm-password) \
    && rm -rf /tmp/gdm-dl /var/lib/apt/lists/* \
    && test -f /etc/pam.d/gdm-password
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF

run_systemd_container_distro \
  "ubuntu2404" \
  "deb" \
  "gdm-password" \
  "/usr/lib/x86_64-linux-gnu/security/pam_miru.so" \
  "$TMP_CF"
