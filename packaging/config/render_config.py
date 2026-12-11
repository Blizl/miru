#!/usr/bin/env python3
"""Render /etc/faceunlock/config.toml from benchmarks/selection.json (or template)."""

from __future__ import annotations

import argparse
import json
import pathlib
import sys


def toml_str(val: str) -> str:
    escaped = val.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def resolve_model_filename(name_or_path: str, default_name: str) -> str:
    if not name_or_path:
        return default_name
    p = pathlib.Path(name_or_path).name
    if not p.endswith(".onnx"):
        p = f"{p}.onnx"
    return p


def detect_usb_camera_pin(device: str = "/dev/video0") -> tuple[str | None, str | None, str | None]:
    """Auto-detects physical USB vendor_id, product_id, and serial from sysfs."""
    dev_name = pathlib.Path(device).name
    sys_dev = pathlib.Path("/sys/class/video4linux") / dev_name / "device"
    if not sys_dev.exists():
        return (None, None, None)
    cur = sys_dev.resolve()
    for _ in range(8):
        vid_p = cur / "idVendor"
        pid_p = cur / "idProduct"
        if vid_p.is_file() and pid_p.is_file():
            vid = vid_p.read_text(encoding="utf-8", errors="ignore").strip().lower()
            pid = pid_p.read_text(encoding="utf-8", errors="ignore").strip().lower()
            ser_p = cur / "serial"
            ser = ser_p.read_text(encoding="utf-8", errors="ignore").strip() if ser_p.is_file() else None
            return (vid or None, pid or None, ser or None)
        if cur.parent == cur:
            break
        cur = cur.parent
    return (None, None, None)


def render_from_selection(selection: dict | None, models_dir: str) -> str:
    sel = selection or {}
    det = sel.get("detector", {}) if isinstance(sel.get("detector"), dict) else {}
    rec = sel.get("recognizer", {}) if isinstance(sel.get("recognizer"), dict) else {}
    att = sel.get("attention", {}) if isinstance(sel.get("attention"), dict) else {}
    pad = sel.get("pad", {}) if isinstance(sel.get("pad"), dict) else {}
    ep = sel.get("execution_provider", {}) if isinstance(sel.get("execution_provider"), dict) else {}
    flash = sel.get("active_flash", {}) if isinstance(sel.get("active_flash"), dict) else {}

    det_name = resolve_model_filename(str(det.get("model", "")), "scrfd_2.5g_bnkps.onnx")
    det_sha = str(det.get("sha256", ""))
    raw_det_input_size = det.get("input_size")
    if isinstance(raw_det_input_size, (list, tuple)) and len(raw_det_input_size) == 2:
        det_input_size = [int(raw_det_input_size[0]), int(raw_det_input_size[1])]
    else:
        det_input_size = [480, 480]
    rec_name = resolve_model_filename(str(rec.get("model", "")), "backbone.onnx")
    rec_sha = str(rec.get("sha256", ""))
    match_strategy = str(rec.get("match_strategy", "centroid") or "centroid")
    cosine_threshold = float(rec.get("cosine_threshold", 0.50) or 0.50)
    rec_channel_order = str(rec.get("channel_order", "RGB") or "RGB")
    rec_norm = str(rec.get("norm", "arcface") or "arcface")

    att_name = resolve_model_filename(str(att.get("model", "")), "ocec_m.onnx")
    att_sha = str(att.get("sha256", "") or "")
    require_attention = bool(att.get("require_attention_default", True)) if att_sha else False
    eye_open_threshold = float(att.get("eye_open_threshold", 0.50))
    max_yaw_ratio = float(att.get("max_yaw_ratio", 0.30))
    min_pitch_ratio = float(att.get("min_pitch_ratio", 0.22))
    max_pitch_ratio = float(att.get("max_pitch_ratio", 0.78))
    max_roll_deg = float(att.get("max_roll_deg", 25.0))
    att_intra_threads = int(att.get("intra_threads", 2) or 2)

    pad_threshold = float(pad.get("threshold", 0.50) or 0.50)
    pad_score_space = pad.get("score_space")
    pad_models = pad.get("models", [])
    if not isinstance(pad_models, list):
        pad_models = []

    backend = str(ep.get("backend", "onnxruntime") or "onnxruntime")
    device = str(ep.get("device", "CPU") or "CPU")
    allow_spinning = ep.get("allow_spinning")
    ort_dylib_sha256 = ep.get("ort_dylib_sha256")
    parallel_branches = ep.get("parallel_branches", {})
    if not isinstance(parallel_branches, dict):
        parallel_branches = {}

    flash_enabled = flash.get("enabled_default", True)
    flash_mode = "auto" if flash_enabled else "off"
    flash_step_ms = int(flash.get("step_ms", 100) or 100)
    flash_min_corr = float(flash.get("min_correlation", 0.55) or 0.55)
    flash_min_asym = float(flash.get("min_shading_asymmetry", 0.08) or 0.08)

    vid, pid, serial = detect_usb_camera_pin("/dev/video0")
    cam_lines = [
        "[camera]",
        'device = "/dev/video0"',
    ]
    if vid:
        cam_lines.append(f"vendor_id = {toml_str(vid)}")
    if pid:
        cam_lines.append(f"product_id = {toml_str(pid)}")
    if serial:
        cam_lines.append(f"serial = {toml_str(serial)}")
    cam_lines.extend([
        "width = 640",
        "height = 480",
        "fps = 30",
        "reject_v4l2loopback = true",
    ])

    lines = [
        "[paths]",
        'socket_dir = "/run/miru"',
        'templates_dir = "/var/lib/miru/templates"',
        'master_key_path = "/etc/miru/master.key"',
        f"models_dir = {toml_str(models_dir)}",
        "",
        *cam_lines,
        "",
        "[prewarm]",
        "enabled = true",
        "ttl_ms = 4500",
        "unlock_grace_ms = 500",
        "",
        "[recognition]",
        f"model_path = {toml_str(f'{models_dir}/{rec_name}')}",
        f"model_sha256 = {toml_str(rec_sha)}",
        f"detector_path = {toml_str(f'{models_dir}/{det_name}')}",
        f"detector_sha256 = {toml_str(det_sha)}",
        f"detector_input_size = [{det_input_size[0]}, {det_input_size[1]}]",
        f"channel_order = {toml_str(rec_channel_order)}",
        f"norm = {toml_str(rec_norm)}",
        f"match_strategy = {toml_str(match_strategy)}",
        f"cosine_threshold = {cosine_threshold:.6f}",
        "min_consecutive_frames = 2",
        "scan_timeout_ms = 5000",
        "no_face_timeout_ms = 2500",
        f"require_attention = {'true' if require_attention else 'false'}",
        "",
        "[attention]",
        *(
            [
                f"model_path = {toml_str(f'{models_dir}/{att_name}')}",
                f"model_sha256 = {toml_str(att_sha)}",
            ]
            if att_sha
            else []
        ),
        f"eye_open_threshold = {eye_open_threshold:.2f}",
        f"max_yaw_ratio = {max_yaw_ratio:.2f}",
        f"min_pitch_ratio = {min_pitch_ratio:.2f}",
        f"max_pitch_ratio = {max_pitch_ratio:.2f}",
        f"max_roll_deg = {max_roll_deg:.1f}",
        "",
        "[pad]",
        f"threshold = {pad_threshold:.6f}",
    ]
    if pad_score_space:
        lines.append(f"score_space = {toml_str(str(pad_score_space))}")

    if not pad_models:
        lines.append("models = []")
    else:
        lines.append("")
        for m in pad_models:
            if not isinstance(m, dict):
                continue
            m_name = resolve_model_filename(str(m.get("name", "")), "pad.onnx")
            m_scale = float(m.get("scale", 2.7))
            m_weight = float(m.get("weight", 1.0))
            m_sha = str(m.get("sha256", ""))
            lines.extend([
                "[[pad.models]]",
                f"name = {toml_str(m_name)}",
                f"path = {toml_str(f'{models_dir}/{m_name}')}",
                f"scale = {m_scale:.3f}",
                f"weight = {m_weight:.4f}",
                f"sha256 = {toml_str(m_sha)}",
            ])
            m_input_size = m.get("input_size")
            if isinstance(m_input_size, (list, tuple)) and m_input_size:
                dims = ", ".join(str(int(d)) for d in m_input_size)
                lines.append(f"input_size = [{dims}]")
            if m.get("channel_order"):
                lines.append(f"channel_order = {toml_str(str(m['channel_order']))}")
            if m.get("norm"):
                lines.append(f"norm = {toml_str(str(m['norm']))}")
            if m.get("live_index") is not None:
                lines.append(f"live_index = {int(m['live_index'])}")
            if m.get("intra_threads") is not None:
                lines.append(f"intra_threads = {int(m['intra_threads'])}")

    lines.extend([
        "",
        "[flash]",
        f"mode = {toml_str(flash_mode)}",
        f"step_ms = {flash_step_ms}",
        "opacity = 0.48",
        "ready_wait_ms = 300",
        "exposure_settle_ms = 20",
        "exposure_tail_ms = 50",
        f"min_correlation = {flash_min_corr:.4f}",
        f"min_shading_asymmetry = {flash_min_asym:.4f}",
        "",
        "[security]",
        "max_failures = 5",
        "lockout_seconds = 300",
        'allowed_user_services = ["omarchy-lock-password", "hyprlock", "swaylock", "gdm-password", "cinnamon-screensaver", "cosmic-greeter", "gnome-screensaver", "lightdm", "sddm", "kde", "login"]',
        'allowed_root_services = ["sudo", "su", "login", "polkit-1", "password-auth", "system-auth", "omarchy-lock-password", "hyprlock", "swaylock", "gdm-password", "cinnamon-screensaver", "cosmic-greeter", "gnome-screensaver", "lightdm", "sddm", "kde", "miru-test", "faceunlock-test"]',
        f"execution_provider = {toml_str(backend)}",
        f"device = {toml_str(device)}",
    ])
    if allow_spinning is not None:
        lines.append(f"allow_spinning = {'true' if bool(allow_spinning) else 'false'}")
    if ort_dylib_sha256:
        lines.append(f"ort_dylib_sha256 = {toml_str(str(ort_dylib_sha256))}")
    for key in ("detector_intra_threads", "recognizer_intra_threads", "pad_intra_threads", "attention_intra_threads"):
        val = parallel_branches.get(key, ep.get(key))
        if val is None and key == "attention_intra_threads":
            val = att_intra_threads
        if val is not None:
            lines.append(f"{key} = {int(val)}")
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description="Render FaceUnlock config.toml")
    ap.add_argument("--selection", default="", help="Path to benchmarks/selection.json")
    ap.add_argument("--template", default="", help="Fallback config.toml.template path")
    ap.add_argument("--models-dir", default="/var/lib/faceunlock/models")
    ap.add_argument("--output", required=True, help="Output config.toml path")
    args = ap.parse_args()

    out_path = pathlib.Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    sel_path = pathlib.Path(args.selection) if args.selection else None
    if sel_path and sel_path.is_file():
        data = json.loads(sel_path.read_text(encoding="utf-8"))
        rendered = render_from_selection(data, args.models_dir)
        out_path.write_text(rendered, encoding="utf-8")
        return 0

    if args.template and pathlib.Path(args.template).is_file():
        out_path.write_text(
            pathlib.Path(args.template).read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        return 0

    out_path.write_text(render_from_selection(None, args.models_dir), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
