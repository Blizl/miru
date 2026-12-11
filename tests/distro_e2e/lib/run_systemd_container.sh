#!/usr/bin/env bash
# Shared host-side runner for systemd container distros:
#   debian12, ubuntu2404, mint22, popos2404, cachyos
#
# Usage (sourced by distros/<name>.sh):
#   run_systemd_container_distro <distro> <pkg_family> <pam_service> <exact_pam_so> <containerfile_path> [extra_pam_services]

run_systemd_container_distro() {
  local distro="$1"
  local pkg_family="$2"
  local pam_service="$3"
  local exact_pam_so="$4"
  local containerfile="$5"
  local extra_pam_services="${6:-}"

  require_free_disk_gb 10
  require_host_prereqs

  local pre_disk
  pre_disk="$(disk_free_human)"

  local work_tmp
  work_tmp="$(mktemp -d "/tmp/miru_e2e_${distro}.XXXXXX")"
  local snap_before="$work_tmp/host_before.json"
  local snap_after="$work_tmp/host_after.json"
  local fixtures_dir="$work_tmp/fixtures"
  local out_dir="$work_tmp/out"
  local details_json="$work_tmp/details.json"
  local log_file="$REPORTS_DIR/${distro}.log"
  local cname="miru-e2e-${distro}-$$"
  local image_tag="localhost/miru-e2e-${distro}:$$"
  mkdir -p "$out_dir"

  local final_status="FAIL"
  local host_ok="false"
  local cleanup_ok="false"

  _distro_cleanup() {
    local rc=$?
    set +e
    e2e_log "Running cleanup & prune for ${distro:-unknown}..."
    if [[ -n "${cname:-}" ]]; then
      podman rm -f "$cname" >/dev/null 2>&1 || true
    fi
    if [[ -n "${image_tag:-}" ]]; then
      podman rmi -f "$image_tag" >/dev/null 2>&1 || true
    fi
    if prune_podman_and_tmp ${work_tmp:+"$work_tmp"}; then
      cleanup_ok="true"
    else
      cleanup_ok="false"
    fi
    return "$rc"
  }
  trap _distro_cleanup EXIT

  snapshot_host_state "$snap_before"
  e2e_log "Generating deterministic synthetic fixtures for ${distro}..."
  python3 "$E2E_DIR/gen_fixtures.py" --out-dir "$fixtures_dir" >"$work_tmp/fixtures.log"

  e2e_log "Building ephemeral systemd test image ${image_tag}..."
  if ! podman build --network=host -t "$image_tag" -f "$containerfile" "$work_tmp" >"$log_file" 2>&1; then
    e2e_err "podman build failed for ${distro}; see $log_file"
    podman rm -f "$cname" >/dev/null 2>&1 || true
    podman rmi -f "$image_tag" >/dev/null 2>&1 || true
    if prune_podman_and_tmp; then
      cleanup_ok="true"
    else
      cleanup_ok="false"
    fi
    snapshot_host_state "$snap_after"
    verify_host_state "$snap_before" "$snap_after" && host_ok="true" || host_ok="false"
    python3 - "$details_json" "$pre_disk" "$(disk_free_human)" "$pam_service" "$host_ok" "$cleanup_ok" "$log_file" <<'PY'
import json, pathlib, sys
tail = pathlib.Path(sys.argv[7]).read_text(encoding="utf-8", errors="replace")[-3000:]
obj = {
    "pre_disk_free": sys.argv[2],
    "post_disk_free": sys.argv[3],
    "pam_service": sys.argv[4],
    "systemd_dropin_used": False,
    "host_integrity_ok": sys.argv[5] == "true",
    "cleanup_ok": sys.argv[6] == "true",
    "checks": {"container_image_build": "FAIL"},
    "notes": "podman build failed before inner tests started.",
    "log_tail": tail,
}
pathlib.Path(sys.argv[1]).write_text(json.dumps(obj, indent=2) + "\n", encoding="utf-8")
PY
    write_distro_report "$distro" "FAIL" "$details_json"
    rm -rf "$work_tmp"
    trap - EXIT
    return 1
  fi

  e2e_log "Booting systemd container ${cname}..."
  podman run -d \
    --name "$cname" \
    --systemd=always \
    --privileged \
    --network=host \
    -v "$REPO_ROOT:/src:ro" \
    -v "$MODELS_HOST_DIR:/mnt/models:ro" \
    -v "$fixtures_dir:/mnt/fixtures:ro" \
    -v "$out_dir:/out:rw" \
    -v "$E2E_LIB_DIR/container_e2e_inner.sh:/mnt/container_e2e_inner.sh:ro" \
    "$image_tag" >/dev/null

  e2e_log "Executing inner E2E suite in ${cname}..."
  local inner_rc=0
  podman exec \
    -e "DISTRO_NAME=$distro" \
    -e "PKG_FAMILY=$pkg_family" \
    -e "TARGET_PAM_SERVICE=$pam_service" \
    -e "EXACT_PAM_SO=$exact_pam_so" \
    -e "EXTRA_PAM_SERVICES=$extra_pam_services" \
    "$cname" \
    bash /mnt/container_e2e_inner.sh >>"$log_file" 2>&1 || inner_rc=$?

  # Save inner_result.json before pruning work_tmp and fail-close validate checks
  local inner_json_ok="false"
  local saved_inner="$work_tmp/saved_inner.json"
  if [[ -f "$out_dir/inner_result.json" ]]; then
    cp -f "$out_dir/inner_result.json" "$saved_inner"
    if python3 - "$saved_inner" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
checks = data.get("checks")
if not isinstance(checks, dict) or len(checks) < 5:
    raise SystemExit(1)
if not all(v == "PASS" for v in checks.values()):
    raise SystemExit(1)
PY
    then
      inner_json_ok="true"
    fi
  else
    printf '{"checks":{"inner_e2e":"FAIL"}}\n' > "$saved_inner"
  fi

  # Prune immediately before computing post_disk_free and host snapshot verification
  podman rm -f "$cname" >/dev/null 2>&1 || true
  podman rmi -f "$image_tag" >/dev/null 2>&1 || true
  if prune_podman_and_tmp; then
    cleanup_ok="true"
  else
    cleanup_ok="false"
  fi

  snapshot_host_state "$snap_after"
  if verify_host_state "$snap_before" "$snap_after"; then
    host_ok="true"
  else
    host_ok="false"
  fi

  local post_disk
  post_disk="$(disk_free_human)"
  if [[ "$inner_rc" -eq 0 && "$host_ok" == "true" && "$cleanup_ok" == "true" && "$inner_json_ok" == "true" ]]; then
    final_status="PASS"
  else
    final_status="FAIL"
  fi

  python3 - "$saved_inner" "$details_json" "$pre_disk" "$post_disk" "$pam_service" "$host_ok" "$cleanup_ok" "$log_file" "$inner_rc" "$inner_json_ok" <<'PY'
import json, pathlib, sys
try:
    inner = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
    if not isinstance(inner, dict):
        inner = {"checks": {"inner_e2e": "FAIL"}}
except Exception:
    inner = {"checks": {"inner_e2e": "FAIL"}}
tail = pathlib.Path(sys.argv[8]).read_text(encoding="utf-8", errors="replace")[-3000:]
rc = int(sys.argv[9])
obj = {
    "pre_disk_free": sys.argv[3],
    "post_disk_free": sys.argv[4],
    "pam_service": inner.get("pam_service", sys.argv[5]),
    "enroll_gui": inner.get("enroll_gui", "unknown"),
    "systemd_dropin_used": inner.get("systemd_dropin_used", False),
    "systemd_dropin_note": inner.get("systemd_dropin_note", ""),
    "extra_pam_services": inner.get("extra_pam_services", []),
    "host_integrity_ok": sys.argv[6] == "true",
    "cleanup_ok": sys.argv[7] == "true",
    "checks": inner.get("checks", {}),
    "notes": f"inner_rc={rc}, inner_json_ok={sys.argv[10]}",
    "log_tail": tail,
}
pathlib.Path(sys.argv[2]).write_text(json.dumps(obj, indent=2) + "\n", encoding="utf-8")
PY

  write_distro_report "$distro" "$final_status" "$details_json"
  rm -rf "$work_tmp"
  trap - EXIT

  if [[ "$final_status" != "PASS" ]]; then
    e2e_err "${distro} E2E FAILED (inner_rc=${inner_rc}, host_ok=${host_ok}, cleanup_ok=${cleanup_ok}, inner_json_ok=${inner_json_ok}). See $REPORTS_DIR/${distro}.md"
    return 1
  fi
  e2e_log "${distro} E2E PASSED! Report: $REPORTS_DIR/${distro}.md"
}
