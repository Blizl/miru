#!/usr/bin/env bash
# Executed inside a booted systemd container for:
#   debian12, ubuntu2404, mint22, popos2404, cachyos
#
# Required env:
#   DISTRO_NAME, PKG_FAMILY (deb|arch), TARGET_PAM_SERVICE, EXACT_PAM_SO
# Optional env:
#   EXTRA_PAM_SERVICES (space-separated, e.g. "kde")
set -euo pipefail

: "${DISTRO_NAME:?DISTRO_NAME required}"
: "${PKG_FAMILY:?PKG_FAMILY required}"
: "${TARGET_PAM_SERVICE:?TARGET_PAM_SERVICE required}"
: "${EXACT_PAM_SO:?EXACT_PAM_SO required}"
EXTRA_PAM_SERVICES="${EXTRA_PAM_SERVICES:-}"

TEST_USER="mirutest"
TEST_PASS="mirutestpw"
OUT_JSON="/out/inner_result.json"
mkdir -p /out

log() { printf '[%s][inner] %s\n' "$DISTRO_NAME" "$*"; }
fail() { printf '[%s][inner][FAIL] %s\n' "$DISTRO_NAME" "$*" >&2; exit 1; }

# 1. Wait for systemd boot and ensure video/render groups & test user exist
log "Waiting for systemd to finish startup..."
for _ in $(seq 1 30); do
  st="$(systemctl is-system-running 2>/dev/null || true)"
  if [[ "$st" == "running" || "$st" == "degraded" ]]; then
    break
  fi
  sleep 1
done
rm -f /run/nologin /etc/nologin

getent group video >/dev/null 2>&1 || groupadd -r video
getent group render >/dev/null 2>&1 || groupadd -r render
if ! id "$TEST_USER" >/dev/null 2>&1; then
  useradd -m -s /bin/bash "$TEST_USER"
fi
echo "${TEST_USER}:${TEST_PASS}" | chpasswd
usermod -a -G video "$TEST_USER" >/dev/null 2>&1 || true

[[ -f "/etc/pam.d/${TARGET_PAM_SERVICE}" ]] || fail "Missing /etc/pam.d/${TARGET_PAM_SERVICE}"
for extra_svc in $EXTRA_PAM_SERVICES; do
  [[ -f "/etc/pam.d/${extra_svc}" ]] || fail "Missing /etc/pam.d/${extra_svc}"
done

# 2. Install packaged Miru via quick-install.sh --local-dist
log "Installing Miru via /src/packaging/quick-install.sh --local-dist /src/dist --skip-models --no-pam ..."
bash /src/packaging/quick-install.sh --local-dist /src/dist --skip-models --no-pam

[[ -x /usr/bin/mirud ]] || fail "Missing /usr/bin/mirud"
[[ -x /usr/bin/miru ]] || fail "Missing /usr/bin/miru"
[[ -f "$EXACT_PAM_SO" ]] || fail "Missing packaged PAM module at $EXACT_PAM_SO"
if [[ -f /var/lib/miru/master.key.tpm2 ]]; then
  [[ "$(stat -c '%a' /var/lib/miru/master.key.tpm2)" == "600" ]] || fail "/var/lib/miru/master.key.tpm2 is not mode 0600"
elif [[ -f /etc/miru/master.key ]]; then
  [[ "$(stat -c '%a' /etc/miru/master.key)" == "400" ]] || fail "/etc/miru/master.key is not mode 0400"
elif [[ -e /dev/tpmrm0 ]]; then
  log "/dev/tpmrm0 detected; master key sealing deferred to mirud startup (/var/lib/miru/master.key.tpm2)."
else
  fail "Missing /etc/miru/master.key (and no /dev/tpmrm0 or /var/lib/miru/master.key.tpm2)"
fi
[[ -f /etc/miru/config.toml ]] || fail "Missing /etc/miru/config.toml"

ENROLL_GUI_STATUS="not_installed"
if command -v miru-enroll >/dev/null 2>&1; then
  if QT_QPA_PLATFORM=offscreen miru-enroll --help >/tmp/miru_enroll_help.txt 2>&1; then
    ENROLL_GUI_STATUS="ok_offscreen_help"
    log "miru-enroll --help (QT_QPA_PLATFORM=offscreen) passed."
  else
    ENROLL_GUI_STATUS="failed"
    cat /tmp/miru_enroll_help.txt >&2 || true
    fail "miru-enroll --help failed under QT_QPA_PLATFORM=offscreen"
  fi
fi

# 3. Stage verified 7 ONNX models from /mnt/models:ro and check SHA-256s
log "Staging and SHA-256 verifying 7 ONNX models into /var/lib/miru/models ..."
mkdir -p /var/lib/miru/models
for mf in /mnt/models/*.onnx; do
  ln -sf "$mf" "/var/lib/miru/models/$(basename "$mf")"
done

python3 - /usr/share/miru/selection.json /var/lib/miru/models /usr/lib/miru/libonnxruntime.so.1.32.0 <<'PY'
import hashlib, json, pathlib, sys

sel = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
models_dir = pathlib.Path(sys.argv[2])
ort_so = pathlib.Path(sys.argv[3])

def sha256(p: pathlib.Path) -> str:
    h = hashlib.sha256()
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

exp_ort = sel["execution_provider"]["ort_dylib_sha256"].lower()
got_ort = sha256(ort_so)
assert got_ort == exp_ort, f"ORT sha mismatch: {got_ort} != {exp_ort}"

checks = [
    (sel["detector"]["model"], sel["detector"]["sha256"]),
    (sel["recognizer"]["model"], sel["recognizer"]["sha256"]),
    (sel["attention"]["model"], sel["attention"]["sha256"]),
] + [(m["name"], m["sha256"]) for m in sel["pad"]["models"]]
assert len(checks) == 8, f"Expected 8 models, got {len(checks)}"

for name, exp in checks:
    fname = name if name.endswith(".onnx") else f"{name}.onnx"
    p = models_dir / fname
    assert p.exists(), f"Missing model {p}"
    got = sha256(p)
    assert got == exp.lower(), f"SHA-256 mismatch for {fname}: {got} != {exp}"
print("Verified ORT dylib + all 8 ONNX models SHA-256")
PY

# 4. Enable and start real systemd mirud.service (apply container-only drop-in ONLY if userns blocks strict unit)
wait_mirud_sockets() {
  local i
  for i in $(seq 1 40); do
    if [[ -S /run/miru/auth.sock && -S /run/miru/ctl.sock && -S /run/miru/ui.sock ]]; then
      if systemctl is-active --quiet mirud.service; then
        return 0
      fi
    fi
    sleep 0.25
  done
  return 1
}

SYSTEMD_DROPIN_USED="false"
SYSTEMD_DROPIN_NOTE=""
log "Starting unmodified mirud.service via systemctl enable --now ..."
systemctl enable --now mirud.service || true
if ! wait_mirud_sockets; then
  log "Unmodified mirud.service failed in rootless container userns; inspecting journal and applying container-only hardening drop-in..."
  journalctl -u mirud.service -n 30 --no-pager >&2 || true
  SYSTEMD_DROPIN_USED="true"
  SYSTEMD_DROPIN_NOTE="[Service]
DevicePolicy=auto
ProtectSystem=no
ProtectHome=no
PrivateTmp=no
ReadWritePaths=
ReadOnlyPaths=
ProtectKernelTunables=no
ProtectKernelModules=no
ProtectControlGroups=no
ProtectHostname=no
ProtectClock=no
RestrictNamespaces=no
LockPersonality=no
RestrictRealtime=no
RestrictSUIDSGID=no
SystemCallArchitectures="
  mkdir -p /etc/systemd/system/mirud.service.d
  printf '%s\n' "$SYSTEMD_DROPIN_NOTE" > /etc/systemd/system/mirud.service.d/container-e2e.conf
  systemctl daemon-reload
  systemctl restart mirud.service
  wait_mirud_sockets || {
    journalctl -u mirud.service -n 50 --no-pager >&2 || true
    fail "mirud.service failed to become active even with container drop-in"
  }
fi

[[ "$(systemctl is-active mirud.service)" == "active" ]] || fail "mirud.service is not active"
if [[ -f /var/lib/miru/master.key.tpm2 ]]; then
  [[ "$(stat -c '%a' /var/lib/miru/master.key.tpm2)" == "600" ]] || fail "/var/lib/miru/master.key.tpm2 is not mode 0600"
  log "Verified TPM 2.0 sealed master key (/var/lib/miru/master.key.tpm2 mode 0600)."
elif [[ -f /etc/miru/master.key ]]; then
  [[ "$(stat -c '%a' /etc/miru/master.key)" == "400" ]] || fail "/etc/miru/master.key is not mode 0400"
  log "Verified plaintext master key (/etc/miru/master.key mode 0400)."
else
  fail "Neither /var/lib/miru/master.key.tpm2 nor /etc/miru/master.key exists after mirud startup"
fi
[[ "$(stat -c '%a' /run/miru/auth.sock)" == "666" ]] || fail "auth.sock mode is not 0666"
[[ "$(stat -c '%a' /run/miru/ctl.sock)" == "600" ]] || fail "ctl.sock mode is not 0600"
[[ "$(stat -c '%a' /run/miru/ui.sock)" == "666" ]] || fail "ui.sock mode is not 0666"

STATUS_JSON="$(USER="$TEST_USER" miru status --json)"
log "miru status --json: $STATUS_JSON"
python3 - "$STATUS_JSON" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["attention_model_loaded"] is True, st
assert st["pad_models"] >= 4, st
assert st["ir_experimental"] is True, st
assert st["pam"]["module_installed"] is True, st
PY

# 5. Wire PAM via `miru setup-pam` (auto-detection) and verify
log "Running miru setup-pam (auto-detection for ${TARGET_PAM_SERVICE})..."
miru setup-pam
STATUS_WIRED="$(USER="$TEST_USER" miru status --json)"
python3 - "$STATUS_WIRED" "$TARGET_PAM_SERVICE" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
exp_svc = sys.argv[2]
assert st["pam"]["wired"] is True, st
assert st["pam"]["service"] == exp_svc, f"Expected service {exp_svc}, got {st['pam']}"
PY
grep -q "pam_miru.so" "/etc/pam.d/${TARGET_PAM_SERVICE}" || fail "pam_miru.so missing in /etc/pam.d/${TARGET_PAM_SERVICE}"

# 6. Compile pam_harness and verify packaged mirud pre-enroll PAM_IGNORE (no_face)
log "Compiling pam_harness.c ..."
gcc -O2 -Wall -Wextra -Werror /src/crates/face-pam/c_harness/pam_harness.c -o /tmp/pam_harness -lpam

mkdir -p /tmp/pam_probe
cat > /tmp/pam_probe/miru-test <<EOF
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] ${EXACT_PAM_SO} service=miru-test
auth required pam_echo.so PAM_RC_WAS_IGNORE
auth requisite pam_deny.so
auth required pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth requisite pam_deny.so
EOF

log "Testing packaged mirud pre-enroll PAM behavior on /etc/pam.d/${TARGET_PAM_SERVICE} ..."
set +e
PKG_FAIL_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
PKG_FAIL_RC=$?
set -e
log "Packaged pre-enroll output (rc=${PKG_FAIL_RC}): $PKG_FAIL_OUT"
[[ "$PKG_FAIL_RC" -ne 0 ]] || fail "Expected non-zero PAM rc without enrolled template on packaged mirud"
grep -q "Miru: look at the camera" <<<"$PKG_FAIL_OUT" || fail "pam_miru.so did not emit camera prompt / contact mirud"

PKG_PW_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --password "$TEST_PASS" --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$PKG_PW_OUT" || fail "Password fallback failed on packaged mirud: $PKG_PW_OUT"

set +e
PROBE_PRE_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "Miru: look at the camera" <<<"$PROBE_PRE_OUT" || fail "pam_miru.so did not emit camera prompt before enroll: $PROBE_PRE_OUT"
grep -q "PAM_RC_WAS_IGNORE" <<<"$PROBE_PRE_OUT" || fail "Expected PAM_IGNORE before enroll from packaged pam_miru.so: $PROBE_PRE_OUT"

# 7. Build transient glibc-matched test-camera mirud inside container /tmp/cargo-target
log "Building transient glibc-matched test-camera mirud in /tmp/cargo-target ..."
if ! command -v cargo >/dev/null 2>&1; then
  export CARGO_HOME=/tmp/cargo-home
  export RUSTUP_HOME=/tmp/rustup-home
  curl -fsSL https://sh.rustup.rs -o /tmp/rustup-init.sh
  sh /tmp/rustup-init.sh -y --default-toolchain stable --profile minimal --no-modify-path
  export PATH="$CARGO_HOME/bin:$PATH"
fi

rm -rf /tmp/miru-src
mkdir -p /tmp/miru-src
cp -a /src/Cargo.toml /src/Cargo.lock /tmp/miru-src/
cp -a /src/crates /tmp/miru-src/
export CARGO_TARGET_DIR=/tmp/cargo-target
(cd /tmp/miru-src && cargo build --release --locked -p face-daemon --features test-camera)
[[ -x /tmp/cargo-target/release/mirud ]] || fail "Missing built test-camera mirud"

# Stage fixtures and configure test-camera mirud
rm -rf /var/lib/miru/e2e_fixtures
cp -a /mnt/fixtures /var/lib/miru/e2e_fixtures
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq

cp -a /usr/bin/mirud /tmp/mirud.pkg.bak
cp -a /etc/miru/config.toml /tmp/config.toml.pkg.bak

python3 - /tmp/config.toml.pkg.bak /etc/miru/config.toml /var/lib/miru/e2e_fixtures/active_seq /var/lib/miru/e2e_fixtures/mock_sysfs <<'PY'
import pathlib, re, sys, tomllib

src_cfg = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
dst_cfg = pathlib.Path(sys.argv[2])
seq_dir = sys.argv[3]
sysfs_dir = sys.argv[4]

out = []
section = ""
for line in src_cfg.splitlines():
    s = line.strip()
    if s.startswith("[") and not s.startswith("[["):
        if section == "camera":
            out.append(f'test_sequence_dir = "{seq_dir}"')
            out.append(f'mock_sysfs_dir = "{sysfs_dir}"')
        section = s.strip("[]")
        out.append(line)
        continue
    if section == "camera" and s.startswith(("vendor_id =", "product_id =", "serial =")):
        continue
    if section == "recognition" and s.startswith("scan_timeout_ms ="):
        out.append("scan_timeout_ms = 2500")
        continue
    if section == "recognition" and s.startswith("no_face_timeout_ms ="):
        out.append("no_face_timeout_ms = 800")
        continue
    if section == "pad" and s.startswith("threshold ="):
        out.append("threshold = -3.000000")
        continue
    if section == "pad" and s.startswith("ir_threshold ="):
        out.append("ir_threshold = -3.000000")
        continue
    if section == "flash" and s.startswith("mode ="):
        out.append('mode = "off"')
        continue
    out.append(line)

txt = "\n".join(out) + "\n"
tomllib.loads(txt)
dst_cfg.write_text(txt, encoding="utf-8")
PY

install -Dm0755 /tmp/cargo-target/release/mirud /usr/bin/mirud
systemctl restart mirud.service
wait_mirud_sockets || {
  journalctl -u mirud.service -n 50 --no-pager >&2 || true
  fail "test-camera mirud failed to start"
}

# 8. Full biometric PAM roundtrip using exact packaged pam_miru.so + /etc/pam.d/<target_service>
log "Enrolling user ${TEST_USER} via miru enroll ..."
ENROLL_OUT="$(miru enroll --user "$TEST_USER" --captures 5)"
log "$ENROLL_OUT"
grep -q "Enrolled user '${TEST_USER}'" <<<"$ENROLL_OUT" || fail "Enrollment output unexpected: $ENROLL_OUT"
TMPL_FILE="/var/lib/miru/templates/${TEST_USER}.bin"
[[ -f "$TMPL_FILE" ]] || fail "Missing template $TMPL_FILE"
[[ "$(stat -c '%a' "$TMPL_FILE")" == "600" ]] || fail "Template mode is not 0600"
python3 - "$TMPL_FILE" <<'PY'
import pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_bytes()
assert raw[:8] == b"FULTMPL1", f"Bad template magic: {raw[:8]!r}"
PY

assert_verdict() {
  local expected_outcome="$1"
  local st
  st="$(USER="$TEST_USER" miru status --json)"
  python3 - "$st" "$expected_outcome" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
exp = sys.argv[2]
lv = st.get("last_verdict") or {}
assert lv.get("outcome") == exp, f"Expected last_verdict={exp}, got {lv}"
PY
}

# 8a. bonafide -> PAM_SUCCESS (0) without password prompt
log "Testing bonafide -> PAM_SUCCESS on /etc/pam.d/${TARGET_PAM_SERVICE} ..."
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq
BF_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$BF_OUT" || fail "Expected PAM_SUCCESS for bonafide: $BF_OUT"
if grep -q "PAM_PROMPT_ECHO_OFF" <<<"$BF_OUT"; then
  fail "bonafide unexpectedly prompted for password: $BF_OUT"
fi
assert_verdict "unlocked"

# 8b. imposter -> PAM_AUTH_ERR (7) & password fallback
log "Testing imposter -> PAM_AUTH_ERR on /etc/pam.d/${TARGET_PAM_SERVICE} and miru-test ..."
ln -sfn /var/lib/miru/e2e_fixtures/sequences/imposter /var/lib/miru/e2e_fixtures/active_seq
set +e
IMP_REAL_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
IMP_REAL_RC=$?
IMP_PROBE_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
IMP_PROBE_RC=$?
set -e
[[ "$IMP_REAL_RC" -ne 0 ]] || fail "Expected non-zero for imposter on real service"
grep -q "Miru: look at the camera" <<<"$IMP_REAL_OUT" || fail "imposter did not invoke pam_miru"
assert_verdict "no_match"
[[ "$IMP_PROBE_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for imposter, got $IMP_PROBE_RC: $IMP_PROBE_OUT"

# 8c. spoof -> PAM_AUTH_ERR (7)
log "Testing spoof -> PAM_AUTH_ERR on /etc/pam.d/${TARGET_PAM_SERVICE} and miru-test ..."
ln -sfn /var/lib/miru/e2e_fixtures/sequences/spoof /var/lib/miru/e2e_fixtures/active_seq
set +e
SPF_REAL_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
SPF_REAL_RC=$?
SPF_PROBE_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
SPF_PROBE_RC=$?
set -e
[[ "$SPF_REAL_RC" -ne 0 ]] || fail "Expected non-zero for spoof on real service"
grep -q "Miru: look at the camera" <<<"$SPF_REAL_OUT" || fail "spoof did not invoke pam_miru"
assert_verdict "spoof_denied"
[[ "$SPF_PROBE_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for spoof, got $SPF_PROBE_RC: $SPF_PROBE_OUT"

# 8d. closed_eyes -> PAM_IGNORE
log "Testing closed_eyes -> PAM_IGNORE on /etc/pam.d/${TARGET_PAM_SERVICE} and miru-test ..."
ln -sfn /var/lib/miru/e2e_fixtures/sequences/closed_eyes /var/lib/miru/e2e_fixtures/active_seq
set +e
CE_REAL_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
CE_REAL_RC=$?
CE_PROBE_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
[[ "$CE_REAL_RC" -ne 0 ]] || fail "Expected non-zero for closed_eyes with --fail-on-prompt"
grep -q "Miru: look at the camera" <<<"$CE_REAL_OUT" || fail "closed_eyes did not invoke pam_miru"
assert_verdict "no_attention"
grep -q "PAM_RC_WAS_IGNORE" <<<"$CE_PROBE_OUT" || fail "Expected PAM_IGNORE for closed_eyes: $CE_PROBE_OUT"

# 8e. no_face -> PAM_IGNORE
log "Testing no_face -> PAM_IGNORE on /etc/pam.d/${TARGET_PAM_SERVICE} and miru-test ..."
ln -sfn /var/lib/miru/e2e_fixtures/sequences/no_face /var/lib/miru/e2e_fixtures/active_seq
set +e
NF_REAL_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
NF_REAL_RC=$?
NF_PROBE_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
[[ "$NF_REAL_RC" -ne 0 ]] || fail "Expected non-zero for no_face with --fail-on-prompt"
grep -q "Miru: look at the camera" <<<"$NF_REAL_OUT" || fail "no_face did not invoke pam_miru"
grep -q "PAM_RC_WAS_IGNORE" <<<"$NF_PROBE_OUT" || fail "Expected PAM_IGNORE for no_face: $NF_PROBE_OUT"

# 8e-ir. Experimental IR path E2E (auto IR enroll/PAM unlock, IR spoof block, zero-sudo miru ir off/on, emitter-off RGB fallback)
log "Testing Experimental IR path on /etc/pam.d/${TARGET_PAM_SERVICE} ..."
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_bonafide /var/lib/miru/e2e_fixtures/active_seq
ST_IR_PRE="$(su -s /bin/sh "$TEST_USER" -c 'miru status --json')"
python3 - "$ST_IR_PRE" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["configured_modality"] == "auto", st
assert st["camera_modality"] == "ir", st
assert st["ir_available"] is True, st
assert st["ir_enabled"] is True, st
assert st["ir_experimental"] is True, st
assert st["template_modality"] == "rgb", st
assert st["pad_models"] == 5, st
PY

IR_ENROLL_OUT="$(miru enroll --user "$TEST_USER" --captures 5)"
log "$IR_ENROLL_OUT"
grep -q "Enrolled user '${TEST_USER}'" <<<"$IR_ENROLL_OUT" || fail "IR enrollment failed: $IR_ENROLL_OUT"
ST_IR_ENROLLED="$(su -s /bin/sh "$TEST_USER" -c 'miru status --json')"
python3 - "$ST_IR_ENROLLED" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["template_modality"] == "ir", st
PY

IR_BF_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$IR_BF_OUT" || fail "Expected PAM_SUCCESS for IR bonafide: $IR_BF_OUT"
ST_IR_UNLOCK="$(su -s /bin/sh "$TEST_USER" -c 'miru status --json')"
python3 - "$ST_IR_UNLOCK" <<'PY'
import json, sys
lv = json.loads(sys.argv[1]).get("last_verdict") or {}
assert lv.get("outcome") == "unlocked" and lv.get("modality") == "ir", lv
PY

ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_spoof /var/lib/miru/e2e_fixtures/active_seq
set +e
IR_SPF_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
IR_SPF_RC=$?
set -e
[[ "$IR_SPF_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for IR spoof, got $IR_SPF_RC: $IR_SPF_OUT"
ST_IR_SPF="$(su -s /bin/sh "$TEST_USER" -c 'miru status --json')"
python3 - "$ST_IR_SPF" <<'PY'
import json, sys
lv = json.loads(sys.argv[1]).get("last_verdict") or {}
assert lv.get("outcome") == "spoof_denied" and lv.get("modality") == "ir", lv
PY

# Zero-sudo IR toggle off -> RGB re-enroll -> toggle back on -> emitter-off safe RGB fallback
su -s /bin/sh "$TEST_USER" -c "miru ir off --user '$TEST_USER'"
ST_IR_OFF="$(su -s /bin/sh "$TEST_USER" -c 'miru status --json')"
python3 - "$ST_IR_OFF" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["ir_enabled"] is False and st["camera_modality"] == "rgb", st
PY
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
miru enroll --user "$TEST_USER" --captures 5 >/dev/null
su -s /bin/sh "$TEST_USER" -c "miru ir on --user '$TEST_USER'"
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_emitter_off /var/lib/miru/e2e_fixtures/active_seq
IR_FB_OUT="$(/tmp/pam_harness --confdir /etc/pam.d --service "$TARGET_PAM_SERVICE" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$IR_FB_OUT" || fail "Expected PAM_SUCCESS via safe RGB fallback on ir_emitter_off: $IR_FB_OUT"
ST_IR_FB="$(su -s /bin/sh "$TEST_USER" -c 'miru status --json')"
python3 - "$ST_IR_FB" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["ir_emitter_off"] is True, st
assert st["camera_modality"] == "rgb", st
lv = st.get("last_verdict") or {}
assert lv.get("outcome") == "unlocked" and lv.get("modality") == "rgb", lv
PY
ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq

# 8f. Unwire $TARGET_PAM_SERVICE cleanly before EXTRA_PAM_SERVICES touches /etc/miru/backup/pam.service
log "Running miru unwire-pam on ${TARGET_PAM_SERVICE} ..."
miru unwire-pam
if grep -q "pam_miru.so" "/etc/pam.d/${TARGET_PAM_SERVICE}"; then
  fail "pam_miru.so still present in /etc/pam.d/${TARGET_PAM_SERVICE} after unwire-pam"
fi
STATUS_UNWIRED="$(USER="$TEST_USER" miru status --json)"
python3 - "$STATUS_UNWIRED" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["pam"]["wired"] is False, st
PY

# 8g. Extra explicit PAM services (e.g. kde on CachyOS) using test-camera mirud
EXTRA_TESTED=""
for extra_svc in $EXTRA_PAM_SERVICES; do
  log "Testing explicit miru setup-pam --service ${extra_svc} ..."
  miru setup-pam --service "$extra_svc"
  grep -q "pam_miru.so" "/etc/pam.d/${extra_svc}" || fail "pam_miru.so missing in /etc/pam.d/${extra_svc}"
  if [[ "$extra_svc" == "kde" ]]; then
    grep -q "allow_setuid" "/etc/pam.d/${extra_svc}" || fail "Expected allow_setuid in /etc/pam.d/kde"
  fi
  ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq
  EX_BF="$(/tmp/pam_harness --confdir /etc/pam.d --service "$extra_svc" --user "$TEST_USER" --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
  grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$EX_BF" || fail "Expected PAM_SUCCESS on ${extra_svc}: $EX_BF"
  miru unwire-pam --service "$extra_svc"
  if grep -q "pam_miru.so" "/etc/pam.d/${extra_svc}"; then
    fail "pam_miru.so still present in /etc/pam.d/${extra_svc} after unwire-pam"
  fi
  EXTRA_TESTED="${EXTRA_TESTED}${extra_svc},"
done
if [[ -n "$EXTRA_PAM_SERVICES" ]]; then
  STATUS_EXTRA_UNWIRED="$(USER="$TEST_USER" miru status --json)"
  python3 - "$STATUS_EXTRA_UNWIRED" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["pam"]["wired"] is False, st
PY
fi

# 9. Restore packaged mirud + config.toml, verify PAM_AUTHINFO_UNAVAIL with enrolled template, and clean up
log "Restoring packaged mirud and verifying PAM_AUTHINFO_UNAVAIL with enrolled template ..."
systemctl stop mirud.service
rm -f /run/miru/auth.sock /run/miru/ctl.sock /run/miru/ui.sock
install -Dm0755 /tmp/mirud.pkg.bak /usr/bin/mirud
python3 - /tmp/config.toml.pkg.bak /etc/miru/config.toml <<'PY'
import pathlib, sys, tomllib
src = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
dst = pathlib.Path(sys.argv[2])
out, sec = [], ""
replaced_dev = False
for line in src.splitlines():
    s = line.strip()
    if s.startswith("[") and not s.startswith("[["):
        if sec == "camera" and not replaced_dev:
            out.append('device = "/dev/miru-missing-video0"')
            replaced_dev = True
        sec = s.strip("[]")
        out.append(line)
        continue
    if sec == "camera" and s.startswith("device ="):
        out.append('device = "/dev/miru-missing-video0"')
        replaced_dev = True
        continue
    out.append(line)
if sec == "camera" and not replaced_dev:
    out.append('device = "/dev/miru-missing-video0"')
txt = "\n".join(out) + "\n"
tomllib.loads(txt)
dst.write_text(txt, encoding="utf-8")
PY
systemctl start mirud.service
wait_mirud_sockets || fail "Packaged mirud failed to restart after restore"

set +e
PROBE_UNAVAIL_OUT="$(/tmp/pam_harness --confdir /tmp/pam_probe --service miru-test --user "$TEST_USER" --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
if ! grep -q "Miru: look at the camera" <<<"$PROBE_UNAVAIL_OUT" || ! grep -q "PAM_RC_WAS_AUTHINFO_UNAVAIL" <<<"$PROBE_UNAVAIL_OUT"; then
  journalctl -u mirud.service -n 30 --no-pager >&2 || true
  ls -la /dev/video* >&2 || true
  fail "Expected PAM_AUTHINFO_UNAVAIL + camera prompt from packaged pam_miru.so after enroll: $PROBE_UNAVAIL_OUT"
fi

cp -f /tmp/config.toml.pkg.bak /etc/miru/config.toml
rm -rf /var/lib/miru/e2e_fixtures /tmp/cargo-target /tmp/miru-src /tmp/pam_probe

python3 - "$OUT_JSON" "$DISTRO_NAME" "$TARGET_PAM_SERVICE" "$ENROLL_GUI_STATUS" "$SYSTEMD_DROPIN_USED" "$SYSTEMD_DROPIN_NOTE" "${EXTRA_TESTED%,}" <<'PY'
import json, pathlib, sys
res = {
    "distro": sys.argv[2],
    "pam_service": sys.argv[3],
    "enroll_gui": sys.argv[4],
    "systemd_dropin_used": sys.argv[5] == "true",
    "systemd_dropin_note": sys.argv[6],
    "extra_pam_services": [s for s in sys.argv[7].split(",") if s],
    "checks": {
        "package_install": "PASS",
        "models_sha256_8": "PASS",
        "mirud_systemd_active": "PASS",
        "pam_setup_and_status": "PASS",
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
        "pam_unwire_clean": "PASS",
    },
}
pathlib.Path(sys.argv[1]).write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
PY

log "All E2E checks PASSED for ${DISTRO_NAME}!"
