#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/../lib/common.sh"

DISTRO="fedora_vm"
require_free_disk_gb 10
require_host_prereqs

if [[ ! -r /dev/kvm || ! -w /dev/kvm ]]; then
  e2e_err "/dev/kvm is not accessible rw; required for Fedora SELinux Enforcing QEMU/KVM E2E."
  exit 1
fi

PRE_DISK="$(disk_free_human)"
WORK_TMP="$(mktemp -d "/tmp/miru_e2e_${DISTRO}.XXXXXX")"
SNAP_BEFORE="$WORK_TMP/host_before.json"
SNAP_AFTER="$WORK_TMP/host_after.json"
FIXTURES_DIR="$WORK_TMP/fixtures"
OUT_DIR="$WORK_TMP/out"
DETAILS_JSON="$WORK_TMP/details.json"
LOG_FILE="$REPORTS_DIR/${DISTRO}.log"
mkdir -p "$OUT_DIR"

HOST_OK="false"
CLEANUP_OK="false"

_fedora_cleanup() {
  local rc=$?
  set +e
  e2e_log "Running cleanup & prune for ${DISTRO}..."
  if prune_podman_and_tmp "$WORK_TMP"; then
    CLEANUP_OK="true"
  else
    CLEANUP_OK="false"
  fi
  return "$rc"
}
trap _fedora_cleanup EXIT

snapshot_host_state "$SNAP_BEFORE"
e2e_log "Generating deterministic synthetic fixtures for ${DISTRO}..."
python3 "$E2E_DIR/gen_fixtures.py" --out-dir "$FIXTURES_DIR" >"$WORK_TMP/fixtures.log"

BASE_IMAGE="${MIRU_FEDORA_HOST_IMAGE:-quay.io/fedora/fedora:43}"
e2e_log "Launching ephemeral QEMU/KVM host container (${BASE_IMAGE}) for Fedora VM E2E..."

cat > "$WORK_TMP/run_inner.sh" <<'OUTER_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[fedora_vm][host-ctr] %s\n' "$*"; }
fail() { printf '[fedora_vm][host-ctr][FAIL] %s\n' "$*" >&2; exit 1; }

log "Installing QEMU/KVM, cloud-init ISO tools, SSH, and Rust toolchain dependencies..."
dnf install -y --setopt=install_weak_deps=False \
  qemu-system-x86 qemu-img xorriso openssh-clients tar \
  curl ca-certificates python3 gcc pkgconf-pkg-config \
  pam-devel turbojpeg-devel

export CARGO_HOME=/tmp/cargo-home
export RUSTUP_HOME=/tmp/rustup-home
export CARGO_TARGET_DIR=/tmp/cargo-target
curl -fsSL https://sh.rustup.rs -o /tmp/rustup-init.sh
sh /tmp/rustup-init.sh -y --default-toolchain stable --profile minimal --no-modify-path
export PATH="$CARGO_HOME/bin:$PATH"

log "Building transient Fedora test-camera mirud binary..."
mkdir -p /tmp/miru-src
cp -a /src/Cargo.toml /src/Cargo.lock /tmp/miru-src/
cp -a /src/crates /tmp/miru-src/
(cd /tmp/miru-src && cargo build --release --locked -p face-daemon --features test-camera)
test -x /tmp/cargo-target/release/mirud

mkdir -p /tmp/vm
cd /tmp/vm

log "Resolving Fedora Cloud Base 43 qcow2 image..."
QCOW_URL="$(python3 - <<'PY'
import json, re, urllib.request
try:
    data = json.loads(urllib.request.urlopen("https://fedoraproject.org/releases.json", timeout=30).read().decode("utf-8", "replace"))
    for entry in data:
        if str(entry.get("version")) == "43" and entry.get("arch") == "x86_64" and entry.get("variant") == "Cloud":
            link = str(entry.get("link", ""))
            if "Fedora-Cloud-Base-Generic-43-" in link and link.endswith(".x86_64.qcow2"):
                print(link)
                raise SystemExit(0)
except Exception:
    pass
base = "https://download.fedoraproject.org/pub/fedora/linux/releases/43/Cloud/x86_64/images/"
html = urllib.request.urlopen(base, timeout=30).read().decode("utf-8", "replace")
m = re.findall(r'href="(?:\./)?(Fedora-Cloud-Base-Generic-43-[^"]+\.x86_64\.qcow2)"', html)
if not m:
    raise SystemExit("Could not find Fedora 43 Cloud Base qcow2 on mirror")
print(base + m[0])
PY
)"
log "Downloading $QCOW_URL ..."
curl -fL --retry 3 "$QCOW_URL" -o /tmp/vm/base.qcow2
qemu-img create -f qcow2 -b /tmp/vm/base.qcow2 -F qcow2 /tmp/vm/overlay.qcow2 10G

ssh-keygen -t ed25519 -N "" -f /tmp/vm/id_ed25519 >/dev/null
PUBKEY="$(cat /tmp/vm/id_ed25519.pub)"

cat > /tmp/vm/meta-data <<'EOF'
instance-id: miru-fedora-e2e-01
local-hostname: miru-fedora-e2e
EOF

cat > /tmp/vm/user-data <<EOF
#cloud-config
disable_root: false
ssh_pwauth: true
chpasswd:
  expire: false
  list: |
    mirutest:mirutestpw
users:
  - name: root
    ssh_authorized_keys:
      - ${PUBKEY}
  - name: mirutest
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    lock_passwd: false
    ssh_authorized_keys:
      - ${PUBKEY}
EOF

xorriso -as genisoimage -output /tmp/vm/seed.iso -volid cidata -joliet -rock /tmp/vm/user-data /tmp/vm/meta-data

SSH_PORT="$(python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
)"

cleanup_vm() {
  if [[ -f /tmp/vm/qemu.pid ]]; then
    local pid
    pid="$(cat /tmp/vm/qemu.pid 2>/dev/null || true)"
    if [[ -n "$pid" ]]; then
      kill "$pid" >/dev/null 2>&1 || true
    fi
  fi
}
trap cleanup_vm EXIT

log "Booting Fedora Cloud Base VM under KVM on SSH port ${SSH_PORT}..."
qemu-system-x86_64 \
  -enable-kvm \
  -m 2048 \
  -smp 2 \
  -cpu host \
  -drive file=/tmp/vm/overlay.qcow2,if=virtio \
  -drive file=/tmp/vm/seed.iso,media=cdrom,readonly=on \
  -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:${SSH_PORT}-:22" \
  -device virtio-net-pci,netdev=net0 \
  -display none \
  -serial file:/tmp/vm/console.log \
  -pidfile /tmp/vm/qemu.pid \
  -daemonize

SSH_OPTS=(-i /tmp/vm/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -p "$SSH_PORT")
SCP_OPTS=(-i /tmp/vm/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -P "$SSH_PORT")

log "Waiting for SSH readiness..."
READY=0
for _ in $(seq 1 90); do
  if ssh "${SSH_OPTS[@]}" root@127.0.0.1 "true" >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 2
done
if [[ "$READY" -ne 1 ]]; then
  tail -n 60 /tmp/vm/console.log >&2 || true
  fail "Fedora VM did not become SSH-reachable within 180s"
fi

log "Waiting for cloud-init completion inside VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "cloud-init status --wait >/dev/null 2>&1 || true"

cat > /tmp/vm/vm_inner.sh <<'VM_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[fedora_vm][guest] %s\n' "$*"; }
fail() { printf '[fedora_vm][guest][FAIL] %s\n' "$*" >&2; exit 1; }

# 1. Verify Fedora 42/43 and SELinux Enforcing
cat /etc/fedora-release
grep -qE 'release (42|43)\b' /etc/fedora-release || fail "Unexpected Fedora release: $(cat /etc/fedora-release)"
[[ "$(getenforce)" == "Enforcing" ]] || fail "Expected SELinux Enforcing, got $(getenforce)"

# 2. Install minimal required packages (+ gdm if VM disk >= 3 GiB free)
dnf install -y --setopt=install_weak_deps=False \
  authselect pam-devel gcc audit policycoreutils-python-utils tar

VM_AVAIL_KB="$(df -Pk / | awk 'NR==2 {print $4}')"
GDM_TESTED="false"
if (( VM_AVAIL_KB >= 3145728 )); then
  if dnf install -y --setopt=install_weak_deps=False gdm; then
    GDM_TESTED="true"
  fi
fi

systemctl enable --now auditd >/dev/null 2>&1 || service auditd start >/dev/null 2>&1 || true
TS_DATE="$(LC_ALL=C date '+%m/%d/%Y')"
TS_TIME="$(LC_ALL=C date '+%H:%M:%S')"
sleep 1

# 3. Install Miru RPM via quick-install.sh --local-dist
bash /tmp/e2e_stage/quick-install.sh --local-dist /tmp/e2e_stage/dist --skip-models --no-pam

# 4. Verify SELinux module & file contexts
semodule -l | grep -qE '^miru\b' || fail "SELinux module 'miru' not loaded"
ls -Z /usr/bin/mirud | grep -q 'mirud_exec_t' || fail "Bad SELinux context on /usr/bin/mirud: $(ls -Z /usr/bin/mirud)"
ls -Zd /etc/miru | grep -q 'miru_etc_t' || fail "Bad SELinux context on /etc/miru: $(ls -Zd /etc/miru)"
ls -Zd /var/lib/miru | grep -q 'miru_var_lib_t' || fail "Bad SELinux context on /var/lib/miru: $(ls -Zd /var/lib/miru)"
ls -Zd /run/miru | grep -q 'miru_var_run_t' || fail "Bad SELinux context on /run/miru: $(ls -Zd /run/miru)"
ls -Z /usr/lib64/security/pam_miru.so | grep -q 'lib_t' || fail "Bad SELinux context on pam_miru.so: $(ls -Z /usr/lib64/security/pam_miru.so)"
ls -Z /usr/lib/miru/libonnxruntime.so.1.32.0 | grep -q 'lib_t' || fail "Bad SELinux context on libonnxruntime.so: $(ls -Z /usr/lib/miru/libonnxruntime.so.1.32.0)"

# 5. Stage verified models & restorecon
cp -f /tmp/e2e_stage/models/*.onnx /var/lib/miru/models/
restorecon -Rv /var/lib/miru >/dev/null

python3 - /usr/share/miru/selection.json /var/lib/miru/models /usr/lib/miru/libonnxruntime.so.1.32.0 <<'PY'
import hashlib, json, pathlib, sys
sel = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
mdir = pathlib.Path(sys.argv[2])
def sha(p):
    h = hashlib.sha256()
    with p.open("rb") as f:
        for c in iter(lambda: f.read(65536), b""):
            h.update(c)
    return h.hexdigest()
assert sha(pathlib.Path(sys.argv[3])) == sel["execution_provider"]["ort_dylib_sha256"].lower()
reqs = [(sel["detector"]["model"], sel["detector"]["sha256"]),
        (sel["recognizer"]["model"], sel["recognizer"]["sha256"]),
        (sel["attention"]["model"], sel["attention"]["sha256"])] + [(m["name"], m["sha256"]) for m in sel["pad"]["models"]]
for name, exp in reqs:
    fn = name if name.endswith(".onnx") else f"{name}.onnx"
    assert sha(mdir / fn) == exp.lower(), f"Model mismatch: {fn}"
print("Verified ORT + 8 models in Fedora VM")
PY

# 6. Enable & start unmodified strict mirud.service, assert mirud_t domain
wait_mirud_sockets() {
  for _ in $(seq 1 40); do
    if [[ -S /run/miru/auth.sock && -S /run/miru/ctl.sock && -S /run/miru/ui.sock ]] && systemctl is-active --quiet mirud.service; then
      return 0
    fi
    sleep 0.25
  done
  return 1
}

systemctl reset-failed mirud.service >/dev/null 2>&1 || true
systemctl enable mirud.service >/dev/null 2>&1 || true
if ! systemctl restart mirud.service; then
  journalctl -u mirud.service -n 50 --no-pager >&2 || true
  ls -laZ /var/lib/miru /var/lib/miru/models /run/systemd/notify >&2 || true
  ausearch --input-logs -m avc,user_avc -ts "$TS_DATE" "$TS_TIME" </dev/null >&2 || true
  fail "systemctl restart mirud.service failed in Fedora VM"
fi
wait_mirud_sockets || {
  journalctl -u mirud.service -n 50 --no-pager >&2 || true
  ls -laZ /var/lib/miru /var/lib/miru/models >&2 || true
  ausearch --input-logs -m avc,user_avc -ts "$TS_DATE" "$TS_TIME" </dev/null >&2 || true
  fail "Unmodified mirud.service failed to start in Fedora VM"
}
[[ "$(systemctl is-active mirud.service)" == "active" ]] || fail "mirud.service not active"
ps -eZ | grep -E 'mirud_t.*mirud' || fail "mirud is not running in mirud_t domain: $(ps -eZ | grep mirud || true)"

[[ "$(stat -c '%a' /run/miru/auth.sock)" == "666" ]] || fail "auth.sock not 0666"
[[ "$(stat -c '%a' /run/miru/ctl.sock)" == "600" ]] || fail "ctl.sock not 0600"
[[ "$(stat -c '%a' /run/miru/ui.sock)" == "666" ]] || fail "ui.sock not 0666"

ST_INIT="$(USER=mirutest miru status --json)"
python3 - "$ST_INIT" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["attention_model_loaded"] is True, st
assert st["pad_models"] >= 4, st
assert st["ir_experimental"] is True, st
assert st["pam"]["module_installed"] is True, st
PY

# 7. Run miru setup-pam -> authselect custom/miru
ORIG_AUTHSELECT="$(authselect current --raw)"
miru setup-pam
authselect current --raw | grep -q '^custom/miru\b' || fail "authselect current is not custom/miru: $(authselect current --raw)"
grep -q "pam_miru.so" /etc/pam.d/password-auth || fail "pam_miru.so missing in /etc/pam.d/password-auth"
grep -q "pam_miru.so" /etc/pam.d/system-auth || fail "pam_miru.so missing in /etc/pam.d/system-auth"
ST_WIRED="$(USER=mirutest miru status --json)"
python3 - "$ST_WIRED" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["pam"]["wired"] is True, st
PY

# 8. Compile pam_harness & verify packaged mirud pre-enroll PAM_IGNORE (no_face)
gcc -O2 -Wall -Wextra -Werror /tmp/e2e_stage/pam_harness.c -o /usr/local/bin/pam_harness -lpam
chmod 0755 /usr/local/bin/pam_harness

cat > /etc/pam.d/miru-test <<'EOF'
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] /usr/lib64/security/pam_miru.so service=miru-test
auth required pam_echo.so PAM_RC_WAS_IGNORE
auth requisite pam_deny.so
auth required pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth requisite pam_deny.so
EOF

for svc in password-auth sudo login; do
  set +e
  OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service "$svc" --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
  RC=$?
  set -e
  [[ "$RC" -ne 0 ]] || fail "Expected non-zero without camera on $svc"
  grep -q "Miru: look at the camera" <<<"$OUT" || fail "pam_miru did not emit prompt on $svc: $OUT"
done
if [[ "$GDM_TESTED" == "true" && -f /etc/pam.d/gdm-password ]]; then
  set +e
  GDM_OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
  GDM_RC=$?
  set -e
  [[ "$GDM_RC" -ne 0 ]] || fail "Expected non-zero without camera on gdm-password"
  grep -q "Miru: look at the camera" <<<"$GDM_OUT" || fail "pam_miru did not emit prompt on gdm-password"
fi

set +e
PROBE_PRE="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "Miru: look at the camera" <<<"$PROBE_PRE" || fail "pam_miru did not emit prompt before enroll: $PROBE_PRE"
grep -q "PAM_RC_WAS_IGNORE" <<<"$PROBE_PRE" || fail "Expected PAM_IGNORE before enroll: $PROBE_PRE"

# 9. Stage fixtures under /var/lib/miru/e2e_fixtures (miru_var_lib_t) & swap test-camera mirud (mirud_t)
rm -rf /var/lib/miru/e2e_fixtures
cp -a /tmp/e2e_stage/fixtures /var/lib/miru/e2e_fixtures
test -L /var/lib/miru/e2e_fixtures/mock_sysfs/class/video4linux/video0/device || fail "mock_sysfs video0/device symlink not preserved"
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
restorecon -Rv /var/lib/miru >/dev/null

cp -a /usr/bin/mirud /tmp/e2e_stage/mirud.pkg.bak
cp -a /etc/miru/config.toml /tmp/e2e_stage/config.toml.pkg.bak

python3 - /tmp/e2e_stage/config.toml.pkg.bak /etc/miru/config.toml /var/lib/miru/e2e_fixtures/active_seq /var/lib/miru/e2e_fixtures/mock_sysfs <<'PY'
import pathlib, sys, tomllib
src = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
dst = pathlib.Path(sys.argv[2])
seq_dir, sysfs_dir = sys.argv[3], sys.argv[4]
out, sec = [], ""
for line in src.splitlines():
    s = line.strip()
    if s.startswith("[") and not s.startswith("[["):
        if sec == "camera":
            out.append(f'test_sequence_dir = "{seq_dir}"')
            out.append(f'mock_sysfs_dir = "{sysfs_dir}"')
        sec = s.strip("[]")
        out.append(line)
        continue
    if sec == "camera" and s.startswith(("vendor_id =", "product_id =", "serial =")):
        continue
    if sec == "recognition" and s.startswith("scan_timeout_ms ="):
        out.append("scan_timeout_ms = 2500"); continue
    if sec == "recognition" and s.startswith("no_face_timeout_ms ="):
        out.append("no_face_timeout_ms = 800"); continue
    if sec == "pad" and s.startswith("threshold ="):
        out.append("threshold = -3.000000"); continue
    if sec == "pad" and s.startswith("ir_threshold ="):
        out.append("ir_threshold = -3.000000"); continue
    if sec == "flash" and s.startswith("mode ="):
        out.append('mode = "off"'); continue
    out.append(line)
txt = "\n".join(out) + "\n"
tomllib.loads(txt)
dst.write_text(txt, encoding="utf-8")
PY

install -Dm0755 /tmp/e2e_stage/mirud-test-camera /usr/bin/mirud
restorecon -v /usr/bin/mirud
restorecon -v /etc/miru/config.toml
systemctl restart mirud.service
wait_mirud_sockets || fail "test-camera mirud failed to start under SELinux Enforcing"
ps -eZ | grep -E 'mirud_t.*mirud' || fail "test-camera mirud not in mirud_t domain!"

# 10. Full biometric PAM roundtrip under SELinux Enforcing
ENROLL_OUT="$(miru enroll --user mirutest --captures 5)"
grep -q "Enrolled user 'mirutest'" <<<"$ENROLL_OUT" || fail "Enroll failed: $ENROLL_OUT"
[[ "$(stat -c '%a' /var/lib/miru/templates/mirutest.bin)" == "600" ]] || fail "Template not 0600"

assert_verdict() {
  local exp="$1"
  local st
  st="$(USER=mirutest miru status --json)"
  python3 - "$st" "$exp" <<'PY'
import json, sys
lv = json.loads(sys.argv[1]).get("last_verdict") or {}
assert lv.get("outcome") == sys.argv[2], f"Expected {sys.argv[2]}, got {lv}"
PY
}

# bonafide -> PAM_SUCCESS across password-auth, sudo, login (+ gdm-password if installed)
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq
for svc in password-auth sudo login; do
  set +e
  OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service "$svc" --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
  RC=$?
  set -e
  [[ "$RC" -eq 0 ]] || fail "Expected rc=0 on $svc (rc=$RC): $OUT"
  grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$OUT" || fail "Expected PAM_SUCCESS on $svc: $OUT"
done
if [[ "$GDM_TESTED" == "true" && -f /etc/pam.d/gdm-password ]]; then
  set +e
  OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
  RC=$?
  set -e
  [[ "$RC" -eq 0 ]] || fail "Expected rc=0 on gdm-password (rc=$RC): $OUT"
  grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$OUT" || fail "Expected PAM_SUCCESS on gdm-password: $OUT"
fi
assert_verdict "unlocked"

# imposter -> PAM_AUTH_ERR (7)
ln -sfn /var/lib/miru/e2e_fixtures/sequences/imposter /var/lib/miru/e2e_fixtures/active_seq
set +e
/usr/local/bin/pam_harness --confdir /etc/pam.d --service password-auth --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred >/dev/null 2>&1
IMP_REAL_RC=$?
/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred >/dev/null 2>&1
IMP_PROBE_RC=$?
set -e
[[ "$IMP_REAL_RC" -ne 0 ]] || fail "Expected non-zero for imposter on password-auth"
assert_verdict "no_match"
[[ "$IMP_PROBE_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for imposter, got $IMP_PROBE_RC"

# spoof -> PAM_AUTH_ERR (7)
ln -sfn /var/lib/miru/e2e_fixtures/sequences/spoof /var/lib/miru/e2e_fixtures/active_seq
set +e
/usr/local/bin/pam_harness --confdir /etc/pam.d --service password-auth --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred >/dev/null 2>&1
SPF_REAL_RC=$?
/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred >/dev/null 2>&1
SPF_PROBE_RC=$?
set -e
[[ "$SPF_REAL_RC" -ne 0 ]] || fail "Expected non-zero for spoof on password-auth"
assert_verdict "spoof_denied"
[[ "$SPF_PROBE_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for spoof, got $SPF_PROBE_RC"

# closed_eyes -> PAM_IGNORE
ln -sfn /var/lib/miru/e2e_fixtures/sequences/closed_eyes /var/lib/miru/e2e_fixtures/active_seq
set +e
CE_PROBE_OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
assert_verdict "no_attention"
grep -q "PAM_RC_WAS_IGNORE" <<<"$CE_PROBE_OUT" || fail "Expected PAM_IGNORE for closed_eyes: $CE_PROBE_OUT"

# no_face -> PAM_IGNORE
ln -sfn /var/lib/miru/e2e_fixtures/sequences/no_face /var/lib/miru/e2e_fixtures/active_seq
set +e
NF_PROBE_OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "PAM_RC_WAS_IGNORE" <<<"$NF_PROBE_OUT" || fail "Expected PAM_IGNORE for no_face: $NF_PROBE_OUT"

# 10b. Experimental IR path E2E under SELinux Enforcing
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_bonafide /var/lib/miru/e2e_fixtures/active_seq
ST_IR_PRE="$(su -s /bin/sh mirutest -c 'miru status --json')"
python3 - "$ST_IR_PRE" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["configured_modality"] == "auto" and st["camera_modality"] == "ir", st
assert st["ir_available"] is True and st["ir_enabled"] is True and st["ir_experimental"] is True, st
assert st["pad_models"] == 5 and st["template_modality"] == "rgb", st
PY

miru enroll --user mirutest --captures 5 >/dev/null
ST_IR_ENROLLED="$(su -s /bin/sh mirutest -c 'miru status --json')"
python3 - "$ST_IR_ENROLLED" <<'PY'
import json, sys
assert json.loads(sys.argv[1])["template_modality"] == "ir"
PY

IR_BF_OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service password-auth --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$IR_BF_OUT" || fail "Expected PAM_SUCCESS for IR bonafide: $IR_BF_OUT"
ST_IR_UNLOCK="$(su -s /bin/sh mirutest -c 'miru status --json')"
python3 - "$ST_IR_UNLOCK" <<'PY'
import json, sys
lv = json.loads(sys.argv[1]).get("last_verdict") or {}
assert lv.get("outcome") == "unlocked" and lv.get("modality") == "ir", lv
PY

ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_spoof /var/lib/miru/e2e_fixtures/active_seq
set +e
/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred >/dev/null 2>&1
IR_SPF_RC=$?
set -e
[[ "$IR_SPF_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for IR spoof, got $IR_SPF_RC"
ST_IR_SPF="$(su -s /bin/sh mirutest -c 'miru status --json')"
python3 - "$ST_IR_SPF" <<'PY'
import json, sys
lv = json.loads(sys.argv[1]).get("last_verdict") or {}
assert lv.get("outcome") == "spoof_denied" and lv.get("modality") == "ir", lv
PY

su -s /bin/sh mirutest -c 'miru ir off --user mirutest'
ST_IR_OFF="$(su -s /bin/sh mirutest -c 'miru status --json')"
python3 - "$ST_IR_OFF" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["ir_enabled"] is False and st["camera_modality"] == "rgb", st
PY
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
miru enroll --user mirutest --captures 5 >/dev/null
su -s /bin/sh mirutest -c 'miru ir on --user mirutest'
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_emitter_off /var/lib/miru/e2e_fixtures/active_seq
IR_FB_OUT="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service password-auth --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$IR_FB_OUT" || fail "Expected PAM_SUCCESS via safe RGB fallback on ir_emitter_off: $IR_FB_OUT"
ST_IR_FB="$(su -s /bin/sh mirutest -c 'miru status --json')"
python3 - "$ST_IR_FB" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["ir_emitter_off"] is True and st["camera_modality"] == "rgb", st
lv = st.get("last_verdict") or {}
assert lv.get("outcome") == "unlocked" and lv.get("modality") == "rgb", lv
PY

# 11. Restore packaged mirud + config.toml, verify PAM_AUTHINFO_UNAVAIL with enrolled template, clean up fixtures & probe
install -Dm0755 /tmp/e2e_stage/mirud.pkg.bak /usr/bin/mirud
cp -f /tmp/e2e_stage/config.toml.pkg.bak /etc/miru/config.toml
restorecon -v /usr/bin/mirud /etc/miru/config.toml
rm -rf /var/lib/miru/e2e_fixtures
systemctl restart mirud.service
wait_mirud_sockets || fail "Packaged mirud failed to restart"

set +e
PROBE_UNAVAIL="$(/usr/local/bin/pam_harness --confdir /etc/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "Miru: look at the camera" <<<"$PROBE_UNAVAIL" || fail "pam_miru did not emit prompt on restored packaged mirud: $PROBE_UNAVAIL"
grep -q "PAM_RC_WAS_AUTHINFO_UNAVAIL" <<<"$PROBE_UNAVAIL" || fail "Expected PAM_AUTHINFO_UNAVAIL on packaged mirud after enroll: $PROBE_UNAVAIL"
rm -f /etc/pam.d/miru-test

# 12. Run miru unwire-pam and assert authselect restored
miru unwire-pam
RESTORED_AUTHSELECT="$(authselect current --raw)"
[[ "$RESTORED_AUTHSELECT" == "$ORIG_AUTHSELECT" ]] || fail "authselect mismatch after unwire: '$RESTORED_AUTHSELECT' != '$ORIG_AUTHSELECT'"
ST_UNWIRED="$(USER=mirutest miru status --json)"
python3 - "$ST_UNWIRED" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["pam"]["wired"] is False, st
PY

# 13. Verify ZERO SELinux AVC denials since TS_DATE TS_TIME
set +e
AVC_OUT="$(ausearch --input-logs -m avc,user_avc -ts "$TS_DATE" "$TS_TIME" </dev/null 2>&1)"
AVC_RC=$?
set -e
if [[ "$AVC_RC" -gt 1 ]]; then
  printf '%s\n' "$AVC_OUT" >&2
  fail "ausearch failed with rc=${AVC_RC}"
fi
if grep -qiE 'type=(AVC|USER_AVC)' <<<"$AVC_OUT"; then
  printf '%s\n' "$AVC_OUT" >&2
  fail "SELinux AVC denials detected under Enforcing!"
fi
log "SELinux Enforcing audit passed with 0 AVC denials (ausearch rc=${AVC_RC})."
log "gdm_tested=${GDM_TESTED}"
VM_EOF
chmod 0755 /tmp/vm/vm_inner.sh

log "Staging RPMs, quick-install.sh, 8 models, fixtures, pam_harness.c, test-camera mirud, and vm_inner.sh into VM..."
ssh "${SSH_OPTS[@]}" root@127.0.0.1 "mkdir -p /tmp/e2e_stage/dist /tmp/e2e_stage/models"
scp "${SCP_OPTS[@]}" /src/dist/miru-*.rpm /src/dist/miru-*.rpm.sha256 /src/dist/SHA256SUMS.txt root@127.0.0.1:/tmp/e2e_stage/dist/
scp "${SCP_OPTS[@]}" /src/packaging/quick-install.sh root@127.0.0.1:/tmp/e2e_stage/quick-install.sh
scp "${SCP_OPTS[@]}" /mnt/models/*.onnx root@127.0.0.1:/tmp/e2e_stage/models/
tar -C /mnt -cf - fixtures | ssh "${SSH_OPTS[@]}" root@127.0.0.1 "tar -C /tmp/e2e_stage -xf -"
scp "${SCP_OPTS[@]}" /src/crates/face-pam/c_harness/pam_harness.c root@127.0.0.1:/tmp/e2e_stage/pam_harness.c
scp "${SCP_OPTS[@]}" /tmp/cargo-target/release/mirud root@127.0.0.1:/tmp/e2e_stage/mirud-test-camera
scp "${SCP_OPTS[@]}" /tmp/vm/vm_inner.sh root@127.0.0.1:/tmp/e2e_stage/vm_inner.sh

log "Executing Fedora SELinux Enforcing E2E verification inside VM..."
ssh "${SSH_OPTS[@]}" -n root@127.0.0.1 "bash /tmp/e2e_stage/vm_inner.sh"

python3 - /out/inner_result.json <<'PY'
import json, pathlib, sys
res = {
    "distro": "fedora_vm",
    "pam_service": "authselect (custom/miru)",
    "systemd_dropin_used": False,
    "checks": {
        "selinux_enforcing": "PASS",
        "rpm_install_and_semodule": "PASS",
        "selinux_file_contexts": "PASS",
        "models_sha256_8": "PASS",
        "mirud_systemd_unmodified_mirud_t": "PASS",
        "authselect_setup_pam": "PASS",
        "packaged_pre_enroll_no_face_ignore": "PASS",
        "packaged_fail_closed_authinfo_unavail": "PASS",
        "enroll_aead_0600": "PASS",
        "bonafide_pam_success": "PASS",
        "imposter_pam_auth_err": "PASS",
        "spoof_pam_auth_err": "PASS",
        "closed_eyes_pam_ignore": "PASS",
        "no_face_pam_ignore": "PASS",
        "ir_enroll_and_pam_success": "PASS",
        "ir_spoof_pam_auth_err": "PASS",
        "ir_toggle_off_on": "PASS",
        "ir_emitter_off_rgb_fallback": "PASS",
        "ausearch_zero_avc_denials": "PASS",
        "authselect_unwire_clean": "PASS",
    },
}
pathlib.Path(sys.argv[1]).write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
PY
OUTER_EOF
chmod 0755 "$WORK_TMP/run_inner.sh"

VM_RC=0
podman run --rm -i \
  --network=host \
  --device /dev/kvm \
  -v "$REPO_ROOT:/src:ro" \
  -v "$MODELS_HOST_DIR:/mnt/models:ro" \
  -v "$FIXTURES_DIR:/mnt/fixtures:ro" \
  -v "$OUT_DIR:/out:rw" \
  -v "$WORK_TMP/run_inner.sh:/mnt/run_inner.sh:ro" \
  "$BASE_IMAGE" \
  bash /mnt/run_inner.sh >"$LOG_FILE" 2>&1 || VM_RC=$?

INNER_JSON_OK="false"
SAVED_INNER="$WORK_TMP/saved_inner.json"
if [[ -f "$OUT_DIR/inner_result.json" ]]; then
  cp -f "$OUT_DIR/inner_result.json" "$SAVED_INNER"
  if python3 - "$SAVED_INNER" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
checks = data.get("checks")
if not isinstance(checks, dict) or len(checks) < 5:
    raise SystemExit(1)
if not all(v == "PASS" for v in checks.values()):
    raise SystemExit(1)
PY
  then
    INNER_JSON_OK="true"
  fi
else
  printf '{"pam_service":"authselect","checks":{"fedora_vm_e2e":"FAIL"}}\n' > "$SAVED_INNER"
fi

if prune_podman_and_tmp; then
  CLEANUP_OK="true"
else
  CLEANUP_OK="false"
fi

snapshot_host_state "$SNAP_AFTER"
if verify_host_state "$SNAP_BEFORE" "$SNAP_AFTER"; then
  HOST_OK="true"
else
  HOST_OK="false"
fi

POST_DISK="$(disk_free_human)"
FINAL_STATUS="FAIL"
if [[ "$VM_RC" -eq 0 && "$HOST_OK" == "true" && "$CLEANUP_OK" == "true" && "$INNER_JSON_OK" == "true" ]]; then
  FINAL_STATUS="PASS"
fi

python3 - "$SAVED_INNER" "$DETAILS_JSON" "$PRE_DISK" "$POST_DISK" "$HOST_OK" "$CLEANUP_OK" "$LOG_FILE" "$VM_RC" "$INNER_JSON_OK" <<'PY'
import json, pathlib, sys
try:
    inner = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
    if not isinstance(inner, dict):
        inner = {"checks": {"fedora_vm_e2e": "FAIL"}}
except Exception:
    inner = {"checks": {"fedora_vm_e2e": "FAIL"}}
tail = pathlib.Path(sys.argv[7]).read_text(encoding="utf-8", errors="replace")[-3000:]
obj = {
    "pre_disk_free": sys.argv[3],
    "post_disk_free": sys.argv[4],
    "pam_service": inner.get("pam_service", "authselect"),
    "systemd_dropin_used": False,
    "host_integrity_ok": sys.argv[5] == "true",
    "cleanup_ok": sys.argv[6] == "true",
    "checks": inner.get("checks", {}),
    "notes": f"vm_rc={sys.argv[8]}, inner_json_ok={sys.argv[9]}",
    "log_tail": tail,
}
pathlib.Path(sys.argv[2]).write_text(json.dumps(obj, indent=2) + "\n", encoding="utf-8")
PY

write_distro_report "$DISTRO" "$FINAL_STATUS" "$DETAILS_JSON"
rm -rf "$WORK_TMP"
trap - EXIT

if [[ "$FINAL_STATUS" != "PASS" ]]; then
  e2e_err "${DISTRO} E2E FAILED (vm_rc=${VM_RC}, host_ok=${HOST_OK}, cleanup_ok=${CLEANUP_OK}, inner_json_ok=${INNER_JSON_OK}). See $REPORTS_DIR/${DISTRO}.md"
  exit 1
fi
e2e_log "${DISTRO} E2E PASSED! Report: $REPORTS_DIR/${DISTRO}.md"
