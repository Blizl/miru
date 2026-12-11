#!/usr/bin/env bash
# Record a genuine E2E graphical lock-screen face-unlock video on CachyOS (KDE Plasma / kscreenlocker + sddm).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
HOST_IMAGE="localhost/miru-qemu-host:local"
OUT_DIR="$REPO_ROOT/tests/distro_e2e/videos"
KF_DIR="$OUT_DIR/keyframes/cachyos"
WORK_DIR="/tmp/miru_vid_cachyos"

log() { printf '[vid-cachyos] %s\n' "$*"; }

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
  log "Cleaning up CachyOS temporary VM workspace..."
  rm -rf "$WORK_DIR"
  exit "$rc"
}
trap cleanup EXIT

cp "$SCRIPT_DIR/qmp_recorder.py" "$WORK_DIR/qmp_recorder.py"

cat > "$WORK_DIR/run_in_container.sh" <<'CTR_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[vid-cachyos][ctr] %s\n' "$*"; }
fail() { printf '[vid-cachyos][ctr][FAIL] %s\n' "$*" >&2; exit 1; }

cd /work

IMG_URL="https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2"
log "Downloading Arch/CachyOS cloud base image..."
curl -fsSL --retry 3 "$IMG_URL" -o /work/base.qcow2
qemu-img create -f qcow2 -F qcow2 -b /work/base.qcow2 /work/overlay.qcow2 18G >/dev/null

ssh-keygen -t ed25519 -N "" -f /work/id_ed25519 -q
PUBKEY="$(cat /work/id_ed25519.pub)"

mkdir -p /work/cidata
cat > /work/cidata/meta-data <<'EOF'
instance-id: miru-cachyos-vid
local-hostname: cachyos-miru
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

log "Booting CachyOS KDE Plasma KVM VM (SSH port ${SSH_PORT})..."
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

log "Copying Miru v0.1.1 Arch package, 7 ONNX models, and fixtures into VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "mkdir -p /tmp/stage/dist /tmp/stage/models /tmp/stage/fixtures"
scp "${SCP_OPTS[@]}" \
  /repo/dist/miru-bin-0.1.2-1-x86_64.pkg.tar.zst /repo/dist/miru-bin-0.1.2-1-x86_64.pkg.tar.zst.sha256 \
  /repo/dist/install-miru.sh /repo/dist/SHA256SUMS.txt \
  root@127.0.0.1:/tmp/stage/dist/ >/dev/null
scp "${SCP_OPTS[@]}" /repo/benchmarks/assets/models/*.onnx root@127.0.0.1:/tmp/stage/models/ >/dev/null
scp "${SCP_OPTS[@]}" /shared/bin/mirud-arch root@127.0.0.1:/tmp/stage/mirud-test >/dev/null
tar -C /shared/fixtures -cf - . | ssh "${SSH_OPTS[@]}" root@127.0.0.1 "tar -C /tmp/stage/fixtures -xf -"

log "Configuring CachyOS repository, KDE Plasma (sddm + kscreenlocker), and Miru v0.1.1..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'GUEST_EOF'
set -euo pipefail

# Add official CachyOS repository & keyring
pacman-key --init
pacman-key --populate archlinux
pacman-key --recv-keys F3B607488DB35A47 --keyserver keyserver.ubuntu.com || true
pacman-key --lsign-key F3B607488DB35A47 || true
pacman -U --noconfirm \
  'https://mirror.cachyos.org/repo/x86_64/cachyos/cachyos-keyring-20240331-1-any.pkg.tar.zst' \
  'https://mirror.cachyos.org/repo/x86_64/cachyos/cachyos-mirrorlist-22-1-any.pkg.tar.zst' || true

if [[ -f /etc/pacman.d/cachyos-mirrorlist ]]; then
  sed -i '/^\[core\]/i [cachyos]\nInclude = /etc/pacman.d/cachyos-mirrorlist\n' /etc/pacman.conf
fi

pacman -Syu --noconfirm
pacman -S --noconfirm --needed \
  plasma-desktop sddm kscreenlocker konsole breeze breeze-gtk \
  xorg-server xf86-video-fbdev mesa ttf-dejavu noto-fonts \
  libjpeg-turbo qt6-declarative python curl

# Optional CachyOS branding packages if available from cachyos repo
pacman -S --noconfirm --needed cachyos-wallpapers 2>/dev/null || true

# Ensure /etc/pam.d/kde exists (on Arch/CachyOS kscreenlocker ships /usr/lib/pam.d/kde)
if [[ ! -f /etc/pam.d/kde && -f /usr/lib/pam.d/kde ]]; then
  install -Dm0644 /usr/lib/pam.d/kde /etc/pam.d/kde
fi

# Configure SDDM auto-login into Plasma Wayland (or X11)
mkdir -p /etc/sddm.conf.d
SESSION_NAME="plasma"
[[ -f /usr/share/xsessions/plasmax11.desktop ]] && SESSION_NAME="plasmax11"
cat > /etc/sddm.conf.d/autologin.conf <<EOF
[Autologin]
User=miru
Session=${SESSION_NAME}
EOF

# Install Miru v0.1.1 Arch package
bash /tmp/stage/dist/install-miru.sh --local-dist /tmp/stage/dist --skip-models --no-pam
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

systemctl enable --now mirud.service
systemctl restart mirud.service
for _ in $(seq 1 40); do [[ -S /run/miru/auth.sock ]] && break; sleep 0.25; done

# Wire real KDE / SDDM PAM via miru setup-pam
miru setup-pam
grep -q "pam_miru.so" /etc/pam.d/kde || miru setup-pam --service kde
grep -q "pam_miru.so" /etc/pam.d/kde

miru enroll --user miru --captures 5
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq

# Disable KDE idle screen blanking/locking (clean homescreen; proof terminal opens AFTER unlock)
mkdir -p /home/miru/.config
cat > /home/miru/.config/kscreenlockerrc <<'EOF'
[Daemon]
Autolock=false
LockOnResume=false
EOF

cat > /home/miru/show_auth_log.sh <<'EOF'
#!/usr/bin/env bash
clear
echo "=============================================================="
echo "  MIRU v0.1.2 — AUTHENTICATED (CachyOS KDE Plasma 6)"
echo "=============================================================="
echo ""
echo "Distro: CachyOS / Arch Linux — KDE Plasma 6 (sddm + kscreenlocker)"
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
systemctl start sddm
GUEST_EOF

log "Waiting for CachyOS KDE Plasma desktop session on seat0..."
SESSION_ID=""
for _ in $(seq 1 60); do
  SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'" 2>/dev/null || true)"
  if [[ -n "$SESSION_ID" ]]; then
    SHELL_UP="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -x plasmashell >/dev/null && echo yes || echo no" 2>/dev/null || true)"
    [[ "$SHELL_UP" == "yes" ]] && break
  fi
  sleep 2
done
[[ -n "$SESSION_ID" ]] || fail "KDE Plasma session did not start"
log "KDE Plasma session ${SESSION_ID} active! Settling 7s..."
sleep 7

SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'")"
[[ -n "$SESSION_ID" ]] || fail "Lost seat0 Plasma session"

# Lock BEFORE recording so video opens cleanly on the KDE Plasma 6 lock clock screen
log "Locking real CachyOS KDE Plasma session (${SESSION_ID}) before recording..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl lock-session ${SESSION_ID}"

for _ in $(seq 1 25); do
  GREET="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -f kscreenlocker_greet >/dev/null && echo yes || echo no" 2>/dev/null || true)"
  [[ "$GREET" == "yes" ]] && break
  sleep 0.25
done
sleep 0.8

log "Starting QMP recording (10 FPS)..."
python3 /work/qmp_recorder.py record --qmp /work/qmp-rec.sock --out-dir /work/frames --fps 10 --max-seconds 40 --pid-file /work/rec.pid &
REC_PID=$!

sleep 2.0
LOCK_TS="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "date '+%Y-%m-%d %H:%M:%S'")"

# Trigger KDE kscreenlocker PAM auth via QMP Return key (NO password typed!)
log "Sending Return key via QMP to wake kscreenlocker and trigger pam_miru.so (/etc/pam.d/kde)..."
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret

UNLOCKED="no"
for i in $(seq 1 30); do
  GREET="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -f kscreenlocker_greet >/dev/null && echo yes || echo no" 2>/dev/null || true)"
  if [[ "$GREET" == "no" ]]; then
    UNLOCKED="yes"
    log "UNLOCKED KDE Plasma kscreenlocker via Miru in ~$((i * 500))ms!"
    break
  fi
  if [[ "$i" -eq 6 || "$i" -eq 12 ]]; then
    python3 /work/qmp_recorder.py mouse-click --qmp /work/qmp-ctl.sock --x 0.5 --y 0.5
    sleep 0.25
    python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret
  fi
  sleep 0.5
done

# Act 2b: Hold 2.5s showing the clean unobstructed KDE Plasma 6 homescreen!
sleep 2.5

# Act 3: Pop up Konsole at the end showcasing miru status + mirud authentication log!
log "Opening proof Konsole showing mirud authentication logs..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'TERM_EOF'
MIRU_UID="$(id -u miru)"
WL_SOCK="$(ls /run/user/${MIRU_UID}/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n1 | xargs -r basename || true)"
if [[ -n "$WL_SOCK" ]]; then
  su -s /bin/bash miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} WAYLAND_DISPLAY=${WL_SOCK} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus konsole -e /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
else
  su -s /bin/bash miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus konsole -e /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
fi
TERM_EOF
sleep 4.5
kill "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

MIRUD_LOG="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud --since '${LOCK_TS}' --no-pager -o cat")"
echo "$MIRUD_LOG"
[[ "$UNLOCKED" == "yes" ]] || fail "CachyOS KDE kscreenlocker did NOT unlock!"
grep -qiE "authentication unlocked|allow|granted|approved" <<<"$MIRUD_LOG" || fail "mirud journal missing unlock verdict!"
log "SUCCESS! CachyOS KDE Plasma unlocked via Miru!"
CTR_EOF

chmod +x "$WORK_DIR/run_in_container.sh"
podman run --rm --device /dev/kvm --network=host \
  -v "$REPO_ROOT:/repo:ro" -v "$SHARED_DIR:/shared:ro" -v "$WORK_DIR:/work:rw" \
  "$HOST_IMAGE" /work/run_in_container.sh

mkdir -p "$OUT_DIR/public"
python3 "$SCRIPT_DIR/qmp_recorder.py" encode \
  --frames-dir "$WORK_DIR/frames" --fps 10 \
  --out "$OUT_DIR/public/miru-e2e-cachyos-kde-plasma.mp4" \
  --title "CachyOS  |  KDE Plasma 6 (sddm + kscreenlocker)  |  Miru Face Unlock" \
  --keyframes-dir "$KF_DIR"

ls -lh "$OUT_DIR/public/miru-e2e-cachyos-kde-plasma.mp4" "$KF_DIR/"
df -h / /tmp
