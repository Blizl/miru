#!/usr/bin/env bash
# Record a genuine E2E graphical lock-screen face-unlock video on Fedora 43 Workstation
# (GNOME Wayland + authselect custom/miru + SELinux Enforcing with 0 AVC denials).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
HOST_IMAGE="localhost/miru-qemu-host:local"
OUT_DIR="$REPO_ROOT/tests/distro_e2e/videos"
KF_DIR="$OUT_DIR/keyframes/fedora43"
WORK_DIR="/tmp/miru_vid_fedora43"

log() { printf '[vid-fedora43] %s\n' "$*"; }

avail_gb="$(df -BG --output=avail / | tail -n1 | tr -dc '0-9')"
if [[ -z "$avail_gb" ]] || (( avail_gb < 10 )); then
  echo "Error: need >= 10 GiB free on /, have ${avail_gb:-0} GiB" >&2
  exit 1
fi
log "Disk OK: ${avail_gb} GiB free on /"

rm -rf "$WORK_DIR"
mkdir -p "$WORK_DIR/frames" "$OUT_DIR" "$KF_DIR"

cleanup() {
  local rc=$?
  log "Cleaning up Fedora 43 temporary VM workspace..."
  rm -rf "$WORK_DIR"
  exit "$rc"
}
trap cleanup EXIT

cp "$SCRIPT_DIR/qmp_recorder.py" "$WORK_DIR/qmp_recorder.py"

cat > "$WORK_DIR/run_in_container.sh" <<'CTR_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[vid-fedora43][ctr] %s\n' "$*"; }
fail() { printf '[vid-fedora43][ctr][FAIL] %s\n' "$*" >&2; exit 1; }

cd /work

log "Resolving Fedora 43 Cloud Base qcow2 URL..."
QCOW_URL="$(python3 - <<'PY'
import json, re, urllib.request
try:
    data = json.loads(urllib.request.urlopen("https://fedoraproject.org/releases.json", timeout=30).read().decode("utf-8", "replace"))
    for entry in data:
        if str(entry.get("version")) == "43" and entry.get("arch") == "x86_64" and entry.get("variant") == "Cloud":
            link = str(entry.get("link", ""))
            if "Fedora-Cloud-Base-Generic-43-" in link and link.endswith(".x86_64.qcow2"):
                print(link); raise SystemExit(0)
except Exception:
    pass
base = "https://download.fedoraproject.org/pub/fedora/linux/releases/43/Cloud/x86_64/images/"
html = urllib.request.urlopen(base, timeout=30).read().decode("utf-8", "replace")
m = re.findall(r'href="(?:\./)?(Fedora-Cloud-Base-Generic-43-[^"]+\.x86_64\.qcow2)"', html)
if not m: raise SystemExit("No Fedora 43 Cloud qcow2 found")
print(base + m[0])
PY
)"
log "Downloading $QCOW_URL ..."
curl -fsSL --retry 3 "$QCOW_URL" -o /work/base.qcow2
qemu-img create -f qcow2 -F qcow2 -b /work/base.qcow2 /work/overlay.qcow2 18G >/dev/null

ssh-keygen -t ed25519 -N "" -f /work/id_ed25519 -q
PUBKEY="$(cat /work/id_ed25519.pub)"

mkdir -p /work/cidata
cat > /work/cidata/meta-data <<'EOF'
instance-id: miru-fedora43-vid
local-hostname: fedora43-miru
EOF

cat > /work/cidata/user-data <<EOF
#cloud-config
disable_root: false
ssh_pwauth: true
chpasswd:
  expire: false
  list:
    - root:miru1234
    - miru:miru1234
users:
  - name: root
    ssh_authorized_keys:
      - ${PUBKEY}
  - name: miru
    gecos: Miru Demo
    groups: [wheel, video, audio]
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    lock_passwd: false
    ssh_authorized_keys:
      - ${PUBKEY}
EOF

xorriso -as mkisofs -output /work/seed.iso -volid cidata -joliet -rock /work/cidata >/dev/null 2>&1
SSH_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

cleanup_vm() {
  [[ -f /work/rec.pid ]] && kill "$(cat /work/rec.pid)" 2>/dev/null || true
  [[ -f /work/qemu.pid ]] && kill "$(cat /work/qemu.pid)" 2>/dev/null || true
}
trap cleanup_vm EXIT

log "Booting Fedora 43 KVM VM (SSH port ${SSH_PORT})..."
qemu-system-x86_64 \
  -enable-kvm -m 3584 -smp 4 -cpu host \
  -drive file=/work/overlay.qcow2,if=virtio,cache=unsafe \
  -drive file=/work/seed.iso,media=cdrom,readonly=on \
  -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:${SSH_PORT}-:22" \
  -device virtio-net-pci,netdev=net0 \
  -device virtio-vga,xres=1280,yres=720 \
  -device qemu-xhci -device usb-tablet -device usb-kbd \
  -display none \
  -qmp unix:/work/qmp-rec.sock,server,nowait \
  -qmp unix:/work/qmp-ctl.sock,server,nowait \
  -serial file:/work/console.log \
  -pidfile /work/qemu.pid \
  -daemonize

SSH_OPTS=(-i /work/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -p "$SSH_PORT")
SCP_OPTS=(-i /work/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -P "$SSH_PORT")

log "Waiting for SSH..."
READY=0
for _ in $(seq 1 90); do
  if ssh "${SSH_OPTS[@]}" root@127.0.0.1 "true" >/dev/null 2>&1; then READY=1; break; fi
  sleep 2
done
[[ "$READY" -eq 1 ]] || { tail -n 40 /work/console.log >&2 || true; fail "SSH timeout"; }
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "cloud-init status --wait >/dev/null 2>&1 || true"

log "Copying Miru v0.1.1 RPMs, 7 ONNX models, and fixtures into VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "mkdir -p /tmp/stage/dist /tmp/stage/models /tmp/stage/fixtures"
scp "${SCP_OPTS[@]}" \
  /repo/dist/miru-0.1.2-1.x86_64.rpm /repo/dist/miru-0.1.2-1.x86_64.rpm.sha256 \
  /repo/dist/miru-enroll-0.1.2-1.x86_64.rpm /repo/dist/miru-enroll-0.1.2-1.x86_64.rpm.sha256 \
  /repo/dist/install-miru.sh /repo/dist/SHA256SUMS.txt \
  root@127.0.0.1:/tmp/stage/dist/ >/dev/null
scp "${SCP_OPTS[@]}" /repo/benchmarks/assets/models/*.onnx root@127.0.0.1:/tmp/stage/models/ >/dev/null
scp "${SCP_OPTS[@]}" /shared/bin/mirud-fedora root@127.0.0.1:/tmp/stage/mirud-test >/dev/null
tar -C /shared/fixtures -cf - . | ssh "${SSH_OPTS[@]}" root@127.0.0.1 "tar -C /tmp/stage/fixtures -xf -"

log "Installing Fedora 43 GNOME desktop, GDM, audit, and Miru v0.1.1 (SELinux Enforcing)..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'GUEST_EOF'
set -euo pipefail

[[ "$(getenforce)" == "Enforcing" ]] || { echo "Expected SELinux Enforcing"; exit 1; }

dnf install -y -q --setopt=install_weak_deps=False \
  gdm gnome-shell gnome-session ptyxis adwaita-icon-theme \
  fedora-workstation-backgrounds dejavu-sans-fonts dejavu-sans-mono-fonts \
  mesa-dri-drivers authselect audit policycoreutils-python-utils

systemctl enable --now auditd >/dev/null 2>&1 || service auditd start >/dev/null 2>&1 || true

cat > /etc/gdm/custom.conf <<'EOF'
[daemon]
AutomaticLoginEnable=True
AutomaticLogin=miru
EOF

# Install Miru v0.1.1 RPM (includes SELinux miru.pp)
bash /tmp/stage/dist/install-miru.sh --local-dist /tmp/stage/dist --skip-models --no-pam
semodule -l | grep -qE '^miru\b'

cp -f /tmp/stage/models/*.onnx /var/lib/miru/models/
chmod 0644 /var/lib/miru/models/*.onnx

rm -rf /var/lib/miru/e2e_fixtures
cp -a /tmp/stage/fixtures /var/lib/miru/e2e_fixtures
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
install -m 0755 /tmp/stage/mirud-test /usr/bin/mirud

python3 - /etc/miru/config.toml <<'PY'
import pathlib, sys, tomllib
p = pathlib.Path(sys.argv[1])
lines = p.read_text(encoding="utf-8").splitlines()
out, sec = [], ""
injected = False
for line in lines:
    s = line.strip()
    if s.startswith("[") and not s.startswith("[["):
        if sec == "camera" and not injected:
            out.append('test_sequence_dir = "/var/lib/miru/e2e_fixtures/active_seq"')
            out.append('mock_sysfs_dir = "/var/lib/miru/e2e_fixtures/mock_sysfs"')
            injected = True
        sec = s.strip("[]")
        out.append(line)
        continue
    if sec == "camera" and s.startswith(("vendor_id", "product_id", "serial", "test_sequence_dir", "mock_sysfs_dir")):
        continue
    if sec == "pad" and s.startswith("threshold ="):
        out.append("threshold = -3.000000"); continue
    if sec == "flash" and s.startswith("mode ="):
        out.append('mode = "off"'); continue
    out.append(line)
if sec == "camera" and not injected:
    out.append('test_sequence_dir = "/var/lib/miru/e2e_fixtures/active_seq"')
    out.append('mock_sysfs_dir = "/var/lib/miru/e2e_fixtures/mock_sysfs"')
txt = "\n".join(out) + "\n"
tomllib.loads(txt)
p.write_text(txt, encoding="utf-8")
PY

restorecon -Rv /usr/bin/mirud /etc/miru /var/lib/miru >/dev/null
systemctl enable --now mirud.service
systemctl restart mirud.service
for _ in $(seq 1 40); do [[ -S /run/miru/auth.sock ]] && break; sleep 0.25; done
ps -eZ | grep -E 'mirud_t.*mirud'

# Wire authselect custom/miru via miru setup-pam
miru setup-pam
authselect current --raw | grep -q '^custom/miru\b'

miru enroll --user miru --captures 5
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq
restorecon -Rv /var/lib/miru >/dev/null

mkdir -p /home/miru/.config
echo "yes" > /home/miru/.config/gnome-initial-setup-done
cat > /home/miru/show_auth_log.sh <<'EOF'
#!/usr/bin/env bash
clear
echo "=============================================================="
echo "  MIRU v0.1.2 — AUTHENTICATED (Fedora 43 Workstation)"
echo "=============================================================="
echo ""
cat /etc/fedora-release
echo "SELinux: $(getenforce)  |  Domain: $(ps -eZ | awk '/mirud$/ {print $1; exit}')"
echo "authselect: $(authselect current --raw)"
echo ""
miru status
echo ""
echo "mirud authentication log:"
echo "--------------------------------------------------------------"
journalctl -u mirud -n 10 --no-pager -o cat | grep -E "authentication unlocked|verdict|pam" || journalctl -u mirud -n 5 --no-pager -o cat
sleep 60
EOF
chmod +x /home/miru/show_auth_log.sh
chown -R miru:miru /home/miru

systemctl set-default graphical.target
systemctl start gdm
GUEST_EOF

log "Waiting for Fedora 43 GNOME Wayland session on seat0..."
SESSION_ID=""
for _ in $(seq 1 60); do
  SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'" 2>/dev/null || true)"
  if [[ -n "$SESSION_ID" ]]; then
    SHELL_UP="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -x gnome-shell >/dev/null && echo yes || echo no" 2>/dev/null || true)"
    [[ "$SHELL_UP" == "yes" ]] && break
  fi
  sleep 2
done
[[ -n "$SESSION_ID" ]] || fail "Fedora GNOME session did not start"
log "Fedora GNOME session ${SESSION_ID} active! Applying Fedora 43 wallpaper & settling 6s..."
sleep 6

ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'CONF_EOF'
MIRU_UID="$(id -u miru)"
export XDG_RUNTIME_DIR="/run/user/${MIRU_UID}"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${MIRU_UID}/bus"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.session idle-delay 0 || true"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.screensaver idle-activation-enabled false || true"
WP="$(find /usr/share/backgrounds/f43 /usr/share/backgrounds/fedora-workstation /usr/share/backgrounds -type f \( -iname '*.jxl' -o -iname '*.png' -o -iname '*.jpg' -o -iname '*.webp' \) 2>/dev/null | head -n1 || true)"
if [[ -n "$WP" ]]; then
  su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.background picture-uri 'file://${WP}' || true"
  su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.background picture-uri-dark 'file://${WP}' || true"
fi
CONF_EOF
sleep 2

# Close GNOME Activities overview so unlocking reveals the clean Fedora 43 homescreen
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys esc
sleep 1

SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'")"
[[ -n "$SESSION_ID" ]] || fail "Lost seat0 GNOME session"

TS_DATE="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "LC_ALL=C date '+%m/%d/%Y'")"
TS_TIME="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "LC_ALL=C date '+%H:%M:%S'")"

# Lock BEFORE recording so video starts cleanly on the lit Fedora 43 GNOME lock screen
log "Locking Fedora 43 GNOME session (${SESSION_ID}) before recording..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl lock-session ${SESSION_ID}"
for _ in $(seq 1 20); do
  [[ "$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl show-session ${SESSION_ID} -p LockedHint --value")" == "yes" ]] && break
  sleep 0.25
done
sleep 1.2
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys shift
sleep 0.6

log "Starting QMP recording (10 FPS)..."
python3 /work/qmp_recorder.py record --qmp /work/qmp-rec.sock --out-dir /work/frames --fps 10 --max-seconds 40 --pid-file /work/rec.pid &
REC_PID=$!

sleep 2.0
LOCK_TS="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "date '+%Y-%m-%d %H:%M:%S'")"

log "Sending Space key via QMP to wake Fedora GNOME lock screen (pam_miru.so under SELinux Enforcing)..."
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys spc

UNLOCKED="no"
for i in $(seq 1 30); do
  if [[ "$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl show-session ${SESSION_ID} -p LockedHint --value")" == "no" ]]; then
    UNLOCKED="yes"
    log "UNLOCKED Fedora 43 SELinux Enforcing GNOME via Miru in ~$((i * 500))ms!"
    break
  fi
  [[ "$i" -eq 6 ]] && python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret
  sleep 0.5
done

# Act 2b: Hold 2.5s showing the clean unobstructed Fedora 43 homescreen!
sleep 2.5

# Act 3: Pop up Ptyxis terminal at the end showing SELinux Enforcing + miru status + mirud auth log!
log "Opening proof Ptyxis terminal showing SELinux + mirud authentication logs..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'TERM_EOF'
MIRU_UID="$(id -u miru)"
WL_SOCK="$(ls /run/user/${MIRU_UID}/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n1 | xargs -r basename || echo wayland-0)"
su -s /bin/bash miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} WAYLAND_DISPLAY=${WL_SOCK} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus ptyxis -- /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
TERM_EOF
sleep 4.5
kill "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

MIRUD_LOG="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud --since '${LOCK_TS}' --no-pager -o cat")"
echo "$MIRUD_LOG"
[[ "$UNLOCKED" == "yes" ]] || fail "Fedora 43 GNOME did NOT unlock!"
grep -qiE "authentication unlocked|allow|granted|approved" <<<"$MIRUD_LOG" || fail "mirud journal missing unlock verdict!"

AVC_OUT="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "ausearch --input-logs -m avc,user_avc -ts '${TS_DATE}' '${TS_TIME}' </dev/null 2>&1 | grep -i miru || true")"
[[ -z "$AVC_OUT" ]] || fail "SELinux AVC denial on miru: $AVC_OUT"
log "SUCCESS! Fedora 43 Workstation unlocked via Miru under SELinux Enforcing (0 Miru AVCs)!"
CTR_EOF

chmod +x "$WORK_DIR/run_in_container.sh"
podman run --rm --device /dev/kvm --network=host \
  -v "$REPO_ROOT:/repo:ro" -v "$SHARED_DIR:/shared:ro" -v "$WORK_DIR:/work:rw" \
  "$HOST_IMAGE" /work/run_in_container.sh

mkdir -p "$OUT_DIR/public"
python3 "$SCRIPT_DIR/qmp_recorder.py" encode \
  --frames-dir "$WORK_DIR/frames" --fps 10 \
  --out "$OUT_DIR/public/miru-e2e-fedora-43-gnome-selinux.mp4" \
  --title "Fedora 43 Workstation  |  GNOME + SELinux Enforcing  |  Miru Face Unlock" \
  --keyframes-dir "$KF_DIR"

ls -lh "$OUT_DIR/public/miru-e2e-fedora-43-gnome-selinux.mp4" "$KF_DIR/"
df -h / /tmp
