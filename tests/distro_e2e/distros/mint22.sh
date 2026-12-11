#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/../lib/common.sh"
source "$SCRIPT_DIR/../lib/run_systemd_container.sh"

TMP_CF="$(mktemp /tmp/miru_cf_mint22.XXXXXX)"
trap 'rm -f "$TMP_CF"' EXIT

BASE_IMG="docker.io/linuxmintd/mint22-amd64"
USE_MINT_FALLBACK=0
if ! podman manifest inspect "$BASE_IMG" >/dev/null 2>&1; then
  e2e_warn "$BASE_IMG unavailable; falling back to Ubuntu 24.04 + Linux Mint 22 wilma repo"
  USE_MINT_FALLBACK=1
fi

if [[ "$USE_MINT_FALLBACK" -eq 0 ]]; then
  cat > "$TMP_CF" <<EOF
FROM ${BASE_IMG}
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \\
      systemd systemd-sysv udev dbus \\
      libpam-runtime libpam0g libpam-modules libpam-gnome-keyring libpam-systemd \\
      libturbojpeg libturbojpeg0-dev python3 curl ca-certificates gcc libc6-dev libpam0g-dev pkg-config \\
    && (apt-get install -y --no-install-recommends cinnamon-screensaver || { \\
         mkdir -p /tmp/mint-dl && cd /tmp/mint-dl && apt-get download cinnamon-screensaver && \\
         dpkg-deb --fsys-tarfile cinnamon-screensaver_*.deb | tar -C / -xf - ./etc/pam.d/cinnamon-screensaver; \\
       }) \\
    && rm -rf /tmp/mint-dl /var/lib/apt/lists/* \\
    && test -f /etc/pam.d/cinnamon-screensaver
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF
else
  cat > "$TMP_CF" <<'EOF'
FROM docker.io/library/ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      systemd systemd-sysv udev dbus \
      libpam-runtime libpam0g libpam-modules libpam-gnome-keyring libpam-systemd \
      libturbojpeg libturbojpeg0-dev python3 curl ca-certificates gnupg gcc libc6-dev libpam0g-dev pkg-config \
    && mkdir -p /tmp/mint-dl /usr/share/keyrings \
    && curl -fsSL "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0xA6616109451BBBF2" \
       | gpg --dearmor -o /usr/share/keyrings/linuxmint-keyring.gpg \
    && echo "deb [signed-by=/usr/share/keyrings/linuxmint-keyring.gpg] http://packages.linuxmint.com wilma main upstream import backport" \
       > /etc/apt/sources.list.d/mint-wilma.list \
    && apt-get update \
    && (cd /tmp/mint-dl && apt-get download cinnamon-screensaver && \
        dpkg-deb --fsys-tarfile cinnamon-screensaver_*.deb | tar -C / -xf - ./etc/pam.d/cinnamon-screensaver) \
    && rm -rf /tmp/mint-dl /var/lib/apt/lists/* \
    && test -f /etc/pam.d/cinnamon-screensaver
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF
fi

run_systemd_container_distro \
  "mint22" \
  "deb" \
  "cinnamon-screensaver" \
  "/usr/lib/x86_64-linux-gnu/security/pam_miru.so" \
  "$TMP_CF"
