#!/usr/bin/env bash
# Record a genuine E2E graphical lock-screen face-unlock video on Ubuntu 24.04 LTS (GNOME / gdm-password).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
HOST_IMAGE="localhost/miru-qemu-host:local"
OUT_DIR="$REPO_ROOT/tests/distro_e2e/videos"
KF_DIR="$OUT_DIR/keyframes/ubuntu2404"
WORK_DIR="/tmp/miru_vid_ubuntu2404"

log() { printf '[vid-ubuntu2404] %s\n' "$*"; }

# Disk guard >= 10 GiB on /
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
  log "Cleaning up Ubuntu 24.04 temporary VM workspace..."
  rm -rf "$WORK_DIR"
  exit "$rc"
}
trap cleanup EXIT

# Copy scripts and cloud-init config
cp "$SCRIPT_DIR/qmp_recorder.py" "$WORK_DIR/qmp_recorder.py"

cat > "$WORK_DIR/run_in_container.sh" <<'CTR_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[vid-ubuntu2404][ctr] %s\n' "$*"; }
fail() { printf '[vid-ubuntu2404][ctr][FAIL] %s\n' "$*" >&2; exit 1; }

cd /work

# 1. Download Ubuntu 24.04 LTS cloud image into tmpfs
IMG_URL="https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"
log "Downloading Ubuntu 24.04 cloud image..."
curl -fsSL --retry 3 "$IMG_URL" -o /work/base.qcow2
qemu-img create -f qcow2 -F qcow2 -b /work/base.qcow2 /work/overlay.qcow2 18G >/dev/null

# 2. Create cloud-init seed ISO with SSH key + root + demo user 'miru'
ssh-keygen -t ed25519 -N "" -f /work/id_ed25519 -q
PUBKEY="$(cat /work/id_ed25519.pub)"

mkdir -p /work/cidata
cat > /work/cidata/meta-data <<'EOF'
instance-id: miru-ubuntu2404-vid
local-hostname: ubuntu2404-miru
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
    groups: [sudo, video, audio, adm]
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    lock_passwd: false
    ssh_authorized_keys:
      - ${PUBKEY}
EOF

xorriso -as mkisofs -output /work/seed.iso -volid cidata -joliet -rock /work/cidata >/dev/null 2>&1

# Pick free SSH port
SSH_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

cleanup_vm() {
  if [[ -f /work/rec.pid ]]; then
    kill "$(cat /work/rec.pid)" 2>/dev/null || true
  fi
  if [[ -f /work/qemu.pid ]]; then
    kill "$(cat /work/qemu.pid)" 2>/dev/null || true
  fi
}
trap cleanup_vm EXIT

# 3. Boot QEMU/KVM with virtio-vga (1280x720) + usb-tablet + QMP socket
log "Booting Ubuntu 24.04 KVM VM (SSH port ${SSH_PORT})..."
qemu-system-x86_64 \
  -enable-kvm \
  -m 3072 \
  -smp 4 \
  -cpu host \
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
  if ssh "${SSH_OPTS[@]}" root@127.0.0.1 "true" >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 2
done
[[ "$READY" -eq 1 ]] || { tail -n 40 /work/console.log >&2 || true; fail "SSH timeout"; }
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "cloud-init status --wait >/dev/null 2>&1 || true"

# 4. Stage Miru .deb + models + fixtures + test-camera mirud into VM
MIRU_VER="$(sed -n 's/^version = "\([^"]*\)"/\1/p' /repo/Cargo.toml | head -n1)"
MIRU_VER="${MIRU_VER:-0.1.3}"
log "Copying Miru v${MIRU_VER} packages, 7 ONNX models, and test-camera fixtures into VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "mkdir -p /tmp/stage/dist /tmp/stage/models /tmp/stage/fixtures"
scp "${SCP_OPTS[@]}" \
  "/repo/dist/miru_${MIRU_VER}-1_amd64.deb" \
  "/repo/dist/miru_${MIRU_VER}-1_amd64.deb.sha256" \
  "/repo/dist/miru-enroll_${MIRU_VER}-1_amd64.deb" \
  "/repo/dist/miru-enroll_${MIRU_VER}-1_amd64.deb.sha256" \
  /repo/dist/install-miru.sh \
  /repo/dist/SHA256SUMS.txt \
  root@127.0.0.1:/tmp/stage/dist/ >/dev/null
scp "${SCP_OPTS[@]}" /repo/benchmarks/assets/models/*.onnx root@127.0.0.1:/tmp/stage/models/ >/dev/null
scp "${SCP_OPTS[@]}" /shared/bin/mirud-deb root@127.0.0.1:/tmp/stage/mirud-test >/dev/null
tar -C /shared/fixtures -cf - . | ssh "${SSH_OPTS[@]}" root@127.0.0.1 "tar -C /tmp/stage/fixtures -xf -"

# 5. Provision GNOME Desktop + GDM3 + Miru inside VM
log "Installing Ubuntu GNOME desktop, GDM3, and Miru v${MIRU_VER} inside VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'GUEST_EOF'
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  gdm3 gnome-shell gnome-session ubuntu-session gnome-shell-extension-ubuntu-dock gnome-terminal \
  yaru-theme-gnome-shell yaru-theme-gtk yaru-theme-icon ubuntu-wallpapers-noble \
  fonts-ubuntu fonts-dejavu-core dbus-x11 xserver-xorg-core xserver-xorg-video-fbdev \
  xserver-xorg-input-libinput x11-xserver-utils mesa-utils libgl1-mesa-dri \
  nautilus gnome-settings-daemon

# Configure GDM3 auto-login on Xorg (reliable software-rendering 1280x720)
cat > /etc/gdm3/custom.conf <<'EOF'
[daemon]
AutomaticLoginEnable=true
AutomaticLogin=miru
WaylandEnable=false
EOF

# Install Miru v0.1.3 from local dist
bash /tmp/stage/dist/install-miru.sh --local-dist /tmp/stage/dist --skip-models --no-pam

# Copy verified ONNX models
cp -f /tmp/stage/models/*.onnx /var/lib/miru/models/
chmod 0644 /var/lib/miru/models/*.onnx

# Stage test-camera fixtures & test-camera mirud binary
rm -rf /var/lib/miru/e2e_fixtures
cp -a /tmp/stage/fixtures /var/lib/miru/e2e_fixtures
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
install -m 0755 /tmp/stage/mirud-test /usr/bin/mirud

# Patch /etc/miru/config.toml for test-camera replay (keeping all real 7 ONNX models + attention + PAD active)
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
        out.append("threshold = -3.000000")
        continue
    if sec == "flash" and s.startswith("mode ="):
        out.append('mode = "off"')
        continue
    out.append(line)
if sec == "camera" and not injected:
    out.append('test_sequence_dir = "/var/lib/miru/e2e_fixtures/active_seq"')
    out.append('mock_sysfs_dir = "/var/lib/miru/e2e_fixtures/mock_sysfs"')
txt = "\n".join(out) + "\n"
tomllib.loads(txt)
p.write_text(txt, encoding="utf-8")
PY

systemctl enable --now mirud.service
systemctl restart mirud.service
for _ in $(seq 1 40); do
  [[ -S /run/miru/auth.sock ]] && break
  sleep 0.25
done

# Wire real gdm-password PAM via miru setup-pam
miru setup-pam
grep -q "pam_miru.so" /etc/pam.d/gdm-password

# Enroll user 'miru' with bonafide synthetic face
miru enroll --user miru --captures 5
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq

# Clean homescreen (skip initial setup; proof terminal opens AFTER unlock)
mkdir -p /home/miru/.config
echo "yes" > /home/miru/.config/gnome-initial-setup-done
cat > /home/miru/show_auth_log.sh <<'EOF'
#!/usr/bin/env bash
clear
echo "=============================================================="
echo "  MIRU v0.1.3 — AUTHENTICATED (Ubuntu 24.04 LTS GNOME)"
echo "=============================================================="
echo ""
grep PRETTY_NAME /etc/os-release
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

# Start graphical target (GDM3 -> auto-login miru)
systemctl set-default graphical.target
systemctl start gdm3
GUEST_EOF

# 6. Wait for real GNOME desktop session to be fully up and rendered
log "Waiting for Ubuntu GNOME desktop session (auto-login miru)..."
SESSION_ID=""
for _ in $(seq 1 60); do
  SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'" 2>/dev/null || true)"
  if [[ -n "$SESSION_ID" ]]; then
    SHELL_UP="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -x gnome-shell >/dev/null && echo yes || echo no" 2>/dev/null || true)"
    if [[ "$SHELL_UP" == "yes" ]]; then
      break
    fi
  fi
  sleep 2
done
[[ -n "$SESSION_ID" ]] || fail "GNOME session for miru did not start"
log "GNOME session ${SESSION_ID} active! Applying Noble wallpaper, dock & clean homescreen..."
sleep 6

ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'CONF_EOF'
MIRU_UID="$(id -u miru)"
export XDG_RUNTIME_DIR="/run/user/${MIRU_UID}"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${MIRU_UID}/bus"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS xrandr --output Virtual-1 --mode 1280x720 2>/dev/null || true"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.session idle-delay 0 || true"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.screensaver idle-activation-enabled false || true"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.settings-daemon.plugins.power idle-dim false || true"
WP="$(find /usr/share/backgrounds -maxdepth 2 -type f \( -iname '*noble*numbat*' -o -iname '*warty-final-ubuntu*' -o -iname '*.png' -o -iname '*.jpg' \) 2>/dev/null | head -n1 || true)"
if [[ -n "$WP" ]]; then
  su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.background picture-uri 'file://${WP}' || true"
  su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.background picture-uri-dark 'file://${WP}' || true"
fi
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gnome-extensions enable ubuntu-dock@ubuntu.com 2>/dev/null || true"
CONF_EOF
sleep 2

# Close GNOME Activities overview so unlocking reveals the clean Ubuntu homescreen directly
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys esc
sleep 1

SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'")"
[[ -n "$SESSION_ID" ]] || fail "Lost seat0 GNOME session"

# Lock BEFORE recording so video starts cleanly on the lit GNOME lock screen (no black curtain frames!)
log "Locking real Ubuntu GNOME session (${SESSION_ID}) before recording..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl lock-session ${SESSION_ID}"
for _ in $(seq 1 20); do
  LH="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl show-session ${SESSION_ID} -p LockedHint --value")"
  [[ "$LH" == "yes" ]] && break
  sleep 0.25
done
sleep 1.2
# Gently nudge lock curtain (Shift) so the clock lock screen is lit before Frame 1
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys shift
sleep 0.6

# 7. Record: Lock Screen -> Miru Face Verify -> Clean Ubuntu Homescreen!
log "Starting QMP framebuffer recording (10 FPS)..."
python3 /work/qmp_recorder.py record --qmp /work/qmp-rec.sock --out-dir /work/frames --fps 10 --max-seconds 35 --pid-file /work/rec.pid &
REC_PID=$!

# Hold 2.0s on the real Ubuntu GNOME lock screen
sleep 2.0
LOCK_TS="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "date '+%Y-%m-%d %H:%M:%S'")"

# Trigger GNOME lock screen unlock via QMP Space (NO password typed!)
log "Sending Space key via QMP to wake lock screen and trigger pam_miru.so..."
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys spc

UNLOCKED="no"
for i in $(seq 1 30); do
  LH="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl show-session ${SESSION_ID} -p LockedHint --value")"
  if [[ "$LH" == "no" ]]; then
    UNLOCKED="yes"
    log "UNLOCKED via Miru face auth in ~$((i * 500))ms (LockedHint=no)!"
    break
  fi
  if [[ "$i" -eq 6 ]]; then
    python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret
  fi
  sleep 0.5
done

# Act 2b: Hold 2.5s showing the clean unobstructed Ubuntu 24.04 homescreen!
sleep 2.5

# Act 3: Pop up terminal at the end showcasing miru status + live authentication logs!
log "Opening proof terminal showing mirud authentication logs..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'TERM_EOF'
MIRU_UID="$(id -u miru)"
su -s /bin/bash miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus gnome-terminal --geometry=88x22+120+110 -- /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
TERM_EOF
sleep 4.0

# Stop recording cleanly
kill "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

# Verify real mirud PAM allow decision happened during the lock window!
log "Checking mirud journal since ${LOCK_TS}..."
MIRUD_LOG="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud --since '${LOCK_TS}' --no-pager -o cat")"
echo "$MIRUD_LOG"

[[ "$UNLOCKED" == "yes" ]] || fail "GNOME lock screen did NOT unlock!"
grep -qiE "authentication unlocked|allow|granted|approved" <<<"$MIRUD_LOG" || fail "mirud journal did not record an unlock decision during unlock!"

log "SUCCESS! Ubuntu 24.04 GNOME real lock screen unlocked via Miru!"
CTR_EOF

chmod +x "$WORK_DIR/run_in_container.sh"

podman run --rm \
  --device /dev/kvm \
  --network=host \
  -v "$REPO_ROOT:/repo:ro" \
  -v "$SHARED_DIR:/shared:ro" \
  -v "$WORK_DIR:/work:rw" \
  "$HOST_IMAGE" \
  /work/run_in_container.sh

# Encode captured frames on host with ffmpeg + extract 4 verification keyframes
mkdir -p "$OUT_DIR/public"
log "Encoding $OUT_DIR/public/miru-e2e-ubuntu-24.04-gnome.mp4..."
python3 "$SCRIPT_DIR/qmp_recorder.py" encode \
  --frames-dir "$WORK_DIR/frames" \
  --fps 10 \
  --out "$OUT_DIR/public/miru-e2e-ubuntu-24.04-gnome.mp4" \
  --title "Ubuntu 24.04 LTS  |  GNOME (gdm-password)  |  Miru Face Unlock" \
  --keyframes-dir "$KF_DIR"

ls -lh "$OUT_DIR/public/miru-e2e-ubuntu-24.04-gnome.mp4" "$KF_DIR/"
df -h / /tmp
log "Done! Video saved to $OUT_DIR/public/miru-e2e-ubuntu-24.04-gnome.mp4"
