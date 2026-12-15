#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/../lib/common.sh"

DISTRO="nixos"
require_free_disk_gb 10
require_host_prereqs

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

_nixos_cleanup() {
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
trap _nixos_cleanup EXIT

snapshot_host_state "$SNAP_BEFORE"
e2e_log "Generating deterministic synthetic fixtures for ${DISTRO}..."
python3 "$E2E_DIR/gen_fixtures.py" --out-dir "$FIXTURES_DIR" >"$WORK_TMP/fixtures.log"

BASE_IMAGE="${MIRU_NIX_IMAGE:-docker.io/nixos/nix:latest}"
e2e_log "Running ephemeral NixOS flake + runtime E2E in ${BASE_IMAGE} (no persistent /nix/store)..."

cat > "$WORK_TMP/run_inner.sh" <<'NIX_EOF'
#!/bin/sh
set -eu

log() { printf '[nixos][ctr] %s\n' "$*"; }

mkdir -p /etc/nix
printf 'experimental-features = nix-command flakes\n' >> /etc/nix/nix.conf

log "Copying clean source tree to /tmp/work ..."
mkdir -p /tmp/work/benchmarks
cp -a /src/Cargo.toml /src/Cargo.lock /src/flake.nix /src/LICENSE /src/THIRD_PARTY_NOTICES.md /tmp/work/
if [ -f /src/flake.lock ]; then
  cp -a /src/flake.lock /tmp/work/
fi
cp -a /src/crates /src/onboarding /src/packaging /tmp/work/
cp -a /src/benchmarks/selection.json /tmp/work/benchmarks/selection.json
rm -rf /tmp/work/onboarding/build

log "Running nix flake check path:/tmp/work ..."
nix flake check --no-write-lock-file path:/tmp/work

log "Building .#miru, .#miru-test, .#onnxruntime, and .#checks.x86_64-linux.nixos-module ..."
nix build --no-write-lock-file path:/tmp/work#miru -o /tmp/result-miru
nix build --no-write-lock-file path:/tmp/work#miru-test -o /tmp/result-miru-test
nix build --no-write-lock-file path:/tmp/work#onnxruntime -o /tmp/result-ort
nix build --no-write-lock-file path:/tmp/work#checks.x86_64-linux.nixos-module -o /tmp/result-nixos-check

cat > /tmp/dev_inner.sh <<'DEV_EOF'
#!/usr/bin/env bash
set -euo pipefail

log() { printf '[nixos][runtime] %s\n' "$*"; }
fail() { printf '[nixos][runtime][FAIL] %s\n' "$*" >&2; exit 1; }

test -x /tmp/result-miru/bin/miru
test -x /tmp/result-miru/bin/mirud
test -f /tmp/result-miru/lib/security/pam_miru.so
test -x /tmp/result-miru-test/bin/mirud
test -x /tmp/result-miru-test/bin/pam_harness
test -f /tmp/result-miru-test/lib/security/pam_miru.so
test -f /tmp/result-ort/lib/libonnxruntime.so
test -f /tmp/result-nixos-check/config.toml

log "Verifying nixosConfigurations / nixosModules.miru evaluated config.toml & ORT SHA-256 ..."
ORT_TARGET="$(readlink -f /tmp/result-ort/lib/libonnxruntime.so)"
ORT_SHA="$(sha256sum "$ORT_TARGET" | awk '{print $1}')"
grep -q "$ORT_SHA" /tmp/result-nixos-check/config.toml || fail "Evaluated NixOS config.toml missing ORT sha256 $ORT_SHA"
grep -q "$ORT_TARGET\|/lib/libonnxruntime.so" /tmp/result-nixos-check/config.toml || fail "Evaluated NixOS config.toml missing ort_dylib_path"

LINUX_PAM_DIR="$(ldd /tmp/result-miru-test/bin/pam_harness | awk '/libpam\.so/{print $3}' | head -n1 | xargs dirname | xargs dirname)"
test -d "${LINUX_PAM_DIR}/lib/security" || fail "Could not resolve linux-pam security dir: ${LINUX_PAM_DIR}"

if [[ ! -f /etc/nsswitch.conf ]]; then
  printf 'passwd: files\ngroup: files\nshadow: files\n' > /etc/nsswitch.conf
fi
if ! grep -q '^mirutest:' /etc/passwd 2>/dev/null; then
  printf 'mirutest:x:1001:1001:Miru Test:/home/mirutest:/bin/sh\n' >> /etc/passwd
fi
if ! grep -q '^mirutest:' /etc/group 2>/dev/null; then
  printf 'mirutest:x:1001:\n' >> /etc/group
fi
mkdir -p /home/mirutest
chown 1001:1001 /home/mirutest

mkdir -p /etc/miru /var/lib/miru/models /var/lib/miru/templates /var/lib/miru/prefs /run/miru /tmp/pam.d
chmod 0755 /etc/miru /var/lib/miru /var/lib/miru/models /var/lib/miru/prefs /run/miru
chmod 0700 /var/lib/miru/templates
dd if=/dev/urandom of=/etc/miru/master.key bs=32 count=1 status=none
chmod 0400 /etc/miru/master.key

for mf in /mnt/models/*.onnx; do
  ln -sf "$mf" "/var/lib/miru/models/$(basename "$mf")"
done
cp -f /tmp/result-nixos-check/config.toml /etc/miru/config.toml
chmod 0644 /etc/miru/config.toml

cat > /tmp/pam.d/gdm-password <<EOF
auth sufficient /tmp/result-miru/lib/security/pam_miru.so
auth required ${LINUX_PAM_DIR}/lib/security/pam_deny.so
EOF

cat > /tmp/pam.d/miru-test <<EOF
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] /tmp/result-miru/lib/security/pam_miru.so service=miru-test
auth required ${LINUX_PAM_DIR}/lib/security/pam_echo.so PAM_RC_WAS_IGNORE
auth requisite ${LINUX_PAM_DIR}/lib/security/pam_deny.so
auth required ${LINUX_PAM_DIR}/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth requisite ${LINUX_PAM_DIR}/lib/security/pam_deny.so
EOF

MIRUD_PID=""
cleanup_mirud() {
  if [[ -n "$MIRUD_PID" ]]; then
    kill "$MIRUD_PID" >/dev/null 2>&1 || true
    wait "$MIRUD_PID" >/dev/null 2>&1 || true
    MIRUD_PID=""
  fi
  rm -f /run/miru/auth.sock /run/miru/ctl.sock /run/miru/ui.sock
}
trap cleanup_mirud EXIT

wait_sockets() {
  local i
  for i in $(seq 1 40); do
    if [[ -S /run/miru/auth.sock && -S /run/miru/ctl.sock && -S /run/miru/ui.sock ]]; then
      return 0
    fi
    sleep 0.25
  done
  return 1
}

MIRU="/tmp/result-miru/bin/miru"
HARNESS="/tmp/result-miru-test/bin/pam_harness"

# 1. Packaged Nix mirud pre-enroll PAM_IGNORE (no_face) check
log "Testing Nix-built mirud (.#miru) pre-enroll PAM_IGNORE (no_face)..."
/tmp/result-miru/bin/mirud --config /etc/miru/config.toml > /tmp/mirud_pkg.log 2>&1 &
MIRUD_PID=$!
wait_sockets || { cat /tmp/mirud_pkg.log >&2 || true; fail "Nix mirud did not open sockets"; }

ST_PKG="$(USER=mirutest "$MIRU" status --json)"
python3 - "$ST_PKG" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["attention_model_loaded"] is True, st
assert st["pad_models"] >= 4, st
assert st["ir_experimental"] is True, st
PY

set +e
PRE_OUT="$("$HARNESS" --confdir /tmp/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "Miru: look at the camera" <<<"$PRE_OUT" || fail "pam_miru did not emit prompt before enroll: $PRE_OUT"
grep -q "PAM_RC_WAS_IGNORE" <<<"$PRE_OUT" || fail "Expected PAM_IGNORE before enroll: $PRE_OUT"
cleanup_mirud

# 2. Full biometric PAM roundtrip with Nix-built test-camera mirud (.#miru-test) + .#miru pam_miru.so
cp -a /mnt/fixtures /var/lib/miru/e2e_fixtures
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq

python3 - /tmp/result-nixos-check/config.toml /etc/miru/config.toml /var/lib/miru/e2e_fixtures/active_seq /var/lib/miru/e2e_fixtures/mock_sysfs <<'PY'
import pathlib, sys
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
    if sec == "camera" and s.startswith("modality ="):
        out.append('modality = "auto"'); continue
    if sec == "flash" and s.startswith("mode ="):
        out.append('mode = "off"'); continue
    out.append(line)
dst.write_text("\n".join(out) + "\n", encoding="utf-8")
PY

log "Starting Nix-built test-camera mirud..."
/tmp/result-miru-test/bin/mirud --config /etc/miru/config.toml > /tmp/mirud_test.log 2>&1 &
MIRUD_PID=$!
wait_sockets || { cat /tmp/mirud_test.log >&2 || true; fail "Nix test-camera mirud did not open sockets"; }

ENROLL_OUT="$("$MIRU" enroll --user mirutest --captures 5)"
log "$ENROLL_OUT"
grep -q "Enrolled user 'mirutest'" <<<"$ENROLL_OUT" || fail "Enroll failed: $ENROLL_OUT"
[[ "$(stat -c '%a' /var/lib/miru/templates/mirutest.bin)" == "600" ]] || fail "Template not 0600"

ln -sfn /var/lib/miru/e2e_fixtures/sequences/bonafide /var/lib/miru/e2e_fixtures/active_seq
BF_OUT="$("$HARNESS" --confdir /tmp/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$BF_OUT" || fail "Expected PAM_SUCCESS: $BF_OUT"

ln -sfn /var/lib/miru/e2e_fixtures/sequences/imposter /var/lib/miru/e2e_fixtures/active_seq
set +e
"$HARNESS" --confdir /tmp/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred >/dev/null 2>&1
IMP_RC=$?
set -e
[[ "$IMP_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for imposter, got $IMP_RC"

ln -sfn /var/lib/miru/e2e_fixtures/sequences/spoof /var/lib/miru/e2e_fixtures/active_seq
set +e
"$HARNESS" --confdir /tmp/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred >/dev/null 2>&1
SPF_RC=$?
set -e
[[ "$SPF_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for spoof, got $SPF_RC"

ln -sfn /var/lib/miru/e2e_fixtures/sequences/closed_eyes /var/lib/miru/e2e_fixtures/active_seq
set +e
CE_OUT="$("$HARNESS" --confdir /tmp/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "PAM_RC_WAS_IGNORE" <<<"$CE_OUT" || fail "Expected PAM_IGNORE for closed_eyes: $CE_OUT"

ln -sfn /var/lib/miru/e2e_fixtures/sequences/no_face /var/lib/miru/e2e_fixtures/active_seq
set +e
NF_OUT="$("$HARNESS" --confdir /tmp/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "PAM_RC_WAS_IGNORE" <<<"$NF_OUT" || fail "Expected PAM_IGNORE for no_face: $NF_OUT"

# 2b. Experimental IR path E2E on NixOS
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_bonafide /var/lib/miru/e2e_fixtures/active_seq
ST_IR_PRE="$(USER=mirutest "$MIRU" status --json)"
python3 - "$ST_IR_PRE" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["configured_modality"] == "auto" and st["camera_modality"] == "ir", st
assert st["ir_available"] is True and st["ir_enabled"] is True and st["ir_experimental"] is True, st
assert st["pad_models"] == 5 and st["template_modality"] == "rgb", st
PY
"$MIRU" enroll --user mirutest --captures 5 >/dev/null
IR_BF_OUT="$("$HARNESS" --confdir /tmp/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$IR_BF_OUT" || fail "Expected PAM_SUCCESS for IR bonafide: $IR_BF_OUT"
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_spoof /var/lib/miru/e2e_fixtures/active_seq
set +e
"$HARNESS" --confdir /tmp/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred >/dev/null 2>&1
IR_SPF_RC=$?
set -e
[[ "$IR_SPF_RC" -eq 7 ]] || fail "Expected PAM_AUTH_ERR (7) for IR spoof, got $IR_SPF_RC"
"$MIRU" ir off --user mirutest
ST_IR_OFF="$(USER=mirutest "$MIRU" status --json)"
python3 - "$ST_IR_OFF" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["ir_enabled"] is False and st["camera_modality"] == "rgb", st
PY
ln -sfn /var/lib/miru/e2e_fixtures/sequences/enroll /var/lib/miru/e2e_fixtures/active_seq
"$MIRU" enroll --user mirutest --captures 5 >/dev/null
"$MIRU" ir on --user mirutest
ln -sfn /var/lib/miru/e2e_fixtures/sequences/ir_emitter_off /var/lib/miru/e2e_fixtures/active_seq
IR_FB_OUT="$("$HARNESS" --confdir /tmp/pam.d --service gdm-password --user mirutest --tty /dev/tty1 --fail-on-prompt --no-acct --no-setcred 2>&1)"
grep -q "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" <<<"$IR_FB_OUT" || fail "Expected PAM_SUCCESS via safe RGB fallback on ir_emitter_off: $IR_FB_OUT"
ST_IR_FB="$(USER=mirutest "$MIRU" status --json)"
python3 - "$ST_IR_FB" <<'PY'
import json, sys
st = json.loads(sys.argv[1])
assert st["ir_emitter_off"] is True and st["camera_modality"] == "rgb", st
PY

cleanup_mirud

# 3. Packaged Nix mirud fail-closed PAM_AUTHINFO_UNAVAIL check with enrolled template
log "Testing Nix-built mirud (.#miru) fail-closed PAM_AUTHINFO_UNAVAIL with enrolled template..."
cp -f /tmp/result-nixos-check/config.toml /etc/miru/config.toml
chmod 0644 /etc/miru/config.toml
/tmp/result-miru/bin/mirud --config /etc/miru/config.toml > /tmp/mirud_pkg_post.log 2>&1 &
MIRUD_PID=$!
wait_sockets || { cat /tmp/mirud_pkg_post.log >&2 || true; fail "Nix mirud did not open sockets on post-enroll probe"; }

set +e
UNAVAIL_OUT="$("$HARNESS" --confdir /tmp/pam.d --service miru-test --user mirutest --tty /dev/tty1 --no-acct --no-setcred 2>&1)"
set -e
grep -q "Miru: look at the camera" <<<"$UNAVAIL_OUT" || fail "pam_miru did not emit prompt on post-enroll packaged mirud: $UNAVAIL_OUT"
grep -q "PAM_RC_WAS_AUTHINFO_UNAVAIL" <<<"$UNAVAIL_OUT" || fail "Expected PAM_AUTHINFO_UNAVAIL after enroll: $UNAVAIL_OUT"

cleanup_mirud

python3 - /out/inner_result.json <<'PY'
import json, pathlib, sys
res = {
    "distro": "nixos",
    "pam_service": "security.pam.services.gdm-password (pam_harness --confdir)",
    "systemd_dropin_used": False,
    "checks": {
        "nix_flake_check": "PASS",
        "nix_build_miru_and_miru_test": "PASS",
        "nixos_module_eval_and_ort_sha256": "PASS",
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
    },
}
pathlib.Path(sys.argv[1]).write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
PY

log "NixOS flake, module eval, and runtime E2E PASSED!"
DEV_EOF
chmod 0755 /tmp/dev_inner.sh

log "Entering nix develop shell for runtime verification (python3, linux-pam, gcc)..."
nix develop --no-write-lock-file path:/tmp/work -c bash /tmp/dev_inner.sh
NIX_EOF
chmod 0755 "$WORK_TMP/run_inner.sh"

NIX_RC=0
podman run --rm -i \
  --network=host \
  -v "$REPO_ROOT:/src:ro" \
  -v "$MODELS_HOST_DIR:/mnt/models:ro" \
  -v "$FIXTURES_DIR:/mnt/fixtures:ro" \
  -v "$OUT_DIR:/out:rw" \
  -v "$WORK_TMP/run_inner.sh:/mnt/run_inner.sh:ro" \
  "$BASE_IMAGE" \
  sh /mnt/run_inner.sh >"$LOG_FILE" 2>&1 || NIX_RC=$?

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
  printf '{"pam_service":"nixos","checks":{"nixos_e2e":"FAIL"}}\n' > "$SAVED_INNER"
fi

if prune_podman_and_tmp && [[ ! -e /nix/store ]]; then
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
if [[ "$NIX_RC" -eq 0 && "$HOST_OK" == "true" && "$CLEANUP_OK" == "true" && "$INNER_JSON_OK" == "true" ]]; then
  FINAL_STATUS="PASS"
fi

python3 - "$SAVED_INNER" "$DETAILS_JSON" "$PRE_DISK" "$POST_DISK" "$HOST_OK" "$CLEANUP_OK" "$LOG_FILE" "$NIX_RC" "$INNER_JSON_OK" <<'PY'
import json, pathlib, sys
try:
    inner = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
    if not isinstance(inner, dict):
        inner = {"checks": {"nixos_e2e": "FAIL"}}
except Exception:
    inner = {"checks": {"nixos_e2e": "FAIL"}}
tail = pathlib.Path(sys.argv[7]).read_text(encoding="utf-8", errors="replace")[-3000:]
obj = {
    "pre_disk_free": sys.argv[3],
    "post_disk_free": sys.argv[4],
    "pam_service": inner.get("pam_service", "nixos"),
    "systemd_dropin_used": False,
    "host_integrity_ok": sys.argv[5] == "true",
    "cleanup_ok": sys.argv[6] == "true",
    "host_nix_store_absent": not pathlib.Path("/nix/store").exists(),
    "checks": inner.get("checks", {}),
    "notes": f"nix_rc={sys.argv[8]}, inner_json_ok={sys.argv[9]}",
    "log_tail": tail,
}
pathlib.Path(sys.argv[2]).write_text(json.dumps(obj, indent=2) + "\n", encoding="utf-8")
PY

write_distro_report "$DISTRO" "$FINAL_STATUS" "$DETAILS_JSON"
rm -rf "$WORK_TMP"
trap - EXIT

if [[ "$FINAL_STATUS" != "PASS" ]]; then
  e2e_err "${DISTRO} E2E FAILED (nix_rc=${NIX_RC}, host_ok=${HOST_OK}, cleanup_ok=${CLEANUP_OK}, inner_json_ok=${INNER_JSON_OK}). See $REPORTS_DIR/${DISTRO}.md"
  exit 1
fi
e2e_log "${DISTRO} E2E PASSED! Report: $REPORTS_DIR/${DISTRO}.md"
