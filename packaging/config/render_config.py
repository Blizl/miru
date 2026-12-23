#!/usr/bin/env python3
"""Render /etc/miru/config.toml from benchmarks/selection.json (or template)."""

from __future__ import annotations

import argparse
import json
import pathlib
import platform
import re
import shutil
import subprocess
import sys

VIRTUAL_CAMERA_TOKENS = (
    "v4l2loopback",
    "v4l2 loopback",
    "loopback",
    "vivid",
    "obs-virtual",
    "obs virtual",
    "droidcam",
    "iriun",
    "vcam",
    "dummy video",
    "screencast",
    "xdg-desktop-portal",
)

IR_DEPTH_TOKENS = (
    "infrared",
    "ov7251",
    "ov9282",
    "depth",
    "metadata",
)

PLATFORM_CAMERA_DRIVERS = (
    "apple-isp",
    "facetimehd",
    "qcom-camss",
    "camss",
    "msm",
    "msm_vidc",
    "ipu6",
    "intel-ipu6",
    "ipu3-cio2",
    "rkisp1",
    "unicam",
    "bcm2835-unicam",
    "tegra-video",
    "sun6i-csi",
    "imx-media",
    "imx7-mipi-csis",
)


def toml_str(val: str) -> str:
    escaped = val.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def normalize_arch(arch: str | None) -> str:
    raw = (arch or platform.machine() or "x86_64").strip().lower()
    if raw in ("arm64", "aarch64"):
        return "aarch64"
    if raw in ("amd64", "x86_64"):
        return "x86_64"
    return raw


def resolve_model_filename(name_or_path: str, default_name: str) -> str:
    if not name_or_path:
        return default_name
    p = pathlib.Path(name_or_path).name
    if not p.endswith(".onnx"):
        p = f"{p}.onnx"
    return p


def is_virtual_camera_name(text: str) -> bool:
    lower = text.strip().lower()
    if not lower:
        return False
    return any(tok in lower for tok in VIRTUAL_CAMERA_TOKENS)


def is_ir_or_metadata_name(text: str) -> bool:
    lower = text.strip().lower()
    if not lower:
        return False
    if any(tok in lower for tok in IR_DEPTH_TOKENS):
        return True
    return bool(re.search(r"(?:^|[^a-z0-9])ir(?:[^a-z0-9]|$)", lower))


def _read_text(path: pathlib.Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="ignore").strip()
    except OSError:
        return ""


def _read_uevent_driver(sys_dev: pathlib.Path) -> str:
    uevent = _read_text(sys_dev / "uevent")
    for line in uevent.splitlines():
        if line.startswith("DRIVER="):
            return line.split("=", 1)[1].strip()
    drv_link = sys_dev / "driver"
    if drv_link.is_symlink() or drv_link.exists():
        try:
            return drv_link.resolve().name
        except OSError:
            pass
    return ""


def _video_sort_key(path: pathlib.Path) -> tuple[int, str]:
    m = re.match(r"^video(\d+)$", path.name)
    return (int(m.group(1)) if m else 999999, path.name)


def _scan_sysfs_cameras(sysfs_root: pathlib.Path = pathlib.Path("/sys")) -> list[dict]:
    v4l_root = sysfs_root / "class" / "video4linux"
    if not v4l_root.is_dir():
        return []

    virtual_prefix = str((sysfs_root / "devices" / "virtual").resolve())
    nodes: list[dict] = []
    for entry in sorted(v4l_root.glob("video*"), key=_video_sort_key):
        sys_dev = entry / "device"
        if not sys_dev.exists():
            continue
        try:
            resolved = sys_dev.resolve()
        except OSError:
            continue
        resolved_str = str(resolved)
        if resolved_str == virtual_prefix or resolved_str.startswith(virtual_prefix + "/"):
            continue

        card_name = _read_text(entry / "name")
        driver = _read_uevent_driver(resolved)
        if is_virtual_camera_name(card_name) or is_virtual_camera_name(driver):
            continue

        index_raw = _read_text(entry / "index")
        try:
            dev_index = int(index_raw) if index_raw else 0
        except ValueError:
            dev_index = 0

        vid = pid = serial = None
        cur = resolved
        for _ in range(8):
            vid_p = cur / "idVendor"
            pid_p = cur / "idProduct"
            if vid_p.is_file() and pid_p.is_file():
                vid = _read_text(vid_p).lower() or None
                pid = _read_text(pid_p).lower() or None
                ser_val = _read_text(cur / "serial")
                serial = ser_val or None
                break
            if cur.parent == cur:
                break
            cur = cur.parent

        nodes.append({
            "device": f"/dev/{entry.name}",
            "name": card_name,
            "driver": driver,
            "sysfs_path": resolved_str,
            "index": dev_index,
            "vendor_id": vid,
            "product_id": pid,
            "serial": serial,
            "is_ir": is_ir_or_metadata_name(card_name),
        })
    return nodes


def _normalize_libcamera_location(raw: str) -> str | None:
    lower = raw.strip().strip("'\"").lower()
    if not lower:
        return None
    if "back" in lower or "rear" in lower or "camb" in lower:
        return "back"
    if "front" in lower or "camf" in lower or "user" in lower:
        return "front"
    if "external" in lower or "usb" in lower:
        return "external"
    return None


def _probe_libcamera_location_property(cam_bin: str, cam_id: str) -> str | None:
    try:
        proc = subprocess.run(
            [cam_bin, "-c", cam_id, "-p"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    for line in proc.stdout.splitlines():
        t = line.strip()
        lower = t.lower()
        if "=" in t and (lower.startswith("location") or ".location" in lower):
            loc = _normalize_libcamera_location(t.split("=", 1)[1])
            if loc:
                return loc
        if ":" in t and lower.startswith("location"):
            loc = _normalize_libcamera_location(t.split(":", 1)[1])
            if loc:
                return loc
    return None


def parse_libcamera_list_output(stdout: str, cam_bin: str | None = None) -> list[dict]:
    cameras: list[dict] = []
    for line in stdout.splitlines():
        m = re.match(r"^\s*\d+:\s+(.+?)\s+\(([^)]+)\)\s*$", line)
        if not m:
            continue
        name = m.group(1).strip().strip("'\"")
        cam_id = m.group(2).strip()
        if not cam_id or is_virtual_camera_name(name) or is_virtual_camera_name(cam_id):
            continue
        # Exclude plain /dev/video* UVC entries if libcamera exposes them as UVC
        if cam_id.startswith("/dev/video"):
            continue
        # Never treat "internal" alone as front ("Internal back camera" is rear!)
        location = (
            (_probe_libcamera_location_property(cam_bin, cam_id) if cam_bin else None)
            or _normalize_libcamera_location(f"{name} {cam_id}")
        )
        is_ir = is_ir_or_metadata_name(name) or is_ir_or_metadata_name(cam_id)
        loc_rank = {"front": 0, None: 1, "external": 2, "back": 3}.get(location, 2)
        cameras.append({
            "name": name,
            "id": cam_id,
            "location": location,
            "is_front": location == "front",
            "is_ir": is_ir,
            "loc_rank": loc_rank,
        })
    cameras.sort(key=lambda c: (c["is_ir"], c["loc_rank"]))
    return cameras


def _discover_libcamera_cameras() -> list[dict]:
    cam_bin = shutil.which("cam")
    if not cam_bin:
        return []
    try:
        proc = subprocess.run(
            [cam_bin, "-l"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return []
    if proc.returncode != 0:
        return []
    return parse_libcamera_list_output(proc.stdout, cam_bin=cam_bin)


def detect_usb_camera_pin(device: str = "/dev/video0") -> tuple[str | None, str | None, str | None]:
    """Auto-detects physical USB vendor_id, product_id, and serial from sysfs."""
    dev_name = pathlib.Path(device).name
    sys_dev = pathlib.Path("/sys/class/video4linux") / dev_name / "device"
    if not sys_dev.exists():
        return (None, None, None)
    cur = sys_dev.resolve()
    if str(cur).startswith("/sys/devices/virtual"):
        return (None, None, None)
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


def detect_camera_config(sysfs_root: pathlib.Path = pathlib.Path("/sys")) -> list[str]:
    """Discover physical USB or MIPI/SoC cameras and emit [camera] lines."""
    nodes = _scan_sysfs_cameras(sysfs_root)

    # 1. Prefer physical uvcvideo USB cameras (non-IR, index 0 first)
    usb_nodes = [
        n for n in nodes
        if n["driver"] == "uvcvideo" and n["vendor_id"] and n["product_id"]
    ]
    if usb_nodes:
        usb_nodes.sort(key=lambda n: (n["is_ir"], n["index"] != 0))
        chosen = usb_nodes[0]
        cam_lines = [
            "[camera]",
            f"device = {toml_str(chosen['device'])}",
            f"vendor_id = {toml_str(chosen['vendor_id'])}",
            f"product_id = {toml_str(chosen['product_id'])}",
        ]
        if chosen["serial"]:
            cam_lines.append(f"serial = {toml_str(chosen['serial'])}")
        return cam_lines

    # 2. Fall back to physical MIPI/SoC platform camera (sysfs + cam -l)
    platform_nodes = [
        n for n in nodes
        if n["driver"] != "uvcvideo"
        and (
            n["driver"] in PLATFORM_CAMERA_DRIVERS
            or (n["driver"] and not n["vendor_id"])
        )
    ]
    libcam_cameras = _discover_libcamera_cameras()

    if platform_nodes or libcam_cameras:
        cam_lines = ["[camera]"]
        if platform_nodes:
            platform_nodes.sort(key=lambda n: (n["is_ir"], n["driver"] not in PLATFORM_CAMERA_DRIVERS))
            pnode = platform_nodes[0]
            cam_lines.append(f"device = {toml_str(pnode['device'])}")
            cam_lines.append('backend = "auto"')
            cam_lines.append('pin_mode = "platform"')
            if pnode["driver"]:
                cam_lines.append(f"driver = {toml_str(pnode['driver'])}")
            if pnode["sysfs_path"]:
                cam_lines.append(f"sysfs_path = {toml_str(pnode['sysfs_path'])}")
        else:
            cam_lines.append('backend = "auto"')
            cam_lines.append('pin_mode = "platform"')
            cam_lines.append('driver = "libcamera"')

        if libcam_cameras:
            cam_lines.append(f"libcamera_id = {toml_str(libcam_cameras[0]['id'])}")
        return cam_lines

    # 3. No camera detected at render/install time
    return [
        "[camera]",
        'device = "/dev/video0"',
        'pin_mode = "auto"',
    ]


def detect_camera_resolution(device: str) -> tuple[int, int]:
    """Select native 1080p (or 720p) MJPG when supported so 224x224 ViT PAD models get crisp face crops."""
    v4l2 = shutil.which("v4l2-ctl")
    if not v4l2 or not device or not pathlib.Path(device).exists():
        return (640, 480)
    try:
        proc = subprocess.run(
            [v4l2, f"--device={device}", "--list-formats-ext"],
            capture_output=True,
            text=True,
            timeout=3,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return (640, 480)
    if proc.returncode != 0:
        return (640, 480)

    in_mjpg = False
    mjpg_sizes: set[tuple[int, int]] = set()
    for line in proc.stdout.splitlines():
        if re.match(r"^\s*\[\d+\]:\s*'([^']+)'", line):
            in_mjpg = "'MJPG'" in line
            continue
        if in_mjpg:
            m = re.search(r"Size:\s+Discrete\s+(\d+)x(\d+)", line)
            if m:
                mjpg_sizes.add((int(m.group(1)), int(m.group(2))))

    for target in ((1920, 1080), (1280, 720)):
        if target in mjpg_sizes:
            return target
    return (640, 480)


def render_from_selection(
    selection: dict | None,
    models_dir: str,
    target_arch: str | None = None,
) -> str:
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
    ir_cosine_threshold = rec.get("ir_cosine_threshold")
    rec_channel_order = str(rec.get("channel_order", "RGB") or "RGB")
    rec_norm = str(rec.get("norm", "arcface") or "arcface")

    att_name = resolve_model_filename(str(att.get("model", "")), "ocec_m.onnx")
    att_sha = str(att.get("sha256", "") or "")
    require_attention = bool(att.get("require_attention_default", True)) if att_sha else False
    eye_open_threshold = float(att.get("eye_open_threshold", 0.30))
    max_yaw_ratio = float(att.get("max_yaw_ratio", 0.30))
    min_pitch_ratio = float(att.get("min_pitch_ratio", 0.22))
    max_pitch_ratio = float(att.get("max_pitch_ratio", 0.78))
    max_roll_deg = float(att.get("max_roll_deg", 25.0))
    att_intra_threads = int(att.get("intra_threads", 2) or 2)

    pad_threshold = float(pad.get("threshold", 2.09) or 2.09)
    pad_ir_threshold = pad.get("ir_threshold")
    pad_score_space = pad.get("score_space") or "logit"
    pad_models = pad.get("models", [])
    if not isinstance(pad_models, list):
        pad_models = []

    backend = str(ep.get("backend", "onnxruntime") or "onnxruntime")
    device = str(ep.get("device", "CPU") or "CPU")
    allow_spinning = ep.get("allow_spinning")

    resolved_arch = normalize_arch(target_arch)
    ort_by_arch = ep.get("ort_dylib_sha256_by_arch")
    ort_dylib_sha256 = None
    if isinstance(ort_by_arch, dict):
        ort_dylib_sha256 = ort_by_arch.get(resolved_arch)
    if not ort_dylib_sha256:
        ort_dylib_sha256 = ep.get("ort_dylib_sha256")

    parallel_branches = ep.get("parallel_branches", {})
    if not isinstance(parallel_branches, dict):
        parallel_branches = {}

    flash_enabled = flash.get("enabled_default", True)
    flash_mode = "auto" if flash_enabled else "off"
    flash_step_ms = int(flash.get("step_ms", 100) or 100)
    flash_min_corr = float(flash.get("min_correlation", 0.55) or 0.55)
    flash_min_asym = float(flash.get("min_shading_asymmetry", 0.08) or 0.08)

    cam_lines = detect_camera_config()
    cam_dev = "/dev/video0"
    for cl in cam_lines:
        m = re.match(r'^device\s*=\s*"([^"]+)"', cl)
        if m:
            cam_dev = m.group(1)
            break
    cam_w, cam_h = detect_camera_resolution(cam_dev)
    cam_lines.extend([
        'modality = "auto"',
        f"width = {cam_w}",
        f"height = {cam_h}",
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
        *(
            [f"ir_cosine_threshold = {float(ir_cosine_threshold):.6f}"]
            if ir_cosine_threshold is not None
            else []
        ),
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
    if pad_ir_threshold is not None:
        lines.append(f"ir_threshold = {float(pad_ir_threshold):.6f}")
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
            lines.append(f"modality = {toml_str(str(m.get('modality', 'rgb')))}")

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
    ap = argparse.ArgumentParser(description="Render Miru config.toml")
    ap.add_argument("--selection", default="", help="Path to benchmarks/selection.json")
    ap.add_argument("--template", default="", help="Fallback config.toml.template path")
    ap.add_argument("--models-dir", default="/var/lib/miru/models")
    ap.add_argument("--arch", default="", help="Target architecture (x86_64 or aarch64; defaults to host)")
    ap.add_argument("--output", required=True, help="Output config.toml path")
    args = ap.parse_args()

    out_path = pathlib.Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    target_arch = args.arch.strip() or None

    sel_path = pathlib.Path(args.selection) if args.selection else None
    if sel_path and sel_path.is_file():
        data = json.loads(sel_path.read_text(encoding="utf-8"))
        rendered = render_from_selection(data, args.models_dir, target_arch=target_arch)
        out_path.write_text(rendered, encoding="utf-8")
        return 0

    if args.template and pathlib.Path(args.template).is_file():
        out_path.write_text(
            pathlib.Path(args.template).read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        return 0

    out_path.write_text(
        render_from_selection(None, args.models_dir, target_arch=target_arch),
        encoding="utf-8",
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
