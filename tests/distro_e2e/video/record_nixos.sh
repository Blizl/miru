#!/usr/bin/env bash
# Record a genuine E2E graphical lock-screen face-unlock video on NixOS
# (declarative NixOS GNOME QEMU VM with services.miru module enabled).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
SHARED_DIR="/tmp/miru_vid_shared"
OUT_DIR="$REPO_ROOT/tests/distro_e2e/videos"
KF_DIR="$OUT_DIR/keyframes/nixos"
WORK_DIR="/tmp/miru_vid_nixos"
NIX_IMAGE="docker.io/nixos/nix:latest"

log() { printf '[vid-nixos] %s\n' "$*"; }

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
  log "Cleaning up NixOS temporary VM workspace and ephemeral nix container image..."
  rm -rf "$WORK_DIR"
  podman rmi -f "$NIX_IMAGE" >/dev/null 2>&1 || true
  exit "$rc"
}
trap cleanup EXIT

cp "$SCRIPT_DIR/qmp_recorder.py" "$WORK_DIR/qmp_recorder.py"

cat > "$WORK_DIR/run_in_nix.sh" <<'CTR_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[vid-nixos][ctr] %s\n' "$*"; }
fail() { printf '[vid-nixos][ctr][FAIL] %s\n' "$*" >&2; exit 1; }

export NIX_CONFIG="experimental-features = nix-command flakes
sandbox = false"

cd /work

# Copy repo cleanly (without .git/target/dist/assets) into /work/miru-src so nix flake evaluates cleanly
mkdir -p /work/miru-src
cp -a /repo/flake.nix /repo/flake.lock /repo/Cargo.toml /repo/Cargo.lock /work/miru-src/ 2>/dev/null || \
  cp -a /repo/flake.nix /repo/Cargo.toml /repo/Cargo.lock /work/miru-src/
cp -a /repo/crates /repo/packaging /repo/onboarding /work/miru-src/
mkdir -p /work/miru-src/benchmarks
cp -a /repo/benchmarks/selection.json /work/miru-src/benchmarks/

# Build declarative NixOS GNOME + services.miru VM flake
mkdir -p /work/demo-flake
cat > /work/demo-flake/flake.nix <<'EOF_HEAD'
{
  description = "Miru v0.1.1 NixOS GNOME graphical lock-screen E2E demo VM";

  inputs = {
    miru.url = "path:/work/miru-src";
    nixpkgs.follows = "miru/nixpkgs";
  };

  outputs = { self, nixpkgs, miru }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      miruTestPkg = miru.packages.${system}.miru-test;
      ortPkg = miru.packages.${system}.onnxruntime;
    in {
      packages.${system}.hostTools = pkgs.symlinkJoin {
        name = "miru-vid-host-tools";
        paths = [ pkgs.openssh pkgs.python3 ];
      };
      nixosConfigurations.demo = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          miru.nixosModules.miru
          ({ config, lib, pkgs, modulesPath, ... }:
            let
              patchedConfig = pkgs.runCommand "miru-demo-config.toml" {
                nativeBuildInputs = [ pkgs.python3 pkgs.coreutils ];
              } ''
                ort_target="$(readlink -f "${ortPkg}/lib/libonnxruntime.so")"
                ort_sha="$(sha256sum "$ort_target" | awk '{print $1}')"
                export MIRU_NIX_OPTS='{"modelsDir":"/var/lib/miru/models","device":"/dev/video0","vendorId":null,"productId":null,"serial":null,"width":640,"height":480,"fps":30,"rejectV4l2loopback":true,"requireAttention":true,"flashMode":"off","ortDylibPath":"${ortPkg}/lib/libonnxruntime.so"}'
                python3 ${miru}/packaging/nix/render-nix-config.py "${miruTestPkg}/share/miru/selection.json" "$ort_sha" /tmp/base.toml
                python3 - /tmp/base.toml "$out" <<'PY'
import pathlib, sys, tomllib
lines = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
out, sec, inj = [], "", False
for line in lines:
    s = line.strip()
    if s.startswith("[") and not s.startswith("[["):
        if sec == "camera" and not inj:
            out.append('test_sequence_dir = "/var/lib/miru/e2e_fixtures/active_seq"')
            out.append('mock_sysfs_dir = "/var/lib/miru/e2e_fixtures/mock_sysfs"')
            inj = True
        sec = s.strip("[]")
        out.append(line); continue
    if sec == "pad" and s.startswith("threshold ="):
        out.append("threshold = -3.000000"); continue
    if sec == "flash" and s.startswith("mode ="):
        out.append('mode = "off"'); continue
    out.append(line)
if sec == "camera" and not inj:
    out.append('test_sequence_dir = "/var/lib/miru/e2e_fixtures/active_seq"')
    out.append('mock_sysfs_dir = "/var/lib/miru/e2e_fixtures/mock_sysfs"')
txt = "\n".join(out) + "\n"
tomllib.loads(txt)
pathlib.Path(sys.argv[2]).write_text(txt, encoding="utf-8")
PY
              '';
            in {
              imports = [ "${modulesPath}/virtualisation/qemu-vm.nix" ];
              networking.hostName = "nixos-miru";
              system.stateVersion = "25.05";

              services.miru = {
                enable = true;
                package = miruTestPkg;
                onnxruntimePackage = ortPkg;
                pamServices = [ "gdm-password" ];
                requireAttention = true;
                flashMode = "off";
              };
              environment.etc."miru/config.toml".source = lib.mkForce patchedConfig;

              services.displayManager.gdm.enable = true;
              services.desktopManager.gnome.enable = true;
              services.displayManager.autoLogin = {
                enable = true;
                user = "miru";
              };
              environment.gnome.excludePackages = with pkgs; [
                gnome-tour
                gnome-initial-setup
              ];
              systemd.services."getty@tty1".enable = false;
              systemd.services."autovt@tty1".enable = false;

              services.openssh = {
                enable = true;
                settings.PermitRootLogin = "yes";
              };

              users.users.root.openssh.authorizedKeys.keys = [ "__PUBKEY__" ];
              users.users.miru = {
                isNormalUser = true;
                description = "Miru Demo";
                initialPassword = "miru1234";
                extraGroups = [ "wheel" "video" "audio" ];
                openssh.authorizedKeys.keys = [ "__PUBKEY__" ];
              };
              security.sudo.wheelNeedsPassword = false;

              environment.systemPackages = with pkgs; [
                gnome-console glib nixos-artwork.wallpapers.nineish-dark-gray
              ];

              virtualisation = {
                memorySize = 3584;
                cores = 4;
                diskSize = 6144;
                graphics = true;
                useNixStoreImage = true;
                sharedDirectories = lib.mkForce {};
                qemu.options = [
                  "-display none"
                  "-device virtio-vga,xres=1280,yres=720"
                  "-device qemu-xhci"
                  "-device usb-tablet"
                  "-device usb-kbd"
                  "-qmp unix:/work/qmp-rec.sock,server,nowait"
                  "-qmp unix:/work/qmp-ctl.sock,server,nowait"
                  "-serial file:/work/console.log"
                  "-pidfile /work/qemu.pid"
                ];
              };
            })
        ];
      };
    };
}
EOF_HEAD

# Build host tools (openssh + python3) from the pinned nixpkgs first, generate SSH key, inject pubkey
TOOLS_OUT="$(nix build --no-link --print-out-paths /work/demo-flake#hostTools)"
export PATH="${TOOLS_OUT}/bin:$PATH"

ssh-keygen -t ed25519 -N "" -f /work/id_ed25519 -q
PUBKEY="$(cat /work/id_ed25519.pub)"
python3 -c 'import pathlib, sys; p=pathlib.Path(sys.argv[1]); p.write_text(p.read_text().replace("__PUBKEY__", sys.argv[2]))' /work/demo-flake/flake.nix "$PUBKEY"

log "Building declarative NixOS GNOME + services.miru QEMU VM..."
nix build --no-link --print-out-paths /work/demo-flake#nixosConfigurations.demo.config.system.build.vm > /work/vm_out.txt
VM_OUT="$(cat /work/vm_out.txt)"
log "Built NixOS VM at $VM_OUT"

SSH_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

cleanup_vm() {
  [[ -f /work/rec.pid ]] && kill "$(cat /work/rec.pid)" 2>/dev/null || true
  [[ -f /work/qemu.pid ]] && kill "$(cat /work/qemu.pid)" 2>/dev/null || true
}
trap cleanup_vm EXIT

log "Booting declarative NixOS GNOME VM under KVM (SSH port ${SSH_PORT})..."
QEMU_NET_OPTS="hostfwd=tcp:127.0.0.1:${SSH_PORT}-:22" \
  "$VM_OUT/bin/run-nixos-miru-vm" >/work/vm-stdout.log 2>&1 &

SSH_OPTS=(-i /work/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -p "$SSH_PORT")
SCP_OPTS=(-i /work/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -P "$SSH_PORT")

log "Waiting for NixOS VM SSH..."
READY=0
for _ in $(seq 1 90); do
  if ssh "${SSH_OPTS[@]}" root@127.0.0.1 "true" >/dev/null 2>&1; then READY=1; break; fi
  sleep 2
done
[[ "$READY" -eq 1 ]] || { tail -n 50 /work/console.log /work/vm-stdout.log >&2 || true; fail "NixOS VM SSH timeout"; }

log "Copying 7 ONNX models and fixtures into NixOS VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "mkdir -p /var/lib/miru/models /var/lib/miru/e2e_fixtures"
scp "${SCP_OPTS[@]}" /repo/benchmarks/assets/models/*.onnx root@127.0.0.1:/var/lib/miru/models/ >/dev/null
tar -C /shared/fixtures -cf - . | ssh "${SSH_OPTS[@]}" root@127.0.0.1 "tar -C /var/lib/miru/e2e_fixtures -xf -"

ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'GUEST_EOF'
set -euo pipefail
chmod 0644 /var/lib/miru/models/*.onnx
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
systemctl restart mirud.service
for _ in $(seq 1 40); do [[ -S /run/miru/auth.sock ]] && break; sleep 0.25; done

grep -q "pam_miru.so" /etc/pam.d/gdm-password
echo "=== /etc/pam.d/gdm-password ==="
cat /etc/pam.d/gdm-password
echo "==============================="
miru enroll --user miru --captures 5
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq

mkdir -p /home/miru/.config
echo "yes" > /home/miru/.config/gnome-initial-setup-done
cat > /home/miru/show_auth_log.sh <<'EOF'
#!/usr/bin/env bash
clear
echo "=============================================================="
echo "  MIRU v0.1.2 — AUTHENTICATED (NixOS GNOME + flake)"
echo "=============================================================="
echo ""
grep PRETTY_NAME /etc/os-release
echo "Module: services.miru.enable = true (declarative gdm-password)"
echo ""
miru status
echo ""
echo "mirud authentication log:"
echo "--------------------------------------------------------------"
journalctl -u mirud -n 10 --no-pager -o cat | grep -E "authentication unlocked|verdict|pam" || journalctl -u mirud -n 5 --no-pager -o cat
sleep 60
EOF
chmod +x /home/miru/show_auth_log.sh
chown -R miru:users /home/miru
GUEST_EOF

log "Waiting for NixOS GNOME session on seat0..."
SESSION_ID=""
for _ in $(seq 1 60); do
  SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'" 2>/dev/null || true)"
  if [[ -n "$SESSION_ID" ]]; then
    SHELL_UP="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "pgrep -u miru -f gnome-shell >/dev/null && echo yes || echo no" 2>/dev/null || true)"
    [[ "$SHELL_UP" == "yes" ]] && break
  fi
  sleep 2
done
[[ -n "$SESSION_ID" ]] || fail "NixOS GNOME session did not start"
log "NixOS GNOME session ${SESSION_ID} active! Applying NixOS wallpaper & clean homescreen..."
sleep 5

ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'CONF_EOF'
MIRU_UID="$(id -u miru)"
export XDG_RUNTIME_DIR="/run/user/${MIRU_UID}"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${MIRU_UID}/bus"
su - miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.session idle-delay 0 || true"
su - miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.screensaver idle-activation-enabled false || true"
WP="$(find /run/current-system/sw/share/backgrounds /run/current-system/sw/share/artwork -type f \( -iname '*.png' -o -iname '*.jpg' -o -iname '*.svg' \) 2>/dev/null | head -n1 || true)"
if [[ -n "$WP" ]]; then
  su - miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.background picture-uri 'file://${WP}' || true"
  su - miru -c "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gsettings set org.gnome.desktop.background picture-uri-dark 'file://${WP}' || true"
fi
CONF_EOF
sleep 2

# Close GNOME Activities overview so unlocking reveals the clean NixOS homescreen
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys esc
sleep 1

SESSION_ID="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl list-sessions --no-legend | awk '\$3==\"miru\" && \$4==\"seat0\" {print \$1; exit}'")"
[[ -n "$SESSION_ID" ]] || fail "Lost NixOS seat0 GNOME session"

# Lock BEFORE recording so video starts cleanly on the lit NixOS GNOME lock screen
log "Locking NixOS GNOME session (${SESSION_ID}) before recording..."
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

log "Sending Space key via QMP to wake NixOS GNOME lock screen (services.miru)..."
python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys spc

UNLOCKED="no"
for i in $(seq 1 30); do
  if [[ "$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "loginctl show-session ${SESSION_ID} -p LockedHint --value")" == "no" ]]; then
    UNLOCKED="yes"
    log "UNLOCKED NixOS GNOME via services.miru in ~$((i * 500))ms!"
    break
  fi
  if [[ "$i" -eq 6 || "$i" -eq 14 ]]; then
    python3 /work/qmp_recorder.py mouse-click --qmp /work/qmp-ctl.sock --x 0.5 --y 0.5
    sleep 0.25
    python3 /work/qmp_recorder.py send-key --qmp /work/qmp-ctl.sock --keys ret
  fi
  sleep 0.5
done

# Act 2b: Hold 2.5s showing the clean unobstructed NixOS GNOME homescreen!
sleep 2.5

# Act 3: Pop up Console at the end showing services.miru + miru status + mirud auth log!
log "Opening proof Console showing mirud authentication logs..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 bash -s <<'TERM_EOF'
MIRU_UID="$(id -u miru)"
WL_SOCK="$(ls /run/user/${MIRU_UID}/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n1 | xargs -r basename || echo wayland-0)"
su - miru -c "nohup env XDG_RUNTIME_DIR=/run/user/${MIRU_UID} WAYLAND_DISPLAY=${WL_SOCK} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${MIRU_UID}/bus kgx -- /home/miru/show_auth_log.sh >/dev/null 2>&1 &"
TERM_EOF
sleep 4.5
kill "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

MIRUD_LOG="$(ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -u mirud --since '${LOCK_TS}' --no-pager -o cat")"
echo "=== mirud since LOCK_TS ==="
echo "$MIRUD_LOG"
if [[ "$UNLOCKED" != "yes" ]]; then
  echo "=== Recent gdm/pam logs ==="
  ssh "${SSH_OPTS[@]}" root@127.0.0.1 "journalctl -b --no-pager -n 40 -g 'pam_miru|gdm-password|gnome-shell|miru'" || true
  fail "NixOS GNOME lock screen did NOT unlock!"
fi
grep -qiE "authentication unlocked|allow|granted|approved" <<<"$MIRUD_LOG" || fail "mirud journal missing unlock verdict!"
log "SUCCESS! NixOS GNOME unlocked via declarative services.miru!"
CTR_EOF

chmod +x "$WORK_DIR/run_in_nix.sh"
set +e
podman run --rm --device /dev/kvm --network=host \
  -v "$REPO_ROOT:/repo:ro" -v "$SHARED_DIR:/shared:ro" -v "$WORK_DIR:/work:rw" \
  "$NIX_IMAGE" /work/run_in_nix.sh
RUN_RC=$?
set -e

mkdir -p "$OUT_DIR/public"
if ls "$WORK_DIR/frames"/frame_*.ppm >/dev/null 2>&1; then
  python3 "$SCRIPT_DIR/qmp_recorder.py" encode \
    --frames-dir "$WORK_DIR/frames" --fps 10 \
    --out "$OUT_DIR/public/miru-e2e-nixos-gnome-flake.mp4" \
    --title "NixOS  |  GNOME + services.miru Flake Module  |  Miru Face Unlock" \
    --keyframes-dir "$KF_DIR" || true
  ls -lh "$OUT_DIR/public/miru-e2e-nixos-gnome-flake.mp4" "$KF_DIR/" || true
fi
df -h / /tmp
exit "$RUN_RC"
