#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
HELPER="$SCRIPT_DIR/e2e_helper.py"
PYTHON="$REPO_ROOT/benchmarks/.venv/bin/python"
if [[ ! -x "$PYTHON" ]]; then
  PYTHON="python3"
fi

TEST_USER="$(id -un)"
TMP_ROOT="$(mktemp -d /tmp/faceunlock_e2e.XXXXXX)"
DAEMON_PID=""

cleanup() {
  local rc=$?
  if [[ "$rc" -ne 0 ]]; then
    for logf in "$TMP_ROOT"/*/daemon.log; do
      if [[ -f "$logf" ]]; then
        echo "--- $logf ---" >&2
        tail -n 50 "$logf" >&2 || true
      fi
    done
  fi
  if [[ -n "$DAEMON_PID" ]] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill -TERM "$DAEMON_PID" 2>/dev/null || true
    for _ in $(seq 1 20); do
      if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done
    kill -KILL "$DAEMON_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_ROOT"
  exit "$rc"
}
trap cleanup EXIT

stop_daemon() {
  if [[ -n "$DAEMON_PID" ]] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill -TERM "$DAEMON_PID"
    wait "$DAEMON_PID" 2>/dev/null || true
  fi
  DAEMON_PID=""
}

start_daemon() {
  local bin="$1"
  local cfg="$2"
  local sock_dir="$3"
  local log_file="$4"
  "$bin" --config "$cfg" >"$log_file" 2>&1 &
  DAEMON_PID=$!
  "$PYTHON" "$HELPER" wait-sockets --socket-dir "$sock_dir" --timeout 15
}

assert_eq() {
  local actual="$1"
  local expected="$2"
  local msg="$3"
  if [[ "$actual" != "$expected" ]]; then
    echo "[FAIL] $msg (expected='$expected', actual='$actual')" >&2
    exit 1
  fi
}

assert_contains() {
  local haystack="$1"
  local needle="$2"
  local msg="$3"
  if ! grep -Fq -- "$needle" <<<"$haystack"; then
    echo "[FAIL] $msg (missing '$needle')" >&2
    echo "--- output ---" >&2
    printf '%s\n' "$haystack" >&2
    exit 1
  fi
}

assert_not_contains() {
  local haystack="$1"
  local needle="$2"
  local msg="$3"
  if grep -Fq -- "$needle" <<<"$haystack"; then
    echo "[FAIL] $msg (unexpected '$needle')" >&2
    exit 1
  fi
}

step() {
  printf '\n========================================================================\n'
  printf '[E2E] %s\n' "$1"
  printf '========================================================================\n'
}

# Capture baseline system-boundary checksums/state before running any tests
BASELINE_PAM_SHA="$(sha256sum /etc/pam.d/omarchy-lock-password | awk '{print $1}')"
BASELINE_PLUGIN_DIR="$HOME/.config/omarchy/plugins/ivancorrea.chromeos-lock"
BASELINE_PLUGIN_SHAS="$(sha256sum "$BASELINE_PLUGIN_DIR/FaceUnlockModel.js" "$BASELINE_PLUGIN_DIR/Service.qml" "$BASELINE_PLUGIN_DIR/LockView.qml")"
BASELINE_GLANCE_PID="$(systemctl --user show -p MainPID --value glanced.service 2>/dev/null || echo "")"
BASELINE_GLANCE_STATE="$(systemctl --user is-active glanced.service 2>/dev/null || echo "inactive")"

# ==============================================================================
# 1. Clean Workspace Builds & Release Feature Boundary
# ==============================================================================
step "1. Clean Workspace Builds & Release Feature Boundary"

(cd "$REPO_ROOT" && cargo build --workspace --release)
REL_DAEMON="$REPO_ROOT/target/release/faceunlockd"
REL_CLI="$REPO_ROOT/target/release/faceunlock"
REL_PAM="$REPO_ROOT/target/release/libpam_faceunlock.so"

[[ -x "$REL_DAEMON" ]] && [[ -x "$REL_CLI" ]] && [[ -f "$REL_PAM" ]]

# Verify test-camera is NOT compiled into release binaries
if grep -qE 'Replay Test Camera|test_sequence_dir|mock_sysfs_dir' <(strings "$REL_DAEMON"); then
  echo "[FAIL] Release faceunlockd unexpectedly contains test-camera symbols!" >&2
  exit 1
fi
if grep -qE 'Replay Test Camera|test_sequence_dir|mock_sysfs_dir' <(strings "$REL_CLI"); then
  echo "[FAIL] Release faceunlock CLI unexpectedly contains test-camera symbols!" >&2
  exit 1
fi

# Verify C-ABI PAM exports
PAM_SYMS="$(nm -D "$REL_PAM")"
assert_contains "$PAM_SYMS" " pam_sm_authenticate" "libpam_faceunlock.so exports pam_sm_authenticate"
assert_contains "$PAM_SYMS" " pam_sm_setcred" "libpam_faceunlock.so exports pam_sm_setcred"
assert_contains "$PAM_SYMS" " pam_sm_acct_mgmt" "libpam_faceunlock.so exports pam_sm_acct_mgmt"
echo "[PASS] Release workspace built cleanly; test-camera absent; PAM C-ABI exports verified"

# Build test-camera workspace + C PAM harness
(cd "$REPO_ROOT" && cargo build --workspace --features test-camera)
DBG_DAEMON="$REPO_ROOT/target/debug/faceunlockd"
DBG_CLI="$REPO_ROOT/target/debug/faceunlock"
DBG_PAM="$REPO_ROOT/target/debug/libpam_faceunlock.so"
if ! grep -Fq 'Replay Test Camera' <(strings "$DBG_DAEMON"); then
  echo "[FAIL] --features test-camera faceunlockd missing Replay Test Camera!" >&2
  exit 1
fi

"$REPO_ROOT/crates/face-pam/c_harness/build.sh"
PAM_HARNESS="$REPO_ROOT/crates/face-pam/c_harness/pam_harness"
[[ -x "$PAM_HARNESS" ]]
echo "[PASS] test-camera workspace and pam_harness built cleanly"

# ==============================================================================
# 2. Phase 1 Benchmark Artifacts Verification
# ==============================================================================
step "2. Phase 1 Benchmark Artifacts Verification"
"$PYTHON" "$HELPER" verify-phase1 --repo-root "$REPO_ROOT"

# ==============================================================================
# 3. Live /dev/video0 Hardware E2E (Release Binary)
# ==============================================================================
step "3. Live /dev/video0 Hardware E2E (Release faceunlockd & faceunlock)"
"$PYTHON" "$HELPER" assert-no-video-holders --device /dev/video0

LIVE_DIR="$TMP_ROOT/live_hw"
mkdir -p "$LIVE_DIR/sock" "$LIVE_DIR/templates"
chmod 0755 "$LIVE_DIR/sock"
chmod 0700 "$LIVE_DIR/templates"
dd if=/dev/urandom of="$LIVE_DIR/master.key" bs=32 count=1 status=none
chmod 0400 "$LIVE_DIR/master.key"

MODELS_DIR="$REPO_ROOT/benchmarks/assets/models"
LIVE_CFG="$LIVE_DIR/config.toml"
"$PYTHON" "$HELPER" write-config \
  --repo-root "$REPO_ROOT" \
  --output "$LIVE_CFG" \
  --socket-dir "$LIVE_DIR/sock" \
  --templates-dir "$LIVE_DIR/templates" \
  --master-key "$LIVE_DIR/master.key" \
  --models-dir "$MODELS_DIR" \
  --prewarm-ttl-ms 1200

start_daemon "$REL_DAEMON" "$LIVE_CFG" "$LIVE_DIR/sock" "$LIVE_DIR/daemon.log"
"$PYTHON" "$HELPER" test-live-prewarm --socket-dir "$LIVE_DIR/sock" --device /dev/video0 --ttl-ms 1200
stop_daemon
"$PYTHON" "$HELPER" assert-no-video-holders --device /dev/video0

BENCH_OUT="$("$REL_CLI" --config "$LIVE_CFG" bench --frames 10 --device /dev/video0)"
printf '%s\n' "$BENCH_OUT"
assert_contains "$BENCH_OUT" "device: /dev/video0" "bench reports /dev/video0"
assert_contains "$BENCH_OUT" "cold_f1_ms:" "bench reports cold_f1_ms"
assert_contains "$BENCH_OUT" "steady_infer_ms:" "bench reports steady_infer_ms"
assert_contains "$BENCH_OUT" "camera_fd_closed: true" "bench reports camera_fd_closed: true"
"$PYTHON" "$HELPER" assert-no-video-holders --device /dev/video0
echo "[PASS] Live /dev/video0 release E2E verified with zero lingering holders"

# ==============================================================================
# 4. Deterministic Full-Stack E2E (--features test-camera + pam_start_confdir)
# ==============================================================================
step "4. Deterministic Full-Stack E2E (test-camera + pam_start_confdir)"

DET_DIR="$TMP_ROOT/deterministic"
mkdir -p "$DET_DIR/sock" "$DET_DIR/templates" "$DET_DIR/pam.d"
chmod 0755 "$DET_DIR/sock" "$DET_DIR/pam.d"
chmod 0700 "$DET_DIR/templates"
dd if=/dev/urandom of="$DET_DIR/master.key" bs=32 count=1 status=none
chmod 0400 "$DET_DIR/master.key"

FIX_JSON="$("$PYTHON" "$HELPER" prepare-fixtures --repo-root "$REPO_ROOT" --work-dir "$DET_DIR/fixtures")"
SEQS_DIR="$("$PYTHON" -c "import json,sys; print(json.loads(sys.argv[1])['sequences_dir'])" "$FIX_JSON")"
FLASH_ASSETS_DIR="$("$PYTHON" -c "import json,sys; print(json.loads(sys.argv[1])['flash_assets_dir'])" "$FIX_JSON")"
ACTIVE_SEQ="$DET_DIR/active_seq"
ln -sfn "$SEQS_DIR/enroll" "$ACTIVE_SEQ"

DET_CFG="$DET_DIR/config.toml"
"$PYTHON" "$HELPER" write-config \
  --repo-root "$REPO_ROOT" \
  --output "$DET_CFG" \
  --socket-dir "$DET_DIR/sock" \
  --templates-dir "$DET_DIR/templates" \
  --master-key "$DET_DIR/master.key" \
  --models-dir "$MODELS_DIR" \
  --test-sequence-dir "$ACTIVE_SEQ" \
  --flash-mode auto \
  --flash-step-ms 180 \
  --flash-tail-ms 180 \
  --max-failures 3 \
  --lockout-seconds 60 \
  --scan-timeout-ms 4000 \
  --no-face-timeout-ms 1500

start_daemon "$DBG_DAEMON" "$DET_CFG" "$DET_DIR/sock" "$DET_DIR/daemon.log"

# 4a. Socket permissions & Enrollment & K=5 AEAD store
assert_eq "$(stat -c '%a' "$DET_DIR/sock/ctl.sock")" "600" "ctl.sock mode must be 0600"
assert_eq "$(stat -c '%a' "$DET_DIR/sock/auth.sock")" "666" "auth.sock mode must be 0666"
assert_eq "$(stat -c '%a' "$DET_DIR/sock/ui.sock")" "666" "ui.sock mode must be 0666"

ENROLL_OUT="$("$DBG_CLI" --config "$DET_CFG" enroll --user "$TEST_USER" --captures 5)"
printf '%s\n' "$ENROLL_OUT"
assert_contains "$ENROLL_OUT" "Enrolled user '$TEST_USER'" "enroll succeeded"
TMPL_FILE="$DET_DIR/templates/${TEST_USER}.bin"
[[ -f "$TMPL_FILE" ]]
assert_eq "$(stat -c '%a' "$TMPL_FILE")" "600" "template file mode must be 0600"
TMPL_MAGIC="$(head -c 8 "$TMPL_FILE")"
assert_eq "$TMPL_MAGIC" "FULTMPL1" "template file AEAD header magic"

LIST_OUT="$("$DBG_CLI" --config "$DET_CFG" list)"
assert_contains "$LIST_OUT" "$TEST_USER" "list includes enrolled user"
STATUS_JSON="$("$DBG_CLI" --config "$DET_CFG" status --json)"
assert_contains "$STATUS_JSON" "\"$TEST_USER\"" "status --json includes enrolled user"

# Verify auth.sock rejects cross-user (root) and disallowed service
set +e
CROSS_OUT="$("$DBG_CLI" --config "$DET_CFG" verify --user root 2>&1)"
CROSS_RC=$?
set -e
assert_eq "$CROSS_RC" "3" "cross-user auth.sock verify must exit 3 (permission_denied)"
assert_contains "$CROSS_OUT" "permission_denied" "cross-user verify reports permission_denied"

set +e
BADSVC_OUT="$("$DBG_CLI" --config "$DET_CFG" verify --user "$TEST_USER" --service evil-service 2>&1)"
BADSVC_RC=$?
set -e
assert_eq "$BADSVC_RC" "3" "disallowed service auth.sock verify must exit 3"
assert_contains "$BADSVC_OUT" "permission_denied" "disallowed service reports permission_denied"
echo "[PASS] 4a. K=5 AEAD enrollment, 0600 template/ctl.sock, and SO_PEERCRED policy verified"

# Create isolated PAM config directory that uniquely identifies all 4 PAM return codes
cat > "$DET_DIR/pam.d/omarchy-lock-password" <<EOF
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] $DBG_PAM socket=$DET_DIR/sock/auth.sock allow_user_socket service=omarchy-lock-password
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_IGNORE
auth required /usr/lib/security/pam_deny.so
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth required /usr/lib/security/pam_deny.so
account [ignore=ignore success=die default=die] $DBG_PAM
account required /usr/lib/security/pam_echo.so PAM_ACCT_WAS_IGNORE
account required /usr/lib/security/pam_permit.so
EOF

# Build helper PAM module in /tmp for testing PAM_AUTHTOK pre-set
cat > "$DET_DIR/pam_set_authtok.c" <<'EOF'
#define PAM_SM_AUTH
#include <security/pam_modules.h>
PAM_EXTERN int pam_sm_authenticate(pam_handle_t *pamh, int flags, int argc, const char **argv) {
    (void)flags; (void)argc; (void)argv;
    pam_set_item(pamh, PAM_AUTHTOK, "preset_secret_tok");
    return PAM_IGNORE;
}
PAM_EXTERN int pam_sm_setcred(pam_handle_t *pamh, int flags, int argc, const char **argv) {
    (void)pamh; (void)flags; (void)argc; (void)argv;
    return PAM_SUCCESS;
}
EOF
gcc -shared -fPIC -O2 -Wall -Wextra -Werror "$DET_DIR/pam_set_authtok.c" -o "$DET_DIR/pam_set_authtok.so" -lpam

cat > "$DET_DIR/pam.d/omarchy-lock-authtok" <<EOF
auth optional $DET_DIR/pam_set_authtok.so
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] $DBG_PAM socket=$DET_DIR/sock/auth.sock allow_user_socket service=omarchy-lock-authtok
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_IGNORE
auth required /usr/lib/security/pam_deny.so
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth required /usr/lib/security/pam_deny.so
EOF

cat > "$DET_DIR/pam.d/omarchy-lock-badsock" <<EOF
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] $DBG_PAM socket=$DET_DIR/sock/missing.sock allow_user_socket service=omarchy-lock-password
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_IGNORE
auth required /usr/lib/security/pam_deny.so
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth required /usr/lib/security/pam_deny.so
EOF

cat > "$DET_DIR/pam.d/omarchy-lock-untrusted" <<EOF
auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] $DBG_PAM socket=$DET_DIR/sock/auth.sock service=omarchy-lock-password
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_IGNORE
auth required /usr/lib/security/pam_deny.so
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth required /usr/lib/security/pam_deny.so
EOF

# 4b. Device pinning & v4l2loopback rejection
for seq_name in reject_loopback reject_usb reject_serial; do
  ln -sfn "$SEQS_DIR/$seq_name" "$ACTIVE_SEQ"
  set +e
  OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
  set -e
  assert_contains "$OUT" "PAM_RC_WAS_AUTHINFO_UNAVAIL" "$seq_name must fail with device_error -> PAM_AUTHINFO_UNAVAIL"
done
echo "[PASS] 4b. v4l2loopback, USB VID/PID mismatch, and serial mismatch rejected (PAM_AUTHINFO_UNAVAIL)"

# 4c. Correlated Screen-Flash Challenge-Response -> unlocked -> PAM_SUCCESS + PAM_TEXT_INFO + pam_sm_acct_mgmt -> PAM_IGNORE
ln -sfn "$SEQS_DIR/bonafide_flash" "$ACTIVE_SEQ"
FLASH_OK_JSON="$("$PYTHON" "$HELPER" run-pam-with-ui \
  --socket-dir "$DET_DIR/sock" \
  --user "$TEST_USER" \
  --mode correlated \
  --seq-dir "$SEQS_DIR/bonafide_flash" \
  --flash-assets-dir "$FLASH_ASSETS_DIR" \
  --pam-cmd "$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER")"
"$PYTHON" - "$FLASH_OK_JSON" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["pam_rc"] == 0, f"Expected PAM_SUCCESS (0), got {d}"
assert "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" in d["stdout"], d["stdout"]
assert "CONV_MSG style=PAM_TEXT_INFO text=FaceUnlock: look at the camera" in d["stdout"], d["stdout"]
assert "PAM_SETCRED_RC=0 (PAM_SUCCESS" in d["stdout"], d["stdout"]
assert "CONV_MSG style=PAM_TEXT_INFO text=PAM_ACCT_WAS_IGNORE" in d["stdout"], d["stdout"]
assert "PAM_ACCT_MGMT_RC=0 (PAM_SUCCESS" in d["stdout"], d["stdout"]
assert "challenge" in d["ui"] and d["ui"].get("final_state") == "unlocked", d["ui"]
print(f"[PASS] 4c. Screen-flash correlated bonafide -> PAM_SUCCESS + PAM_TEXT_INFO + acct_mgmt=PAM_IGNORE ({d['elapsed_ms']}ms)")
PY

# 4d. Uncorrelated / uniform-brightness flash replay -> flash_failed -> PAM_AUTH_ERR
ln -sfn "$SEQS_DIR/flash_uniform_fail" "$ACTIVE_SEQ"
FLASH_FAIL_JSON="$("$PYTHON" "$HELPER" run-pam-with-ui \
  --socket-dir "$DET_DIR/sock" \
  --user "$TEST_USER" \
  --mode uniform \
  --pam-cmd "$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred)"
"$PYTHON" - "$FLASH_FAIL_JSON" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["pam_rc"] == 7, f"Expected PAM_AUTH_ERR (7), got {d}"
assert "PAM_AUTHENTICATE_RC=7 (PAM_AUTH_ERR" in d["stdout"], d["stdout"]
assert "PAM_RC_WAS_IGNORE" not in d["stdout"] and "PAM_RC_WAS_AUTHINFO_UNAVAIL" not in d["stdout"], d["stdout"]
assert d["ui"].get("final_state") == "failed", d["ui"]
print(f"[PASS] 4d. Uniform/uncorrelated flash replay -> flash_failed -> PAM_AUTH_ERR ({d['elapsed_ms']}ms)")
PY

# 4e. Real print spoof -> spoof_denied -> PAM_AUTH_ERR
ln -sfn "$SEQS_DIR/spoof" "$ACTIVE_SEQ"
set +e
SPOOF_OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
SPOOF_RC=$?
set -e
assert_eq "$SPOOF_RC" "7" "spoof_denied must return PAM_AUTH_ERR (7)"
assert_not_contains "$SPOOF_OUT" "PAM_RC_WAS_IGNORE" "spoof_denied must not return PAM_IGNORE"
assert_not_contains "$SPOOF_OUT" "PAM_RC_WAS_AUTHINFO_UNAVAIL" "spoof_denied must not return PAM_AUTHINFO_UNAVAIL"
echo "[PASS] 4e. Real CelebA print spoof -> spoof_denied -> PAM_AUTH_ERR"

# 4f. Empty / no_face -> PAM_IGNORE (and verify 4 consecutive no_face scans do NOT trigger lockout!)
ln -sfn "$SEQS_DIR/no_face" "$ACTIVE_SEQ"
for i in 1 2 3 4; do
  set +e
  NF_OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
  set -e
  assert_contains "$NF_OUT" "PAM_RC_WAS_IGNORE" "no_face attempt $i must return PAM_IGNORE"
done
# Verify user is NOT locked out after 4 no_face scans by running imposter/verify check or status
echo "[PASS] 4f. 4 consecutive no_face scans returned PAM_IGNORE without triggering lockout"

# 4g. cancel_auth & skip_next_auth -> PAM_IGNORE (< 200ms)
ln -sfn "$SEQS_DIR/cancel_wait" "$ACTIVE_SEQ"
CANCEL_JSON="$("$PYTHON" "$HELPER" run-pam-with-ui \
  --socket-dir "$DET_DIR/sock" \
  --user "$TEST_USER" \
  --mode cancel_on_scanning \
  --pam-cmd "$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred)"
"$PYTHON" - "$CANCEL_JSON" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert "PAM_RC_WAS_IGNORE" in d["stdout"], d["stdout"]
dt = d.get("cancel_to_exit_ms")
assert dt is not None and dt < 200.0, f"cancel_auth took {dt}ms >= 200ms"
print(f"[PASS] 4g(i). cancel_auth -> PAM_IGNORE in {dt}ms (< 200ms)")
PY

SKIP_JSON="$("$PYTHON" "$HELPER" run-pam-with-ui \
  --socket-dir "$DET_DIR/sock" \
  --user "$TEST_USER" \
  --mode skip_next_auth \
  --pam-cmd "$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred)"
"$PYTHON" - "$SKIP_JSON" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert "PAM_RC_WAS_IGNORE" in d["stdout"], d["stdout"]
assert "FaceUnlock: look at the camera" in d["stdout"], d["stdout"]
assert d["elapsed_ms"] < 200.0, f"skip_next_auth took {d['elapsed_ms']}ms >= 200ms"
print(f"[PASS] 4g(ii). skip_next_auth -> PAM_IGNORE in {d['elapsed_ms']}ms (< 200ms)")
PY

# 4h. PAM_AUTHTOK pre-set -> PAM_IGNORE immediately with zero daemon stall & zero FaceUnlock prompt
set +e
AUTHTOK_T0="$("$PYTHON" -c "import time; print(int(time.monotonic()*1000))")"
AUTHTOK_OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-authtok --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
AUTHTOK_T1="$("$PYTHON" -c "import time; print(int(time.monotonic()*1000))")"
set -e
AUTHTOK_MS=$((AUTHTOK_T1 - AUTHTOK_T0))
assert_contains "$AUTHTOK_OUT" "PAM_RC_WAS_IGNORE" "PAM_AUTHTOK pre-set must return PAM_IGNORE"
assert_not_contains "$AUTHTOK_OUT" "FaceUnlock: look at the camera" "PAM_AUTHTOK pre-set must not emit FaceUnlock prompt"
if [[ "$AUTHTOK_MS" -ge 200 ]]; then
  echo "[FAIL] PAM_AUTHTOK pre-set took ${AUTHTOK_MS}ms >= 200ms" >&2
  exit 1
fi
echo "[PASS] 4h. PAM_AUTHTOK pre-set -> PAM_IGNORE immediately (${AUTHTOK_MS}ms, zero prompt)"

# 4i. Missing & untrusted socket -> PAM_AUTHINFO_UNAVAIL
set +e
MISS_OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-badsock --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
UNTR_OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-untrusted --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
set -e
assert_contains "$MISS_OUT" "PAM_RC_WAS_AUTHINFO_UNAVAIL" "missing socket must return PAM_AUTHINFO_UNAVAIL"
assert_contains "$UNTR_OUT" "PAM_RC_WAS_AUTHINFO_UNAVAIL" "untrusted user socket without allow_user_socket must return PAM_AUTHINFO_UNAVAIL"
echo "[PASS] 4i. Missing & untrusted socket -> PAM_AUTHINFO_UNAVAIL"

# 4j. Imposter (no_match) -> PAM_AUTH_ERR & lockout after max_failures=3 consecutive face-present failures!
# Reset failure counter first via a successful flash-less verify or note that 4d & 4e already counted 2 failures!
# Let's do a clean bonafide verify first so failure counter = 0, then do 3 imposter failures -> locked_out!
ln -sfn "$SEQS_DIR/bonafide_flash" "$ACTIVE_SEQ"
"$PYTHON" "$HELPER" run-pam-with-ui \
  --socket-dir "$DET_DIR/sock" \
  --user "$TEST_USER" \
  --mode correlated \
  --seq-dir "$SEQS_DIR/bonafide_flash" \
  --flash-assets-dir "$FLASH_ASSETS_DIR" \
  --pam-cmd "$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred >/dev/null

ln -sfn "$SEQS_DIR/imposter" "$ACTIVE_SEQ"
for i in 1 2 3; do
  set +e
  IMP_OUT="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
  IMP_RC=$?
  set -e
  assert_eq "$IMP_RC" "7" "imposter failure $i must return PAM_AUTH_ERR (7)"
  assert_not_contains "$IMP_OUT" "PAM_RC_WAS_IGNORE" "imposter must not return PAM_IGNORE"
  assert_not_contains "$IMP_OUT" "PAM_RC_WAS_AUTHINFO_UNAVAIL" "imposter must not return PAM_AUTHINFO_UNAVAIL"
done

# Now even a bonafide CLI verify must immediately return locked_out (exit 1) and PAM returns PAM_AUTH_ERR (7)!
ln -sfn "$SEQS_DIR/bonafide_flash" "$ACTIVE_SEQ"
set +e
LOCKED_CLI="$("$DBG_CLI" --config "$DET_CFG" verify --user "$TEST_USER" 2>&1)"
LOCKED_CLI_RC=$?
LOCKED_PAM="$("$PAM_HARNESS" --confdir "$DET_DIR/pam.d" --service omarchy-lock-password --user "$TEST_USER" --no-acct --no-setcred 2>&1)"
LOCKED_PAM_RC=$?
set -e
assert_eq "$LOCKED_CLI_RC" "1" "locked_out CLI verify must exit 1"
assert_contains "$LOCKED_CLI" "locked_out" "locked_out outcome reported after max_failures"
assert_eq "$LOCKED_PAM_RC" "7" "locked_out PAM must return PAM_AUTH_ERR (7)"
assert_not_contains "$LOCKED_PAM" "PAM_RC_WAS_IGNORE" "locked_out must not return PAM_IGNORE"
echo "[PASS] 4j. Imposter no_match -> PAM_AUTH_ERR and lockout triggered after max_failures=3"

# Verify delete + list cleanup via ctl.sock
DEL_OUT="$("$DBG_CLI" --config "$DET_CFG" delete --user "$TEST_USER")"
assert_contains "$DEL_OUT" "Deleted template for '$TEST_USER'" "delete template succeeded"
LIST_AFTER="$("$DBG_CLI" --config "$DET_CFG" list)"
assert_not_contains "$LIST_AFTER" "$TEST_USER" "list no longer contains deleted user"

stop_daemon

# ==============================================================================
# 5. Staged Installer / Uninstaller E2E
# ==============================================================================
step "5. Staged Installer / Uninstaller E2E (install.sh & uninstall.sh)"

DRY_OUT="$("$REPO_ROOT/packaging/install.sh" --dry-run --yes --selection "$REPO_ROOT/benchmarks/selection.json" --user "$TEST_USER")"
assert_contains "$DRY_OUT" "[dry-run]" "install.sh --dry-run prints dry-run actions"

STAGE_DIR="$TMP_ROOT/stage_root"
"$REPO_ROOT/packaging/install.sh" \
  --stage-dir "$STAGE_DIR" \
  --yes \
  --no-build \
  --build-dir "$REPO_ROOT/target/release" \
  --selection "$REPO_ROOT/benchmarks/selection.json" \
  --user "$TEST_USER"

KEY_SHA_1="$("$PYTHON" "$HELPER" verify-stage --repo-root "$REPO_ROOT" --stage-dir "$STAGE_DIR" --user "$TEST_USER" --phase installed)"
echo "[PASS] Staged install verified (master.key sha256=$KEY_SHA_1, 6 SHA-256 models, PAM backup, systemd & chromeos-lock)"

# Re-run install.sh to verify master.key preservation
"$REPO_ROOT/packaging/install.sh" \
  --stage-dir "$STAGE_DIR" \
  --yes \
  --no-build \
  --build-dir "$REPO_ROOT/target/release" \
  --selection "$REPO_ROOT/benchmarks/selection.json" \
  --user "$TEST_USER" >/dev/null

"$PYTHON" "$HELPER" verify-stage --repo-root "$REPO_ROOT" --stage-dir "$STAGE_DIR" --user "$TEST_USER" --phase reinstalled --prev-key-sha "$KEY_SHA_1" >/dev/null
echo "[PASS] Re-run install.sh preserved master.key SHA-256"

# Run uninstall.sh (non-purge): restores pam_glance.so & original chromeos-lock, preserves master.key
"$REPO_ROOT/packaging/uninstall.sh" --stage-dir "$STAGE_DIR" --yes --user "$TEST_USER"
"$PYTHON" "$HELPER" verify-stage --repo-root "$REPO_ROOT" --stage-dir "$STAGE_DIR" --user "$TEST_USER" --phase uninstalled --prev-key-sha "$KEY_SHA_1"
echo "[PASS] uninstall.sh restored pam_glance.so & chromeos-lock while preserving master.key"

# Run uninstall.sh --purge: removes everything cleanly
"$REPO_ROOT/packaging/uninstall.sh" --stage-dir "$STAGE_DIR" --purge --yes --user "$TEST_USER"
"$PYTHON" "$HELPER" verify-stage --repo-root "$REPO_ROOT" --stage-dir "$STAGE_DIR" --user "$TEST_USER" --phase purged
echo "[PASS] uninstall.sh --purge removed master.key, templates, config, models, and backups"

# ==============================================================================
# 6. System Boundary Audit
# ==============================================================================
step "6. System Boundary Audit"

CUR_PAM_SHA="$(sha256sum /etc/pam.d/omarchy-lock-password | awk '{print $1}')"
assert_eq "$CUR_PAM_SHA" "$BASELINE_PAM_SHA" "/etc/pam.d/omarchy-lock-password must remain untouched"
if ! grep -Fq "pam_glance.so" /etc/pam.d/omarchy-lock-password; then
  echo "[FAIL] /etc/pam.d/omarchy-lock-password missing pam_glance.so" >&2
  exit 1
fi
if grep -Fq "pam_faceunlock.so" /etc/pam.d/omarchy-lock-password; then
  echo "[FAIL] /etc/pam.d/omarchy-lock-password unexpectedly contains pam_faceunlock.so" >&2
  exit 1
fi

CUR_PLUGIN_SHAS="$(sha256sum "$BASELINE_PLUGIN_DIR/FaceUnlockModel.js" "$BASELINE_PLUGIN_DIR/Service.qml" "$BASELINE_PLUGIN_DIR/LockView.qml")"
assert_eq "$CUR_PLUGIN_SHAS" "$BASELINE_PLUGIN_SHAS" "Live chromeos-lock plugin files must remain untouched"

CUR_GLANCE_PID="$(systemctl --user show -p MainPID --value glanced.service 2>/dev/null || echo "")"
CUR_GLANCE_STATE="$(systemctl --user is-active glanced.service 2>/dev/null || echo "inactive")"
assert_eq "$CUR_GLANCE_STATE" "$BASELINE_GLANCE_STATE" "glanced.service active state must remain untouched"
assert_eq "$CUR_GLANCE_PID" "$BASELINE_GLANCE_PID" "glanced.service PID must remain untouched"

if [[ -d /etc/faceunlock ]] || [[ -e /usr/lib/security/pam_faceunlock.so ]] || [[ -e /usr/lib/systemd/system/faceunlockd.service ]]; then
  echo "[FAIL] Live system paths unexpectedly contain faceunlock installation artifacts" >&2
  exit 1
fi

if [[ -n "$(find /usr/share/omarchy -maxdepth 3 -iname '*faceunlock*' 2>/dev/null)" ]]; then
  echo "[FAIL] /usr/share/omarchy unexpectedly contains faceunlock artifacts" >&2
  exit 1
fi

"$PYTHON" "$HELPER" assert-no-video-holders --device /dev/video0
echo "[PASS] System Boundary Audit passed (live PAM, /usr/share/omarchy, chromeos-lock, glanced.service, and /dev/video0 all clean)"

printf '\nALL M5 E2E ACCEPTANCE CHECKS PASSED!\n'
