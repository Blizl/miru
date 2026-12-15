#!/usr/bin/env python3
"""Render Miru TOML config for the NixOS module from selection.json and MIRU_NIX_OPTS."""

import json
import os
import pathlib
import sys


def toml_str(val: str) -> str:
    return '"' + val.replace("\\", "\\\\").replace('"', '\\"') + '"'


def model_file(name: str, default_name: str) -> str:
    if not name:
        return default_name
    p = pathlib.Path(name).name
    return p if p.endswith(".onnx") else f"{p}.onnx"


def main() -> None:
    sel = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
    ort_sha = sys.argv[2].strip().lower()
    out_path = pathlib.Path(sys.argv[3])
    opts = json.loads(os.environ["MIRU_NIX_OPTS"])

    det = sel.get("detector", {}) if isinstance(sel.get("detector"), dict) else {}
    rec = sel.get("recognizer", {}) if isinstance(sel.get("recognizer"), dict) else {}
    att = sel.get("attention", {}) if isinstance(sel.get("attention"), dict) else {}
    pad = sel.get("pad", {}) if isinstance(sel.get("pad"), dict) else {}
    ep = sel.get("execution_provider", {}) if isinstance(sel.get("execution_provider"), dict) else {}
    flash = sel.get("active_flash", {}) if isinstance(sel.get("active_flash"), dict) else {}

    models_dir = str(opts["modelsDir"])
    det_name = model_file(str(det.get("model", "")), "scrfd_2.5g_bnkps.onnx")
    det_sha = str(det.get("sha256", ""))
    det_size = det.get("input_size", [480, 480])
    rec_name = model_file(str(rec.get("model", "")), "w600k_r50.onnx")
    rec_sha = str(rec.get("sha256", ""))
    att_name = model_file(str(att.get("model", "")), "ocec_m.onnx")
    att_sha = str(att.get("sha256", ""))

    lines = [
        "[paths]",
        'socket_dir = "/run/miru"',
        'templates_dir = "/var/lib/miru/templates"',
        'master_key_path = "/etc/miru/master.key"',
        f"models_dir = {toml_str(models_dir)}",
        "",
        "[camera]",
        f"device = {toml_str(str(opts['device']))}",
    ]
    if opts.get("backend"):
        lines.append(f"backend = {toml_str(str(opts['backend']))}")
    if opts.get("pinMode"):
        lines.append(f"pin_mode = {toml_str(str(opts['pinMode']))}")
    if opts.get("driver"):
        lines.append(f"driver = {toml_str(str(opts['driver']))}")
    if opts.get("sysfsPath"):
        lines.append(f"sysfs_path = {toml_str(str(opts['sysfsPath']))}")
    if opts.get("libcameraId"):
        lines.append(f"libcamera_id = {toml_str(str(opts['libcameraId']))}")
    if opts.get("vendorId"):
        lines.append(f"vendor_id = {toml_str(str(opts['vendorId']))}")
    if opts.get("productId"):
        lines.append(f"product_id = {toml_str(str(opts['productId']))}")
    if opts.get("serial"):
        lines.append(f"serial = {toml_str(str(opts['serial']))}")
    lines.extend([
        f"modality = {toml_str(str(opts.get('modality') or 'auto'))}",
        f"width = {int(opts['width'])}",
        f"height = {int(opts['height'])}",
        f"fps = {int(opts['fps'])}",
        f"reject_v4l2loopback = {'true' if opts['rejectV4l2loopback'] else 'false'}",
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
        f"detector_input_size = [{int(det_size[0])}, {int(det_size[1])}]",
        f"channel_order = {toml_str(str(rec.get('channel_order', 'RGB') or 'RGB'))}",
        f"norm = {toml_str(str(rec.get('norm', 'arcface') or 'arcface'))}",
        f"match_strategy = {toml_str(str(rec.get('match_strategy', 'centroid') or 'centroid'))}",
        f"cosine_threshold = {float(rec.get('cosine_threshold', 0.45)):.6f}",
        *(
            [f"ir_cosine_threshold = {float(rec['ir_cosine_threshold']):.6f}"]
            if rec.get("ir_cosine_threshold") is not None
            else []
        ),
        "min_consecutive_frames = 2",
        "scan_timeout_ms = 5000",
        "no_face_timeout_ms = 2500",
        f"require_attention = {'true' if opts['requireAttention'] else 'false'}",
        "",
        "[attention]",
    ])
    if att_sha:
        lines.extend([
            f"model_path = {toml_str(f'{models_dir}/{att_name}')}",
            f"model_sha256 = {toml_str(att_sha)}",
        ])
    lines.extend([
        f"eye_open_threshold = {float(att.get('eye_open_threshold', 0.50)):.2f}",
        f"max_yaw_ratio = {float(att.get('max_yaw_ratio', 0.30)):.2f}",
        f"min_pitch_ratio = {float(att.get('min_pitch_ratio', 0.22)):.2f}",
        f"max_pitch_ratio = {float(att.get('max_pitch_ratio', 0.78)):.2f}",
        f"max_roll_deg = {float(att.get('max_roll_deg', 25.0)):.1f}",
        "",
        "[pad]",
        f"threshold = {float(pad.get('threshold', 2.09)):.6f}",
    ])
    if pad.get("ir_threshold") is not None:
        lines.append(f"ir_threshold = {float(pad['ir_threshold']):.6f}")
    if pad.get("score_space"):
        lines.append(f"score_space = {toml_str(str(pad['score_space']))}")
    pad_models = pad.get("models", [])
    if not pad_models:
        lines.append("models = []")
    else:
        lines.append("")
        for m in pad_models:
            m_name = model_file(str(m.get("name", "")), "pad.onnx")
            lines.extend([
                "[[pad.models]]",
                f"name = {toml_str(m_name)}",
                f"path = {toml_str(f'{models_dir}/{m_name}')}",
                f"scale = {float(m.get('scale', 2.7)):.3f}",
                f"weight = {float(m.get('weight', 1.0)):.4f}",
                f"sha256 = {toml_str(str(m.get('sha256', '')))}",
            ])
            if isinstance(m.get("input_size"), list):
                dims = ", ".join(str(int(d)) for d in m["input_size"])
                lines.append(f"input_size = [{dims}]")
            if m.get("channel_order"):
                lines.append(f"channel_order = {toml_str(str(m['channel_order']))}")
            if m.get("norm"):
                lines.append(f"norm = {toml_str(str(m['norm']))}")
            if m.get("live_index") is not None:
                lines.append(f"live_index = {int(m['live_index'])}")
            if m.get("intra_threads") is not None:
                lines.append(f"intra_threads = {int(m['intra_threads'])}")
            lines.append(f"modality = {toml_str(str(m.get('modality', 'rgb')))}")

    parallel = ep.get("parallel_branches", {}) if isinstance(ep.get("parallel_branches"), dict) else {}
    lines.extend([
        "",
        "[flash]",
        f"mode = {toml_str(str(opts['flashMode']))}",
        f"step_ms = {int(flash.get('step_ms', 100) or 100)}",
        "opacity = 0.48",
        "ready_wait_ms = 300",
        "exposure_settle_ms = 20",
        "exposure_tail_ms = 50",
        f"min_correlation = {float(flash.get('min_correlation', 0.55)):.4f}",
        f"min_shading_asymmetry = {float(flash.get('min_shading_asymmetry', 0.08)):.4f}",
        "",
        "[security]",
        "max_failures = 5",
        "lockout_seconds = 300",
        'allowed_user_services = ["omarchy-lock-password", "omarchy-lock-fingerprint", "hyprlock", "swaylock", "cosmic-greeter", "cinnamon-screensaver", "gdm-password", "gnome-screensaver", "lightdm", "sddm", "kde", "login"]',
        'allowed_root_services = ["sudo", "su", "login", "polkit-1", "password-auth", "system-auth", "omarchy-lock-password", "omarchy-lock-fingerprint", "hyprlock", "swaylock", "cosmic-greeter", "cinnamon-screensaver", "gdm-password", "gnome-screensaver", "lightdm", "sddm", "kde", "miru-test", "faceunlock-test"]',
        f"execution_provider = {toml_str(str(ep.get('backend', 'onnxruntime')))}",
        f"device = {toml_str(str(ep.get('device', 'CPU')))}",
        f"allow_spinning = {'true' if bool(ep.get('allow_spinning', False)) else 'false'}",
        f"ort_dylib_path = {toml_str(str(opts['ortDylibPath']))}",
        f"ort_dylib_sha256 = {toml_str(ort_sha)}",
        f"detector_intra_threads = {int(parallel.get('detector_intra_threads', 8))}",
        f"recognizer_intra_threads = {int(parallel.get('recognizer_intra_threads', 8))}",
        f"pad_intra_threads = {int(parallel.get('pad_intra_threads', 4))}",
        f"attention_intra_threads = {int(att.get('intra_threads', 2))}",
        "",
    ])
    out_path.write_text("\n".join(lines), encoding="utf-8")


if __name__ == "__main__":
    main()
