#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/../lib/common.sh"
source "$SCRIPT_DIR/../lib/run_systemd_container.sh"

TMP_CF="$(mktemp /tmp/miru_cf_popos2404.XXXXXX)"
trap 'rm -f "$TMP_CF"' EXIT

cat > "$TMP_CF" <<'EOF'
FROM docker.io/library/ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      systemd systemd-sysv udev dbus \
      libpam-runtime libpam0g libpam-modules libpam-gnome-keyring libpam-systemd \
      libturbojpeg libturbojpeg0-dev python3 curl ca-certificates gnupg gcc libc6-dev libpam0g-dev pkg-config \
    && mkdir -p /tmp/pop-dl /usr/share/keyrings \
    && curl -fsSL "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0x63C46DF0140D738961429F4E204DD8AEC33A7AFF" \
       | gpg --dearmor -o /usr/share/keyrings/pop-os-archive-keyring.gpg \
    && echo "deb [signed-by=/usr/share/keyrings/pop-os-archive-keyring.gpg] https://apt.pop-os.org/release noble main" \
       > /etc/apt/sources.list.d/pop-os-release.list \
    && apt-get update \
    && (cd /tmp/pop-dl && apt-get download cosmic-greeter && \
        dpkg-deb --fsys-tarfile cosmic-greeter_*.deb | tar -C / -xf - ./etc/pam.d/cosmic-greeter) \
    && rm -rf /tmp/pop-dl /var/lib/apt/lists/* \
    && test -f /etc/pam.d/cosmic-greeter
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF

run_systemd_container_distro \
  "popos2404" \
  "deb" \
  "cosmic-greeter" \
  "/usr/lib/x86_64-linux-gnu/security/pam_miru.so" \
  "$TMP_CF"
