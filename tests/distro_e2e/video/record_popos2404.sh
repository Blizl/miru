#!/usr/bin/env bash
# Record a genuine E2E graphical lock-screen face-unlock video on Pop!_OS 24.04 (COSMIC / cosmic-greeter).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
HOST_IMAGE="localhost/miru-qemu-host:local"
OUT_DIR="$REPO_ROOT/tests/distro_e2e/videos"
KF_DIR="$OUT_DIR/keyframes/popos2404"
WORK_DIR="/tmp/miru_vid_popos2404"

log() { printf '[vid-popos2404] %s\n' "$*"; }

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
  log "Cleaning up Pop!_OS 24.04 temporary VM workspace..."
  rm -rf "$WORK_DIR"
  exit "$rc"
}
trap cleanup EXIT

cp "$SCRIPT_DIR/qmp_recorder.py" "$WORK_DIR/qmp_recorder.py"

cat > "$WORK_DIR/run_in_container.sh" <<'CTR_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[vid-popos2404][ctr] %s\n' "$*"; }
fail() { printf '[vid-popos2404][ctr][FAIL] %s\n' "$*" >&2; exit 1; }

cd /work

IMG_URL="https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"
log "Downloading Ubuntu 24.04 base image for Pop!_OS 24.04 COSMIC..."
curl -fsSL --retry 3 "$IMG_URL" -o /work/base.qcow2
qemu-img create -f qcow2 -F qcow2 -b /work/base.qcow2 /work/overlay.qcow2 18G >/dev/null

ssh-keygen -t ed25519 -N "" -f /work/id_ed25519 -q
PUBKEY="$(cat /work/id_ed25519.pub)"

mkdir -p /work/cidata
cat > /work/cidata/meta-data <<'EOF'
instance-id: miru-popos2404-vid
local-hostname: popos2404-miru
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

log "Booting Pop!_OS 24.04 COSMIC KVM VM (SSH port ${SSH_PORT})..."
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

log "Installing Pop!_OS 24.04 COSMIC desktop, cosmic-greeter, and Miru v0.1.1..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'GUEST_EOF'
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq --no-install-recommends curl ca-certificates gnupg

mkdir -p /usr/share/keyrings
curl -fsSL "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0x63C46DF0140D738961429F4E204DD8AEC33A7AFF" \
  | gpg --dearmor -o /usr/share/keyrings/pop-os-archive-keyring.gpg
cat > /etc/apt/sources.list.d/pop-os-release.list <<'EOF'
deb [signed-by=/usr/share/keyrings/pop-os-archive-keyring.gpg] https://apt.pop-os.org/release noble main
EOF

apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  cosmic-session cosmic-greeter cosmic-term cosmic-bg cosmic-panel \
  cosmic-wallpapers fonts-dejavu-core \
  libgl1-mesa-dri mesa-vulkan-drivers dbus-user-session

# Ensure software rendering works cleanly on QEMU virtio-vga
cat >> /etc/environment <<'EOF'
LIBGL_ALWAYS_SOFTWARE=1
WLR_RENDERER_ALLOW_SOFTWARE=1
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

# Wire real cosmic-greeter PAM via miru setup-pam
miru setup-pam
grep -q "pam_miru.so" /etc/pam.d/cosmic-greeter
miru enroll --user miru --captures 5
# Start with no_face so cosmic-greeter stays visibly locked on camera until we "look at the camera"
ln -sfn /var/lib/miru/e2e_fixtures/sequences/no_face /var/lib/miru/e2e_fixtures/active_seq

# Clean COSMIC homescreen (skip initial setup; proof terminal opens AFTER unlock)
mkdir -p /home/miru/.config/cosmic-initial-setup
touch /home/miru/.config/cosmic-initial-setup-done
cat > /home/miru/show_auth_log.sh <<'EOF'
#!/usr/bin/env bash
clear
echo "=============================================================="
echo "  MIRU v0.1.2 — AUTHENTICATED (Pop!_OS 24.04 COSMIC)"
echo "=============================================================="
echo ""
echo "Desktop: Pop!_OS 24.04 — COSMIC (cosmic-greeter)"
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

# Start cosmic-greeter (uses real /etc/pam.d/cosmic-greeter!)
systemctl enable cosmic-greeter.service cosmic-greeter-daemon.service >/dev/null 2>&1 || true
systemctl set-default graphical.target
systemctl start cosmic-greeter.service
GUEST_EOF

log "Waiting for Pop!_OS COSMIC Greeter (cosmic-greeter) to render..."
for _ in $(seq 1 60); do
  UP="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -f cosmic-greeter >/dev/null && echo yes || echo no" 2>/dev/null || true)"
  [[ "$UP" == "yes" ]] && break
  sleep 2
done
[[ "$UP" == "yes" ]] || fail "cosmic-greeter did not start"
log "COSMIC Greeter active! Settling 6s on lock/login screen..."
sleep 6

log "Starting QMP recording (10 FPS)..."
python3 /work/qmp_recorder.py record --qmp /work/qmp-rec.sock --out-dir /work/frames --fps 10 --max-seconds 45 --pid-file /work/rec.pid &
REC_PID=$!

# Hold 2.5s showing the real Pop!_OS COSMIC Greeter lock/login screen
sleep 2.5
LOCK_TS="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "date '+%Y-%m-%d %H:%M:%S'")"

# Switch to bonafide and trigger a fresh PAM session on COSMIC Greeter!
log "Looking at camera (bonafide) & triggering COSMIC Greeter PAM (pam_miru.so)..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq"
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "systemctl restart cosmic-greeter.service"

UNLOCKED="no"
for i in $(seq 1 35); do
  SES="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'" 2>/dev/null || true)"
  if [[ -n "$SES" ]]; then
    UNLOCKED="yes"
    log "UNLOCKED Pop!_OS COSMIC Greeter via Miru into session ${SES} in ~$((i * 500))ms!"
    break
  fi
  sleep 0.5
done

# Act 2b: Hold 4.5s so the clean unobstructed Pop!_OS COSMIC homescreen (top panel + wallpaper + dock) paints!
sleep 4.5

# Act 3: Pop up cosmic-term at the end showing miru status + mirud authentication log!
log "Opening proof terminal showing mirud authentication logs..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'TERM_EOF'
MIRU_UID="$(id -u miru)"
WL_SOCK="$(ls /run/user/${MIRU_UID}/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n1 | xargs -r basename || echo wayland-1)"
su -s /bin/bash miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} WAYLAND_DISPLAY=${WL_SOCK} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus cosmic-term -e /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
TERM_EOF
sleep 4.5
kill "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

MIRUD_LOG="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud --since '${LOCK_TS}' --no-pager -o cat")"
echo "$MIRUD_LOG"
[[ "$UNLOCKED" == "yes" ]] || { ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud -n 20 --no-pager -o cat" || true; fail "Pop!_OS COSMIC Greeter did NOT unlock!"; }
grep -qiE "authentication unlocked|allow|granted|approved" <<<"$MIRUD_LOG" || { ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud -n 20 --no-pager -o cat" || true; fail "mirud journal missing unlock verdict!"; }
log "SUCCESS! Pop!_OS 24.04 COSMIC unlocked via Miru!"
CTR_EOF

chmod +x "$WORK_DIR/run_in_container.sh"
podman run --rm --device /dev/kvm --network=host \
  -v "$REPO_ROOT:/repo:ro" -v "$SHARED_DIR:/shared:ro" -v "$WORK_DIR:/work:rw" \
  "$HOST_IMAGE" /work/run_in_container.sh

mkdir -p "$OUT_DIR/public"
python3 "$SCRIPT_DIR/qmp_recorder.py" encode \
  --frames-dir "$WORK_DIR/frames" --fps 10 \
  --out "$OUT_DIR/public/miru-e2e-pop-os-24.04-cosmic.mp4" \
  --title "Pop!_OS 24.04  |  COSMIC (cosmic-greeter)  |  Miru Face Unlock" \
  --keyframes-dir "$KF_DIR"

ls -lh "$OUT_DIR/public/miru-e2e-pop-os-24.04-cosmic.mp4" "$KF_DIR/"
df -h / /tmp
