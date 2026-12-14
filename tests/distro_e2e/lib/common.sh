#!/usr/bin/env bash
# Shared safety gates, cleanup/prune, host integrity snapshot/verify,
# and JSON/Markdown report helpers for tests/distro_e2e/.

if [[ -n "${_MIRU_E2E_COMMON_LOADED:-}" ]]; then
  return 0
fi
_MIRU_E2E_COMMON_LOADED=1

E2E_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
E2E_DIR="$(cd "$E2E_LIB_DIR/.." && pwd)"
REPO_ROOT="$(cd "$E2E_DIR/../.." && pwd)"
REPORTS_DIR="$E2E_DIR/reports"
MODELS_HOST_DIR="$REPO_ROOT/benchmarks/assets/models"
PAM_HARNESS_SRC="$REPO_ROOT/crates/face-pam/c_harness/pam_harness.c"

mkdir -p "$REPORTS_DIR"

e2e_log() {
  printf '[e2e %s] %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$*"
}

e2e_warn() {
  printf '[e2e %s][WARN] %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$*" >&2
}

e2e_err() {
  printf '[e2e %s][ERROR] %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$*" >&2
}

disk_free_bytes() {
  df -PB1 / | awk 'NR==2 {print $4}'
}

disk_free_human() {
  df -h / | awk 'NR==2 {print $4 " free / " $2 " total (" $5 " used)"}'
}

require_free_disk_gb() {
  local min_gb="${1:-10}"
  local min_bytes=$((min_gb * 1024 * 1024 * 1024))
  local avail_bytes
  avail_bytes="$(disk_free_bytes)"
  if [[ -z "$avail_bytes" ]] || (( avail_bytes < min_bytes )); then
    e2e_err "Insufficient free space on /: ${avail_bytes:-0} bytes (< ${min_gb} GiB). Aborting fail-closed."
    return 1
  fi
  e2e_log "Disk gate passed: $(numfmt --to=iec-i --suffix=B "$avail_bytes") free on / (>= ${min_gb} GiB)"
}

require_host_prereqs() {
  local need_models=1
  if [[ "${1:-}" == "--no-models" ]]; then
    need_models=0
  fi
  if ! command -v podman >/dev/null 2>&1; then
    e2e_err "podman is required on the host."
    return 1
  fi
  if [[ ! -f "$PAM_HARNESS_SRC" ]]; then
    e2e_err "Missing pam_harness.c at $PAM_HARNESS_SRC"
    return 1
  fi
  if [[ "$need_models" -eq 1 ]]; then
    local missing=0
    local f
    local req_models=()
    mapfile -t req_models < <(python3 - "$REPO_ROOT/benchmarks/selection.json" <<'PY'
import json, pathlib, sys
sel = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
names = [
    sel["detector"]["model"],
    sel["recognizer"]["model"],
    sel["attention"]["model"],
] + [m["name"] for m in sel["pad"]["models"]]
for n in names:
    print(n if n.endswith(".onnx") else f"{n}.onnx")
PY
)
    for f in "${req_models[@]}"; do
      if [[ ! -f "$MODELS_HOST_DIR/$f" ]]; then
        e2e_err "Missing verified model $MODELS_HOST_DIR/$f"
        missing=1
      fi
    done
    [[ "$missing" -eq 0 ]] || return 1
  fi
}

prune_podman_and_tmp() {
  local path
  e2e_log "Pruning all rootless podman containers, images, volumes, and temp artifacts..."
  if command -v podman >/dev/null 2>&1; then
    podman rm -af >/dev/null 2>&1 || true
    podman rmi -af >/dev/null 2>&1 || true
    podman system prune -af --volumes >/dev/null 2>&1 || true
  fi
  for path in "$@"; do
    if [[ -n "$path" && "$path" != "/" && "$path" != "/home" && "$path" != "/tmp" ]]; then
      rm -rf "$path" 2>/dev/null || true
    fi
  done

  local rc=0
  if command -v podman >/dev/null 2>&1; then
    local rem_c rem_i
    rem_c="$(podman ps -aq 2>/dev/null | wc -l | tr -d ' ')"
    rem_i="$(podman images -q 2>/dev/null | wc -l | tr -d ' ')"
    if [[ "${rem_c:-0}" != "0" || "${rem_i:-0}" != "0" ]]; then
      e2e_warn "Podman still has containers=$rem_c images=$rem_i after prune"
      rc=1
    fi
  fi
  if pgrep -u "$(id -u)" -f 'qemu-system' >/dev/null 2>&1; then
    e2e_warn "Lingering qemu-system process detected for user $(id -un)"
    rc=1
  fi
  if [[ -e /nix/store ]]; then
    e2e_err "Forbidden /nix/store path detected on host!"
    rc=1
  fi
  return "$rc"
}

snapshot_host_state() {
  local out_file="$1"
  python3 - "$out_file" <<'PY'
import hashlib, json, os, pathlib, stat, subprocess, sys

out_path = pathlib.Path(sys.argv[1])

def service_state(name: str) -> str:
    try:
        p = subprocess.run(
            ["systemctl", "is-active", name],
            capture_output=True,
            text=True,
            timeout=5,
        )
        return p.stdout.strip() or f"rc={p.returncode}"
    except Exception as exc:
        return f"err:{exc}"

def snap_tree(root_str: str, skip_git: bool = False) -> list[dict]:
    root = pathlib.Path(root_str)
    if not root.exists():
        return []
    entries = []
    def walk(p: pathlib.Path):
        if skip_git and p.name == ".git":
            return
        try:
            st = os.lstat(p)
        except OSError as exc:
            entries.append({"path": str(p), "error": str(exc)})
            return
        rec = {
            "path": str(p),
            "mode": oct(stat.S_IMODE(st.st_mode)),
            "uid": st.st_uid,
            "gid": st.st_gid,
            "size": st.st_size,
            "mtime_ns": st.st_mtime_ns,
        }
        if stat.S_ISLNK(st.st_mode):
            try:
                rec["symlink"] = os.readlink(p)
            except OSError as exc:
                rec["symlink_err"] = str(exc)
        elif stat.S_ISREG(st.st_mode):
            try:
                h = hashlib.sha256()
                with open(p, "rb") as f:
                    for chunk in iter(lambda: f.read(65536), b""):
                        h.update(chunk)
                rec["sha256"] = h.hexdigest()
            except OSError as exc:
                rec["unreadable"] = exc.strerror or str(exc)
        elif stat.S_ISDIR(st.st_mode):
            rec["dir"] = True
            entries.append(rec)
            try:
                children = sorted(p.iterdir(), key=lambda x: x.name)
            except OSError as exc:
                rec["list_err"] = exc.strerror or str(exc)
                return
            for c in children:
                walk(c)
            return
        entries.append(rec)
    walk(root)
    return entries

protected_dir = os.environ.get("MIRU_E2E_PROTECTED_DIR", "").strip()
protected_git_status = ""
protected_git_head = ""
if protected_dir and pathlib.Path(protected_dir, ".git").exists():
    try:
        p = subprocess.run(
            ["git", "-C", protected_dir, "status", "--porcelain"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        protected_git_status = p.stdout
        p2 = subprocess.run(
            ["git", "-C", protected_dir, "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        protected_git_head = p2.stdout.strip()
    except Exception as exc:
        protected_git_status = f"err:{exc}"

snap = {
    "mirud_service": service_state("mirud.service"),
    "nix_store_exists": pathlib.Path("/nix/store").exists(),
    "etc_miru": snap_tree("/etc/miru"),
    "var_lib_miru": snap_tree("/var/lib/miru"),
    "etc_pam_d": snap_tree("/etc/pam.d"),
    "protected_dir_git_status": protected_git_status,
    "protected_dir_git_head": protected_git_head,
    "protected_dir": snap_tree(protected_dir, skip_git=True) if protected_dir else None,
}
out_path.write_text(json.dumps(snap, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
}

verify_host_state() {
  local before_file="$1"
  local after_file="$2"
  python3 - "$before_file" "$after_file" <<'PY'
import json, sys

before = json.loads(open(sys.argv[1], encoding="utf-8").read())
after = json.loads(open(sys.argv[2], encoding="utf-8").read())

diffs = []
for key in (
    "mirud_service",
    "nix_store_exists",
    "etc_miru",
    "var_lib_miru",
    "etc_pam_d",
    "protected_dir_git_status",
    "protected_dir_git_head",
    "protected_dir",
):
    if before.get(key) != after.get(key):
        diffs.append(key)

if after.get("nix_store_exists"):
    diffs.append("host_nix_store_present")

if diffs:
    print(f"HOST INTEGRITY MISMATCH in: {', '.join(diffs)}", file=sys.stderr)
    sys.exit(1)
print("Host integrity check PASSED (protected paths and mirud.service unchanged; no /nix/store)")
PY
}

write_report_json() {
  local distro="$1"
  local status="$2"
  local details_json="$3"
  local out_json="$REPORTS_DIR/${distro}.json"

  python3 - "$distro" "$status" "$details_json" "$out_json" <<'PY'
import datetime, json, pathlib, sys

distro = sys.argv[1]
status = sys.argv[2]
details_path = pathlib.Path(sys.argv[3])
out_json = pathlib.Path(sys.argv[4])

details = json.loads(details_path.read_text(encoding="utf-8"))
report = {
    "distro": distro,
    "status": status,
    "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    **details,
}
out_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
PY
}

write_report_md() {
  local distro="$1"
  local in_json="$REPORTS_DIR/${distro}.json"
  local out_md="$REPORTS_DIR/${distro}.md"

  python3 - "$in_json" "$out_md" <<'PY'
import json, pathlib, sys

report = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
out_md = pathlib.Path(sys.argv[2])
distro = report["distro"]
status = report["status"]

lines = [
    f"# Miru Distro E2E Report: {distro}",
    "",
    f"- **Status**: `{status}`",
    f"- **Timestamp (UTC)**: `{report.get('timestamp_utc', 'unknown')}`",
    f"- **Pre-run Disk**: `{report.get('pre_disk_free', 'unknown')}`",
    f"- **Post-run Disk**: `{report.get('post_disk_free', 'unknown')}`",
    f"- **Target PAM Service**: `{report.get('pam_service', 'unknown')}`",
    f"- **Systemd Drop-in Used**: `{report.get('systemd_dropin_used', False)}`",
    f"- **Host Integrity Verified**: `{report.get('host_integrity_ok', False)}`",
    f"- **Post-run Cleanup Verified**: `{report.get('cleanup_ok', False)}`",
    "",
    "## Check Matrix",
    "",
    "| Check | Result |",
    "| --- | --- |",
]
checks = report.get("checks", {})
for k, v in checks.items():
    lines.append(f"| `{k}` | `{v}` |")

if report.get("systemd_dropin_note"):
    lines.extend(["", "## Container Systemd Drop-in", "", "```ini", str(report["systemd_dropin_note"]).strip(), "```"])

if report.get("notes"):
    lines.extend(["", "## Notes", "", str(report["notes"])])

if report.get("log_tail"):
    lines.extend(["", "## Log Tail", "", "```text", str(report["log_tail"]).strip(), "```"])

out_md.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
}

write_distro_report() {
  local distro="$1"
  local status="$2"
  local details_json="$3"
  write_report_json "$distro" "$status" "$details_json"
  write_report_md "$distro"
}
