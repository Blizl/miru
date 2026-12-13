%global debug_package %{nil}
%global __strip /bin/true
%global __provides_exclude_from ^/usr/lib/miru/.*
%global __requires_exclude ^libonnxruntime.*

%bcond_without enroll

%{!?_miru_srcdir:%global _miru_srcdir %{_builddir}}
%{!?_miru_bindir:%global _miru_bindir %{_miru_srcdir}/target/release}
%{!?_miru_ortdir:%global _miru_ortdir %{_miru_srcdir}/.cache/ort}
%{!?_miru_selinuxdir:%global _miru_selinuxdir %{_miru_srcdir}/packaging/selinux}
%{!?_miru_enrolldir:%global _miru_enrolldir %{_miru_srcdir}/onboarding/build}

Name:           miru
Version:        0.1.3
Release:        1
Summary:        Offline RGB face unlock for Linux with 5-model Apache-2.0 anti-spoofing, eyes-open attention gate, and TPM 2.0 sealing
License:        MIT
URL:            https://github.com/Blizl/miru
ExclusiveArch:  x86_64 aarch64

Requires:       pam-libs
Requires:       turbojpeg
Requires:       python3
Requires:       curl
Requires:       authselect
Requires:       policycoreutils
Requires:       libselinux-utils
Requires:       tpm2-tss

%description
Miru provides local root-isolated biometric face unlock for Linux lock screens
and PAM services with a 5-model Apache-2.0 anti-spoofing ensemble (<7% spoof
rate across photos, masks, and video replays), eyes-open attention gate,
TPM 2.0 master-key sealing, SELinux policy module, and ChaCha20-Poly1305 encrypted
per-user templates.
Experimental support for Snapdragon / aarch64 Linux laptops and tablets.

%if %{with enroll}
%package enroll
Summary:        Qt Quick face enrollment GUI for Miru
Requires:       %{name} = %{version}-%{release}
Requires:       qt6-qtdeclarative

%description enroll
Graphical onboarding application for Miru face unlock using Qt 6 / Qt Quick
with live camera preview and multi-angle enrollment guidance.
%endif

%prep
# Sources and binaries are staged directly from _miru_* build directories.

%build
# Rust, Qt6, and SELinux artifacts are compiled prior to rpmbuild -bb.

%install
rm -rf %{buildroot}

# Binaries
install -Dm0755 %{_miru_bindir}/mirud %{buildroot}/usr/bin/mirud
install -Dm0755 %{_miru_bindir}/miru %{buildroot}/usr/bin/miru
%if %{with enroll}
install -Dm0755 %{_miru_enrolldir}/miru-enroll %{buildroot}/usr/bin/miru-enroll
%endif

# PAM module
install -Dm0755 %{_miru_bindir}/libpam_miru.so %{buildroot}/usr/lib64/security/pam_miru.so

# Unstripped pinned ONNX Runtime libraries
install -d -m0755 %{buildroot}/usr/lib/miru
install -Dm0755 %{_miru_ortdir}/libonnxruntime.so.1.32.0 %{buildroot}/usr/lib/miru/libonnxruntime.so.1.32.0
if [ -f %{_miru_ortdir}/libonnxruntime_providers_shared.so ]; then
  install -Dm0755 %{_miru_ortdir}/libonnxruntime_providers_shared.so %{buildroot}/usr/lib/miru/libonnxruntime_providers_shared.so
fi
ln -sf libonnxruntime.so.1.32.0 %{buildroot}/usr/lib/miru/libonnxruntime.so

# SELinux policy module
install -Dm0644 %{_miru_selinuxdir}/miru.pp %{buildroot}/usr/share/selinux/packages/miru.pp

# Systemd unit & sleep prewarm hook
install -Dm0644 %{_miru_srcdir}/packaging/systemd/mirud.service %{buildroot}/usr/lib/systemd/system/mirud.service
install -Dm0755 %{_miru_srcdir}/packaging/systemd/miru-resume.sh %{buildroot}/usr/lib/systemd/system-sleep/miru-prewarm

# Shared templates, scripts, lock-screen integration, and scan indicator
install -Dm0644 %{_miru_srcdir}/benchmarks/selection.json %{buildroot}/usr/share/miru/selection.json
install -Dm0644 %{_miru_srcdir}/packaging/config/config.toml.template %{buildroot}/usr/share/miru/config.toml.template
install -Dm0755 %{_miru_srcdir}/packaging/config/render_config.py %{buildroot}/usr/share/miru/render_config.py
install -Dm0755 %{_miru_srcdir}/packaging/fetch-models.sh %{buildroot}/usr/share/miru/fetch-models.sh
install -Dm0755 %{_miru_srcdir}/packaging/switch-engine.sh %{buildroot}/usr/share/miru/switch-engine.sh
install -Dm0644 %{_miru_srcdir}/packaging/hypr/miru-lid.conf %{buildroot}/usr/share/miru/miru-lid.conf
install -Dm0644 %{_miru_srcdir}/packaging/pam/omarchy-lock-password %{buildroot}/usr/share/miru/pam/omarchy-lock-password

for fname in FaceUnlockModel.js LockView.qml Service.qml; do
  install -Dm0644 "%{_miru_srcdir}/packaging/chromeos-lock/${fname}" "%{buildroot}/usr/share/miru/chromeos-lock/${fname}"
done

install -Dm0644 %{_miru_srcdir}/packaging/indicator/miru-indicator.qml %{buildroot}/usr/share/miru/indicator/miru-indicator.qml
install -Dm0755 %{_miru_srcdir}/packaging/indicator/miru-indicator %{buildroot}/usr/share/miru/indicator/miru-indicator
ln -sf /usr/share/miru/indicator/miru-indicator %{buildroot}/usr/bin/miru-indicator

# Licenses in build dir for %%license macro
cp -f %{_miru_srcdir}/LICENSE LICENSE
cp -f %{_miru_srcdir}/THIRD_PARTY_NOTICES.md THIRD_PARTY_NOTICES.md

%post
# 1. Load SELinux policy module
if command -v semodule >/dev/null 2>&1; then
  semodule -i /usr/share/selinux/packages/miru.pp >/dev/null 2>&1 || :
fi

# 2. Ensure state/config/runtime directories & master key (TPM 2.0 when /dev/tpmrm0 exists, plaintext fallback otherwise)
install -d -m 0755 /etc/miru
install -d -m 0700 /etc/miru/backup
install -d -m 0755 /var/lib/miru /var/lib/miru/models /var/lib/miru/prefs
install -d -m 0700 /var/lib/miru/templates
install -d -m 0755 /run/miru

if [ ! -e /etc/miru/master.key ] && [ ! -e /var/lib/miru/master.key.tpm2 ]; then
  if [ -f /etc/faceunlock/master.key ]; then
    install -D -m 0400 /etc/faceunlock/master.key /etc/miru/master.key
    chown root:root /etc/miru/master.key
  elif [ ! -e /dev/tpmrm0 ]; then
    tmp_key="$(mktemp /etc/miru/master.key.tmp.XXXXXX)"
    dd if=/dev/urandom of="$tmp_key" bs=32 count=1 status=none
    chmod 0400 "$tmp_key"
    chown root:root "$tmp_key"
    mv -n "$tmp_key" /etc/miru/master.key
    rm -f "$tmp_key"
  fi
fi

# 3. Render or migrate /etc/miru/config.toml
if [ ! -f /etc/miru/config.toml ]; then
  python3 /usr/share/miru/render_config.py \
    --selection /usr/share/miru/selection.json \
    --template /usr/share/miru/config.toml.template \
    --models-dir /var/lib/miru/models \
    --output /etc/miru/config.toml
  chmod 0644 /etc/miru/config.toml
else
  python3 - /etc/miru/config.toml /usr/share/miru/selection.json <<'PY'
import json, os, pathlib, re, sys, tempfile, tomllib
cfg_path = pathlib.Path(sys.argv[1])
sel_path = pathlib.Path(sys.argv[2])
raw = cfg_path.read_text(encoding="utf-8")
cfg = tomllib.loads(raw)
sel = json.loads(sel_path.read_text(encoding="utf-8"))
att = sel.get("attention", {}) if isinstance(sel.get("attention"), dict) else {}
att_model = str(att.get("model", "ocec_m") or "ocec_m")
if not att_model.endswith(".onnx"):
    att_model += ".onnx"
att_sha = str(att.get("sha256", "") or "")
req_att_default = bool(att.get("require_attention_default", True)) if att_sha else False
eye_thr = float(att.get("eye_open_threshold", 0.50))
max_yaw = float(att.get("max_yaw_ratio", 0.30))
min_pitch = float(att.get("min_pitch_ratio", 0.22))
max_pitch = float(att.get("max_pitch_ratio", 0.78))
max_roll = float(att.get("max_roll_deg", 25.0))
att_threads = int(att.get("intra_threads", 2) or 2)
models_dir = str(cfg.get("paths", {}).get("models_dir", "/var/lib/miru/models") or "/var/lib/miru/models")
need_req_att = "require_attention" not in cfg.get("recognition", {})
need_att_sec = "attention" not in cfg
need_att_threads = "attention_intra_threads" not in cfg.get("security", {})
if not (need_req_att or need_att_sec or need_att_threads):
    sys.exit(0)
lines = raw.splitlines()
header_re = re.compile(r"^\s*(\[\[?)([^\[\]]+?)(\]\]?)\s*(?:#.*)?$")
def parse_header(line):
    m = header_re.match(line)
    if not m or len(m.group(1)) != len(m.group(3)):
        return None
    return (len(m.group(1)) == 2, m.group(2).strip())
def insert_into_section(doc_lines, section_name, new_kv_lines):
    in_sec = False
    insert_idx = None
    for idx, line in enumerate(doc_lines):
        parsed_hdr = parse_header(line)
        if parsed_hdr is not None:
            is_array, hdr = parsed_hdr
            if in_sec:
                insert_idx = idx
                break
            if not is_array and hdr == section_name:
                in_sec = True
    if not in_sec:
        out = list(doc_lines)
        if out and out[-1].strip():
            out.append("")
        out.append(f"[{section_name}]")
        out.extend(new_kv_lines)
        return out
    if insert_idx is None:
        insert_idx = len(doc_lines)
    while insert_idx > 0 and not doc_lines[insert_idx - 1].strip():
        insert_idx -= 1
    return doc_lines[:insert_idx] + new_kv_lines + doc_lines[insert_idx:]
if need_req_att:
    lines = insert_into_section(lines, "recognition", [f"require_attention = {'true' if req_att_default else 'false'}"])
if need_att_threads:
    lines = insert_into_section(lines, "security", [f"attention_intra_threads = {att_threads}"])
if need_att_sec:
    att_block = [
        "[attention]",
        f'model_path = "{models_dir}/{att_model}"',
        f'model_sha256 = "{att_sha}"',
        f"eye_open_threshold = {eye_thr:.2f}",
        f"max_yaw_ratio = {max_yaw:.2f}",
        f"min_pitch_ratio = {min_pitch:.2f}",
        f"max_pitch_ratio = {max_pitch:.2f}",
        f"max_roll_deg = {max_roll:.1f}",
    ]
    pad_idx = None
    for idx, line in enumerate(lines):
        parsed_hdr = parse_header(line)
        if parsed_hdr is not None:
            is_array, hdr = parsed_hdr
            if (not is_array and hdr == "pad") or (is_array and hdr == "pad.models"):
                pad_idx = idx
                break
    if pad_idx is not None:
        lines = lines[:pad_idx] + att_block + [""] + lines[pad_idx:]
    else:
        if lines and lines[-1].strip():
            lines.append("")
        lines.extend(att_block)
updated = "\n".join(lines) + "\n"
tomllib.loads(updated)
fd, tmp_name = tempfile.mkstemp(prefix=".config.toml.miru.", dir=str(cfg_path.parent))
try:
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(updated)
        f.flush()
        os.fsync(f.fileno())
    os.chmod(tmp_name, 0o644)
    os.replace(tmp_name, cfg_path)
except Exception:
    try:
        os.unlink(tmp_name)
    except OSError:
        pass
    raise
PY
fi

# 3b. Migrate existing plaintext master.key into TPM 2.0 when /dev/tpmrm0 is accessible
if [ -f /etc/miru/master.key ] && [ -e /dev/tpmrm0 ] && [ -x /usr/bin/miru ]; then
  if ! /usr/bin/miru --config /etc/miru/config.toml migrate-tpm-key >/dev/null 2>&1; then
    echo "[miru][WARN] TPM 2.0 key migration skipped or failed; preserving /etc/miru/master.key." >&2
  fi
fi

# 4. Restore SELinux file contexts
if command -v restorecon >/dev/null 2>&1; then
  restorecon -R /usr/bin/mirud /usr/bin/miru /usr/lib64/security/pam_miru.so /usr/lib/miru /etc/miru /var/lib/miru /run/miru >/dev/null 2>&1 || :
fi

# 5. Reload systemd
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload >/dev/null 2>&1 || :
  if [ "$1" -ge 2 ] && systemctl is-active --quiet mirud.service 2>/dev/null; then
    systemctl try-restart mirud.service >/dev/null 2>&1 || :
  fi
fi

%preun
if [ "$1" -eq 0 ]; then
  if [ -d /run/systemd/system ]; then
    systemctl disable --now mirud.service >/dev/null 2>&1 || :
  fi
  if [ -x /usr/bin/miru ]; then
    /usr/bin/miru unwire-pam >/dev/null 2>&1 || :
  fi
fi

%postun
if [ "$1" -eq 0 ]; then
  if command -v semodule >/dev/null 2>&1; then
    semodule -r miru >/dev/null 2>&1 || :
  fi
  if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
  fi
fi

%files
%license LICENSE THIRD_PARTY_NOTICES.md
/usr/bin/mirud
/usr/bin/miru
/usr/bin/miru-indicator
/usr/lib64/security/pam_miru.so
%dir /usr/lib/miru
/usr/lib/miru/libonnxruntime*.so*
/usr/share/selinux/packages/miru.pp
/usr/lib/systemd/system/mirud.service
/usr/lib/systemd/system-sleep/miru-prewarm
%dir /usr/share/miru
/usr/share/miru/*

%if %{with enroll}
%files enroll
%license LICENSE
/usr/bin/miru-enroll
%endif
