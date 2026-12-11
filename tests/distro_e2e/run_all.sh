#!/usr/bin/env bash
# Reproducible strictly-serial per-distro E2E runner for Miru.
# Executes each target distribution 1-by-1, enforcing >= 10 GiB free /
# before every distro, full podman/temp pruning after every distro,
# host integrity verification, and combined SUMMARY.md generation.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/lib/common.sh"

ALL_DISTROS=(
  debian12
  ubuntu2404
  mint22
  popos2404
  cachyos
  fedora_vm
  nixos
)

ONLY_LIST=()
KEEP_GOING=0

usage() {
  cat <<'EOF'
Usage: run_all.sh [OPTIONS]

Runs real-environment per-distro E2E verification strictly 1-by-1 serially.

Options:
  --only <distro>   Run only the specified distro (repeatable or comma-separated)
  --keep-going      Continue running remaining distros if one fails
  --list            Print supported distros and exit
  -h, --help        Show this help

Supported distros:
  debian12, ubuntu2404, mint22, popos2404, cachyos, fedora_vm, nixos
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --only)
      [[ $# -ge 2 ]] || { e2e_err "--only requires a distro name"; exit 2; }
      IFS=',' read -ra _parts <<<"$2"
      for _p in "${_parts[@]}"; do
        [[ -n "$_p" ]] && ONLY_LIST+=("$_p")
      done
      shift 2
      ;;
    --keep-going)
      KEEP_GOING=1
      shift
      ;;
    --list)
      printf '%s\n' "${ALL_DISTROS[@]}"
      exit 0
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      e2e_err "Unknown option: $1"
      usage >&2
      exit 2
      ;;
  esac
done

TARGET_DISTROS=()
if [[ "${#ONLY_LIST[@]}" -gt 0 ]]; then
  for d in "${ONLY_LIST[@]}"; do
    valid=0
    for known in "${ALL_DISTROS[@]}"; do
      if [[ "$d" == "$known" ]]; then
        valid=1
        break
      fi
    done
    if [[ "$valid" -ne 1 ]]; then
      e2e_err "Unknown distro '$d'. Valid values: ${ALL_DISTROS[*]}"
      exit 2
    fi
    TARGET_DISTROS+=("$d")
  done
else
  TARGET_DISTROS=("${ALL_DISTROS[@]}")
fi

generate_summary_md() {
  python3 - "$REPORTS_DIR" "${ALL_DISTROS[@]}" <<'PY'
import datetime, json, pathlib, sys

reports_dir = pathlib.Path(sys.argv[1])
ordered = sys.argv[2:]
summary_path = reports_dir / "SUMMARY.md"

rows = []
for d in ordered:
    jp = reports_dir / f"{d}.json"
    if not jp.is_file():
        rows.append((d, "NOT_RUN", "-", "-", "-", "-", "-", "-"))
        continue
    data = json.loads(jp.read_text(encoding="utf-8"))
    checks = data.get("checks", {})
    passed = sum(1 for v in checks.values() if v == "PASS")
    total = len(checks)
    rows.append((
        d,
        str(data.get("status", "UNKNOWN")),
        str(data.get("pam_service", "-")),
        f"{passed}/{total}",
        str(data.get("systemd_dropin_used", False)),
        str(data.get("host_integrity_ok", False)),
        str(data.get("cleanup_ok", False)),
        str(data.get("post_disk_free", "-")),
    ))

now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
lines = [
    "# Miru Multi-Distro E2E Verification Summary",
    "",
    f"- **Generated (UTC)**: `{now}`",
    "",
    "| Distro | Status | Target PAM | Checks | Drop-in | Host Intact | Pruned | Post-run `/` Free |",
    "| --- | --- | --- | --- | --- | --- | --- | --- |",
]
for r in rows:
    lines.append(f"| `{r[0]}` | `{r[1]}` | `{r[2]}` | `{r[3]}` | `{r[4]}` | `{r[5]}` | `{r[6]}` | `{r[7]}` |")

summary_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
}

on_exit() {
  local rc=$?
  set +e
  generate_summary_md || true
  prune_podman_and_tmp || true
  e2e_log "Summary written to $REPORTS_DIR/SUMMARY.md (final host disk: $(disk_free_human))"
  exit "$rc"
}
trap on_exit EXIT

require_free_disk_gb 10
require_host_prereqs

# Ensure clean podman slate before starting serial runs
prune_podman_and_tmp

FAILED_DISTROS=()
for distro in "${TARGET_DISTROS[@]}"; do
  script="$SCRIPT_DIR/distros/${distro}.sh"
  if [[ ! -f "$script" ]]; then
    e2e_err "Missing distro runner script: $script"
    FAILED_DISTROS+=("$distro")
    [[ "$KEEP_GOING" -eq 1 ]] && continue || exit 1
  fi

  e2e_log "============================================================"
  e2e_log "Starting serial E2E run for: $distro"
  e2e_log "============================================================"
  require_free_disk_gb 10

  if bash "$script"; then
    e2e_log "Completed $distro: PASS"
  else
    e2e_err "Completed $distro: FAIL"
    FAILED_DISTROS+=("$distro")
    if [[ "$KEEP_GOING" -ne 1 ]]; then
      exit 1
    fi
  fi
done

if [[ "${#FAILED_DISTROS[@]}" -gt 0 ]]; then
  e2e_err "One or more distros failed: ${FAILED_DISTROS[*]}"
  exit 1
fi

e2e_log "All requested distro E2E checks PASSED: ${TARGET_DISTROS[*]}"
