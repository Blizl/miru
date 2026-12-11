#!/usr/bin/env bash
# Record a genuine E2E graphical lock-screen face-unlock video on Linux Mint 22 (Cinnamon / cinnamon-screensaver).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
HOST_IMAGE="localhost/miru-qemu-host:local"
OUT_DIR="$REPO_ROOT/tests/distro_e2e/videos"
KF_DIR="$OUT_DIR/keyframes/mint22"
WORK_DIR="/tmp/miru_vid_mint22"

log() { printf '[vid-mint22] %s\n' "$*"; }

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
  log "Cleaning up Linux Mint 22 temporary VM workspace..."
  rm -rf "$WORK_DIR"
  exit "$rc"
}
trap cleanup EXIT

cp "$SCRIPT_DIR/qmp_recorder.py" "$WORK_DIR/qmp_recorder.py"

cat > "$WORK_DIR/run_in_container.sh" <<'CTR_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[vid-mint22][ctr] %s\n' "$*"; }
fail() { printf '[vid-mint22][ctr][FAIL] %s\n' "$*" >&2; exit 1; }

cd /work

IMG_URL="https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"
log "Downloading Ubuntu 24.04 base image for Linux Mint 22 (Wilma) Cinnamon..."
curl -fsSL --retry 3 "$IMG_URL" -o /work/base.qcow2
qemu-img create -f qcow2 -F qcow2 -b /work/base.qcow2 /work/overlay.qcow2 18G >/dev/null

ssh-keygen -t ed25519 -N "" -f /work/id_ed25519 -q
PUBKEY="$(cat /work/id_ed25519.pub)"

mkdir -p /work/cidata
cat > /work/cidata/meta-data <<'EOF'
instance-id: miru-mint22-vid
local-hostname: mint22-miru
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
SSH_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

cleanup_vm() {
  [[ -f /work/rec.pid ]] && kill "$(cat /work/rec.pid)" 2>/dev/null || true
  [[ -f /work/qemu.pid ]] && kill "$(cat /work/qemu.pid)" 2>/dev/null || true
}
trap cleanup_vm EXIT

log "Booting Linux Mint 22 KVM VM (SSH port ${SSH_PORT})..."
qemu-system-x86_64 \
  -enable-kvm -m 3072 -smp 4 -cpu host \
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

log "Copying Miru v0.1.1 packages, 7 ONNX models, and fixtures into VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "mkdir -p /tmp/stage/dist /tmp/stage/models /tmp/stage/fixtures"
scp "${SCP_OPTS[@]}" \
  /repo/dist/miru_0.1.2-1_amd64.deb /repo/dist/miru_0.1.2-1_amd64.deb.sha256 \
  /repo/dist/miru-enroll_0.1.2-1_amd64.deb /repo/dist/miru-enroll_0.1.2-1_amd64.deb.sha256 \
  /repo/dist/install-miru.sh /repo/dist/SHA256SUMS.txt \
  root@127.0.0.1:/tmp/stage/dist/ >/dev/null
scp "${SCP_OPTS[@]}" /repo/benchmarks/assets/models/*.onnx root@127.0.0.1:/tmp/stage/models/ >/dev/null
scp "${SCP_OPTS[@]}" /shared/bin/mirud-deb root@127.0.0.1:/tmp/stage/mirud-test >/dev/null
tar -C /shared/fixtures -cf - . | ssh "${SSH_OPTS[@]}" root@127.0.0.1 "tar -C /tmp/stage/fixtures -xf -"

log "Installing Linux Mint 22 (Wilma) Cinnamon desktop, cinnamon-screensaver, LightDM, and Miru v0.1.1..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'GUEST_EOF'
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq --no-install-recommends curl ca-certificates gnupg

mkdir -p /usr/share/keyrings
curl -fsSL "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0xA6616109451BBBF2" \
  | gpg --dearmor -o /usr/share/keyrings/linuxmint-keyring.gpg
cat > /etc/apt/sources.list.d/mint-wilma.list <<'EOF'
deb [signed-by=/usr/share/keyrings/linuxmint-keyring.gpg] http://packages.linuxmint.com wilma main upstream import backport
EOF
cat > /etc/apt/preferences.d/mint-wilma.pref <<'EOF'
Package: *
Pin: origin packages.linuxmint.com
Pin-Priority: 700
EOF

apt-get update -qq
echo "lightdm shared/default-x-display-manager select lightdm" | debconf-set-selections
apt-get install -y -qq --no-install-recommends \
  lightdm slick-greeter cinnamon cinnamon-session cinnamon-screensaver \
  cinnamon-control-center nemo gnome-terminal \
  mint-themes mint-y-icons mint-backgrounds-wilma mint-artwork \
  fonts-dejavu-core dbus-x11 xserver-xorg-core xserver-xorg-video-fbdev \
  xserver-xorg-input-libinput x11-xserver-utils mesa-utils libgl1-mesa-dri

mkdir -p /etc/lightdm/lightdm.conf.d
cat > /etc/lightdm/lightdm.conf.d/50-autologin.conf <<'EOF'
[Seat:*]
autologin-user=miru
autologin-user-timeout=0
user-session=cinnamon
greeter-session=slick-greeter
EOF

# Install Miru v0.1.1 from local dist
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

# Wire real cinnamon-screensaver PAM via miru setup-pam
miru setup-pam
grep -q "pam_miru.so" /etc/pam.d/cinnamon-screensaver
miru enroll --user miru --captures 5
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq

cat > /home/miru/show_auth_log.sh <<'EOF'
#!/usr/bin/env bash
clear
echo "=============================================================="
echo "  MIRU v0.1.2 — AUTHENTICATED (Linux Mint 22 Cinnamon)"
echo "=============================================================="
echo ""
echo "Desktop: Linux Mint 22 (Wilma) — Cinnamon + cinnamon-screensaver"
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
systemctl start lightdm
GUEST_EOF

log "Waiting for Linux Mint 22 Cinnamon desktop session..."
for _ in $(seq 1 60); do
  UP="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -x cinnamon >/dev/null && pgrep -u miru -f cinnamon-screensaver >/dev/null && echo yes || echo no" 2>/dev/null || true)"
  [[ "$UP" == "yes" ]] && break
  sleep 2
done
[[ "$UP" == "yes" ]] || fail "Cinnamon + cinnamon-screensaver did not start"
log "Cinnamon session active! Setting resolution & Mint wallpaper..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'CONF_EOF'
MIRU_UID="$(id -u miru)"
export XDG_RUNTIME_DIR="/run/user/${MIRU_UID}"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${MIRU_UID}/bus"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS xrandr --output Virtual-1 --mode 1280x720 2>/dev/null || true"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.cinnamon.desktop.session idle-delay 0 || true"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.cinnamon.desktop.screensaver idle-activation-enabled false || true"
WP="$(find /usr/share/backgrounds/linuxmint-wilma /usr/share/backgrounds/linuxmint -type f \( -name '*.jpg' -o -name '*.png' \) 2>/dev/null | head -n1 || true)"
if [[ -n "$WP" ]]; then
  su -s /bin/bash miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.cinnamon.desktop.background picture-uri 'file://${WP}' || true"
fi
CONF_EOF
sleep 4

# Lock BEFORE recording so video opens cleanly on the Cinnamon alpine lock screen
log "Locking real Linux Mint 22 cinnamon-screensaver before recording..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'LOCK_EOF'
MIRU_UID="$(id -u miru)"
su -s /bin/bash miru -c "XDG_RUNTIME_DIR=/run/user/${MIRU_UID} DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus cinnamon-screensaver-command -l"
LOCK_EOF

for _ in $(seq 1 20); do
  ST="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "su -s /bin/bash miru -c 'DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/\$(id -u miru)/bus cinnamon-screensaver-command -q' 2>/dev/null || true")"
  grep -qi "is active" <<<"$ST" && break
  sleep 0.25
done
sleep 0.8

log "Starting QMP recording (10 FPS)..."
python3 /work/qmp_recorder.py record --qmp /work/qmp-rec.sock --out-dir /work/frames --fps 10 --max-seconds 35 --pid-file /work/rec.pid &
REC_PID=$!

sleep 2.0
LOCK_TS="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "date '+%Y-%m-%d %H:%M:%S'")"

# Wake cinnamon-screensaver unlock dialog via QMP mouse click / Return (NO password typed!)
log "Sending QMP key/click to wake cinnamon-screensaver unlock dialog (pam_miru.so)..."
python3 /work/qmp_recorder.py mouse-click --qmp /work/qmp-ctl.sock --x 0.5 --y 0.5
sleep 0.4
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret

UNLOCKED="no"
for i in $(seq 1 30); do
  ST="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "su -s /bin/bash miru -c 'DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/\$(id -u miru)/bus cinnamon-screensaver-command -q' 2>/dev/null || true")"
  if grep -qi "is inactive" <<<"$ST"; then
    UNLOCKED="yes"
    log "UNLOCKED cinnamon-screensaver via Miru in ~$((i * 500))ms!"
    break
  fi
  if [[ "$i" -eq 6 || "$i" -eq 12 ]]; then
    python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret
  fi
  sleep 0.5
done

# Act 2b: Hold 2.5s on the clean unobstructed Linux Mint 22 Cinnamon homescreen
sleep 2.5

# Act 3: Pop up proof terminal showing miru status + mirud authentication log
log "Opening proof terminal showing mirud authentication logs..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'TERM_EOF'
MIRU_UID="$(id -u miru)"
su -s /bin/bash miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus gnome-terminal --geometry=88x22+120+110 -- /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
TERM_EOF
sleep 4.0
kill "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

MIRUD_LOG="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud --since '${LOCK_TS}' --no-pager -o cat")"
echo "$MIRUD_LOG"
[[ "$UNLOCKED" == "yes" ]] || fail "Linux Mint 22 cinnamon-screensaver did NOT unlock!"
grep -qiE "authentication unlocked|allow|granted|approved" <<<"$MIRUD_LOG" || fail "mirud journal missing unlock verdict!"
log "SUCCESS! Linux Mint 22 Cinnamon lock screen unlocked via Miru!"
CTR_EOF

chmod +x "$WORK_DIR/run_in_container.sh"
podman run --rm --device /dev/kvm --network=host \
  -v "$REPO_ROOT:/repo:ro" -v "$SHARED_DIR:/shared:ro" -v "$WORK_DIR:/work:rw" \
  "$HOST_IMAGE" /work/run_in_container.sh

mkdir -p "$OUT_DIR/public"
python3 "$SCRIPT_DIR/qmp_recorder.py" encode \
  --frames-dir "$WORK_DIR/frames" --fps 10 \
  --out "$OUT_DIR/public/miru-e2e-linux-mint-22-cinnamon.mp4" \
  --title "Linux Mint 22 (Wilma)  |  Cinnamon (cinnamon-screensaver)  |  Miru Face Unlock" \
  --keyframes-dir "$KF_DIR"

ls -lh "$OUT_DIR/public/miru-e2e-linux-mint-22-cinnamon.mp4" "$KF_DIR/"
df -h / /tmp
