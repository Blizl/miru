"""Live USB Webcam & Attention Gate PAI Harness, Smoke Test, and OCEC-M Benchmark.

Modes:
  1. --smoke (automated, non-interactive):
     - Verifies USB UVC pinning & uvcvideo driver on --device (rejects v4l2loopback).
     - Supports --camera-profile {auto,framework,logitech} and optional --vid / --pid overrides.
     - Verifies no other process (including `glanced`) holds --device open before or after capture.
     - Captures cold f1 + steady-state f2..f12 frames via V4L2 MJPG 640x480@30.
     - Runs full E2E inference (SCRFD-2.5G + [w600k_r50 + ocec_m || 4-model PAD]),
       measuring open_ms, cold_f1_ms, steady_capture_ms, inference_p50/p95_ms.
     - Runs standalone ocec_m.onnx (1-thread & 2-thread, allow_spinning=False) and geometric
       head-pose benchmarks, writing:
         - benchmarks/results/live_smoke.json
         - benchmarks/results/attention_results.json
         - benchmarks/results/attention_results.md

  2. --attention-bench:
     - Runs standalone ocec_m.onnx latency (1 & 2 threads, allow_spinning=False),
       geometric head-pose validation, and optional probe image / live webcam frame evaluation,
       writing benchmarks/results/attention_results.json and attention_results.md.

  3. --trial <bonafide|print|screen_photo|video_replay> --label <lighting_angle>
     - Interactive multi-frame PAI trial logging per-species SAR / bonafide FRR,
       Glance LIGHT vs HEAVY multi-frame decisions, attention gate pass rate,
       and cold/prewarmed latency into benchmarks/results/live_pai_trials.json.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any, Optional

import cv2
import numpy as np

from common_vision import (
    BENCH_DIR,
    MODELS_DIR,
    RESULTS_DIR,
    FaceDetectorSCRFD,
    OrtModelRunner,
    align_face_112,
    benchmark_latency_ms,
    l2_normalize,
    preprocess_face_112,
    silent_face_crop,
    softmax_np,
)
from glance_pad import LivenessMode, MultiFrameGlanceEvaluator


DEFAULT_ATTENTION_CFG: dict[str, Any] = {
    "require_attention_default": True,
    "model": "ocec_m",
    "sha256": "810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e",
    "upstream_url": "https://github.com/PINTO0309/OCEC/releases/download/onnx/ocec_m.onnx",
    "input_size": [40, 24],
    "channel_order": "RGB",
    "norm": "unit_0_1",
    "eye_open_threshold": 0.30,
    "max_yaw_ratio": 0.30,
    "min_pitch_ratio": 0.22,
    "max_pitch_ratio": 0.78,
    "max_roll_deg": 25.0,
    "intra_threads": 2,
    "allow_spinning": False,
}

DEFAULT_PAD_MODELS: list[dict[str, Any]] = [
    {
        "name": "2.7_80x80_MiniFASNetV2",
        "scale": 2.7,
        "input_size": [80, 80],
        "channel_order": "BGR",
        "norm": "raw_0_255",
        "live_index": 1,
        "weight": 0.10,
    },
    {
        "name": "4_0_0_80x80_MiniFASNetV1SE",
        "scale": 4.0,
        "input_size": [80, 80],
        "channel_order": "BGR",
        "norm": "raw_0_255",
        "live_index": 1,
        "weight": 0.10,
    },
    {
        "name": "convnext_tiny_liveness",
        "scale": 1.2,
        "input_size": [224, 224],
        "channel_order": "RGB",
        "norm": "half",
        "live_index": 0,
        "weight": 0.40,
    },
    {
        "name": "dinov2_small_liveness",
        "scale": 1.2,
        "input_size": [224, 224],
        "channel_order": "RGB",
        "norm": "half",
        "live_index": 0,
        "weight": 0.40,
    },
]

_IMAGENET_MEAN = np.array([0.485, 0.456, 0.406], dtype=np.float32).reshape(1, 1, 3)
_IMAGENET_STD = np.array([0.229, 0.224, 0.225], dtype=np.float32).reshape(1, 1, 3)


def load_selection() -> dict[str, Any]:
    sel_path = BENCH_DIR / "selection.json"
    if sel_path.exists():
        return json.loads(sel_path.read_text(encoding="utf-8"))
    return {}


def _normalize_hex_id(val: Optional[str]) -> Optional[str]:
    if val is None:
        return None
    cleaned = val.strip().lower()
    if cleaned.startswith("0x"):
        cleaned = cleaned[2:]
    return cleaned or None


def verify_usb_camera_pin(
    device: str = "/dev/video0",
    camera_profile: str = "auto",
    expected_vid: Optional[str] = None,
    expected_pid: Optional[str] = None,
) -> dict[str, Any]:
    dev_name = Path(device).name
    sys_v4l = Path(f"/sys/class/video4linux/{dev_name}")
    if not sys_v4l.exists():
        raise RuntimeError(f"Sysfs node {sys_v4l} does not exist")
    uevent = (sys_v4l / "device" / "uevent").read_text() if (sys_v4l / "device" / "uevent").exists() else ""
    driver = ""
    for line in uevent.splitlines():
        if line.startswith("DRIVER="):
            driver = line.split("=", 1)[1].strip()
    if driver == "v4l2loopback":
        raise RuntimeError(f"Rejected virtual camera {device}: driver is v4l2loopback")
    if driver and driver != "uvcvideo":
        raise RuntimeError(f"Rejected camera {device}: driver is {driver!r}, expected 'uvcvideo'")
    if not driver:
        raise RuntimeError(f"Rejected camera {device}: missing DRIVER= in sysfs uevent (expected 'uvcvideo')")

    # Walk parent sysfs directories for idVendor / idProduct / serial / product
    cur = (sys_v4l / "device").resolve()
    vid = pid = serial = product_name = None
    for _ in range(8):
        if (cur / "idVendor").exists() and (cur / "idProduct").exists():
            vid = (cur / "idVendor").read_text().strip().lower()
            pid = (cur / "idProduct").read_text().strip().lower()
            serial = (cur / "serial").read_text().strip() if (cur / "serial").exists() else None
            product_name = (cur / "product").read_text().strip() if (cur / "product").exists() else None
            break
        if cur.parent == cur:
            break
        cur = cur.parent

    if not vid or not pid:
        raise RuntimeError(f"Camera {device} is missing USB sysfs idVendor/idProduct")

    req_vid = _normalize_hex_id(expected_vid)
    req_pid = _normalize_hex_id(expected_pid)
    if camera_profile == "framework":
        req_vid = req_vid or "32ac"
        req_pid = req_pid or "001c"
    elif camera_profile == "logitech":
        req_vid = req_vid or "046d"
        # Pin to 046d:085c if observed, or allow any 046d:* when --pid is unset
    elif camera_profile != "auto":
        raise ValueError(f"Unsupported camera_profile: {camera_profile}")

    if req_vid is not None and vid != req_vid:
        raise RuntimeError(
            f"Camera {device} USB vendor mismatch ({camera_profile}): got {vid}:{pid}, expected vendor {req_vid}"
        )
    if req_pid is not None and pid != req_pid:
        raise RuntimeError(
            f"Camera {device} USB product mismatch ({camera_profile}): got {vid}:{pid}, expected {req_vid or '*'}:{req_pid}"
        )

    return {
        "device": device,
        "profile": camera_profile,
        "driver": driver,
        "vendor_id": vid,
        "product_id": pid,
        "product": product_name,
        "serial": "<redacted>" if serial else None,
        "pinned_ok": True,
    }


def check_device_uncontended(device: str = "/dev/video0") -> dict[str, Any]:
    target = os.path.realpath(device)
    holders: list[dict[str, Any]] = []
    for pid_str in os.listdir("/proc"):
        if not pid_str.isdigit() or int(pid_str) == os.getpid():
            continue
        fd_dir = Path(f"/proc/{pid_str}/fd")
        try:
            for fd in fd_dir.iterdir():
                try:
                    if os.path.realpath(fd) == target:
                        comm = Path(f"/proc/{pid_str}/comm").read_text().strip()
                        holders.append({"pid": int(pid_str), "comm": comm})
                except OSError:
                    continue
        except OSError:
            continue
    return {"uncontended": len(holders) == 0, "holders": holders}


def _prob_to_logit(p: float) -> float:
    pc = min(max(p, 1e-6), 1.0 - 1e-6)
    return float(np.log(pc / (1.0 - pc)))


def _ensure_onnx_name(name: str) -> str:
    return name if name.endswith(".onnx") else f"{name}.onnx"


def check_head_pose(kps5: np.ndarray, att_cfg: Optional[dict[str, Any]] = None) -> dict[str, Any]:
    """Roll-invariant geometric head-pose check matching crates/face-core/src/attention.rs."""
    cfg = {**DEFAULT_ATTENTION_CFG, **(att_cfg or {})}
    pts = np.asarray(kps5, dtype=np.float64).reshape(5, 2)
    le, re, nose, lm, rm = pts[0], pts[1], pts[2], pts[3], pts[4]

    dx = float(re[0] - le[0])
    dy = float(re[1] - le[1])
    inter_ocular = math.hypot(dx, dy)
    if inter_ocular < 12.0:
        return {
            "yaw_ratio": 0.0,
            "pitch_ratio": 0.0,
            "roll_deg": 0.0,
            "inter_ocular_px": inter_ocular,
            "eye_to_mouth_px": 0.0,
            "facing_screen": False,
            "reason": "DegenerateLandmarks",
        }

    ux = np.array([dx / inter_ocular, dy / inter_ocular], dtype=np.float64)
    uy = np.array([-ux[1], ux[0]], dtype=np.float64)
    eye_mid = 0.5 * (le + re)
    mouth_mid = 0.5 * (lm + rm)

    eye_to_mouth = float(np.dot(mouth_mid - eye_mid, uy))
    if eye_to_mouth < 12.0:
        return {
            "yaw_ratio": 0.0,
            "pitch_ratio": 0.0,
            "roll_deg": math.degrees(math.atan2(dy, dx)),
            "inter_ocular_px": inter_ocular,
            "eye_to_mouth_px": eye_to_mouth,
            "facing_screen": False,
            "reason": "DegenerateLandmarks",
        }

    roll_deg = math.degrees(math.atan2(dy, dx))
    yaw_ratio = float(np.dot(nose - eye_mid, ux) / inter_ocular)
    pitch_ratio = float(np.dot(nose - eye_mid, uy) / eye_to_mouth)

    max_yaw = float(cfg.get("max_yaw_ratio", 0.30))
    min_pitch = float(cfg.get("min_pitch_ratio", 0.22))
    max_pitch = float(cfg.get("max_pitch_ratio", 0.78))
    max_roll = float(cfg.get("max_roll_deg", 25.0))

    facing = (
        abs(yaw_ratio) <= max_yaw
        and (min_pitch <= pitch_ratio <= max_pitch)
        and abs(roll_deg) <= max_roll
    )
    return {
        "yaw_ratio": round(yaw_ratio, 5),
        "pitch_ratio": round(pitch_ratio, 5),
        "roll_deg": round(roll_deg, 3),
        "inter_ocular_px": round(inter_ocular, 3),
        "eye_to_mouth_px": round(eye_to_mouth, 3),
        "facing_screen": bool(facing),
        "reason": None if facing else "PoseAverted",
    }


def extract_eye_crop_40x24(
    frame_rgb: np.ndarray,
    center_xy: np.ndarray,
    ux: np.ndarray,
    uy: np.ndarray,
    inter_ocular: float,
    out_w: int = 40,
    out_h: int = 24,
) -> np.ndarray:
    """Roll-invariant 40x24 bilinear eye crop normalized to RGB [0, 1] NCHW [1, 3, 24, 40]."""
    crop_w = 0.40 * inter_ocular
    crop_h = 0.18 * inter_ocular

    nx = (np.arange(out_w, dtype=np.float32) + 0.5) / float(out_w) - 0.5
    ny = (np.arange(out_h, dtype=np.float32) + 0.5) / float(out_h) - 0.5
    gx, gy = np.meshgrid(nx * crop_w, ny * crop_h)

    map_x = (float(center_xy[0]) + gx * float(ux[0]) + gy * float(uy[0])).astype(np.float32)
    map_y = (float(center_xy[1]) + gx * float(ux[1]) + gy * float(uy[1])).astype(np.float32)

    patch = cv2.remap(
        frame_rgb,
        map_x,
        map_y,
        interpolation=cv2.INTER_LINEAR,
        borderMode=cv2.BORDER_REPLICATE,
    )
    arr = patch.astype(np.float32) / 255.0
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1))[None, ...], dtype=np.float32)


def run_attention(
    frame_rgb: np.ndarray,
    kps5: np.ndarray,
    att_runner: OrtModelRunner,
    att_cfg: Optional[dict[str, Any]] = None,
) -> dict[str, Any]:
    t0 = time.perf_counter()
    cfg = {**DEFAULT_ATTENTION_CFG, **(att_cfg or {})}
    pose = check_head_pose(kps5, cfg)
    if not pose["facing_screen"]:
        return {
            "pose": pose,
            "left_eye_open_prob": None,
            "right_eye_open_prob": None,
            "eyes_open": None,
            "passed": False,
            "reason": pose["reason"],
            "attention_ms": (time.perf_counter() - t0) * 1000.0,
        }

    pts = np.asarray(kps5, dtype=np.float64).reshape(5, 2)
    le, re = pts[0], pts[1]
    dx = float(re[0] - le[0])
    dy = float(re[1] - le[1])
    inter_ocular = math.hypot(dx, dy)
    ux = np.array([dx / inter_ocular, dy / inter_ocular], dtype=np.float64)
    uy = np.array([-ux[1], ux[0]], dtype=np.float64)

    in_w, in_h = [int(v) for v in cfg.get("input_size", [40, 24])]
    left_blob = extract_eye_crop_40x24(frame_rgb, le, ux, uy, inter_ocular, out_w=in_w, out_h=in_h)
    right_blob = extract_eye_crop_40x24(frame_rgb, re, ux, uy, inter_ocular, out_w=in_w, out_h=in_h)

    left_raw = float(np.asarray(att_runner.run(left_blob)).reshape(-1)[0])
    right_raw = float(np.asarray(att_runner.run(right_blob)).reshape(-1)[0])
    left_prob = min(max(left_raw, 0.0), 1.0)
    right_prob = min(max(right_raw, 0.0), 1.0)

    thr = float(cfg.get("eye_open_threshold", 0.30))
    eyes_open = (left_prob >= thr) and (right_prob >= thr)
    return {
        "pose": pose,
        "left_eye_open_prob": round(left_prob, 5),
        "right_eye_open_prob": round(right_prob, 5),
        "eyes_open": bool(eyes_open),
        "passed": bool(eyes_open),
        "reason": None if eyes_open else "EyesClosed",
        "attention_ms": (time.perf_counter() - t0) * 1000.0,
    }


def load_pipeline_runners(sel: Optional[dict[str, Any]] = None) -> dict[str, Any]:
    if sel is None:
        sel = load_selection()

    ep_cfg = sel.get("execution_provider", {}) if isinstance(sel.get("execution_provider"), dict) else {}
    pb_cfg = ep_cfg.get("parallel_branches", {}) if isinstance(ep_cfg.get("parallel_branches"), dict) else {}
    allow_spinning = bool(ep_cfg.get("allow_spinning", False))

    det_cfg = sel.get("detector", {}) if isinstance(sel.get("detector"), dict) else {}
    det_name = _ensure_onnx_name(str(det_cfg.get("model", "scrfd_2.5g_bnkps")))
    det_size = tuple(int(x) for x in det_cfg.get("input_size", [480, 480]))
    det_threads = int(pb_cfg.get("detector_intra_threads", 8))

    rec_cfg = sel.get("recognizer", {}) if isinstance(sel.get("recognizer"), dict) else {}
    rec_name = _ensure_onnx_name(str(rec_cfg.get("model", "w600k_r50")))
    rec_ch = str(rec_cfg.get("channel_order", "RGB"))
    rec_norm = str(rec_cfg.get("norm", "arcface"))
    rec_threads = int(pb_cfg.get("recognizer_intra_threads", 5))

    pad_cfg = sel.get("pad", {}) if isinstance(sel.get("pad"), dict) else {}
    pad_specs = [
        m for m in (pad_cfg.get("models") or DEFAULT_PAD_MODELS)
        if str(m.get("modality", "rgb")).lower() != "ir"
    ]
    pad_threads = int(pb_cfg.get("pad_intra_threads", 3))

    att_cfg = {**DEFAULT_ATTENTION_CFG, **(sel.get("attention", {}) if isinstance(sel.get("attention"), dict) else {})}
    att_name = _ensure_onnx_name(str(att_cfg.get("model", "ocec_m")))
    att_threads = int(att_cfg.get("intra_threads", 2))
    att_spinning = bool(att_cfg.get("allow_spinning", allow_spinning))
    att_w, att_h = [int(x) for x in att_cfg.get("input_size", [40, 24])]

    detector = FaceDetectorSCRFD(
        MODELS_DIR / det_name,
        det_thresh=0.5,
        input_size=det_size,
        num_threads=det_threads,
        allow_spinning=allow_spinning,
    )
    recognizer = OrtModelRunner(
        MODELS_DIR / rec_name,
        intra_threads=rec_threads,
        allow_spinning=allow_spinning,
    )

    pad_runners: list[dict[str, Any]] = []
    for spec in pad_specs:
        fname = _ensure_onnx_name(str(spec["name"]))
        in_w, in_h = [int(x) for x in spec.get("input_size", [80, 80])]
        runner = OrtModelRunner(
            MODELS_DIR / fname,
            intra_threads=pad_threads,
            allow_spinning=allow_spinning,
        )
        runner.run(np.zeros((1, 3, in_h, in_w), dtype=np.float32))
        pad_runners.append({"spec": spec, "file": fname, "runner": runner})

    att_path = MODELS_DIR / att_name
    att_runner: Optional[OrtModelRunner] = None
    if att_path.is_file():
        att_runner = OrtModelRunner(att_path, intra_threads=att_threads, allow_spinning=att_spinning)
        att_runner.run(np.zeros((1, 3, att_h, att_w), dtype=np.float32))

    # Warm up detector + recognizer sessions once (matches daemon startup warmup)
    detector.detect_primary(np.zeros((480, 640, 3), dtype=np.uint8))
    recognizer.run(np.zeros((1, 3, 112, 112), dtype=np.float32))

    return {
        "selection": sel,
        "det_name": det_name,
        "det_size": det_size,
        "rec_name": rec_name,
        "rec_ch": rec_ch,
        "rec_norm": rec_norm,
        "detector": detector,
        "recognizer": recognizer,
        "pad_runners": pad_runners,
        "pad_cfg": pad_cfg,
        "att_name": att_name if att_runner is not None else None,
        "attention": att_runner,
        "att_cfg": att_cfg,
        "pool": ThreadPoolExecutor(max_workers=2),
    }


def _preprocess_pad_patch(patch_bgr: np.ndarray, channel_order: str, norm: str) -> np.ndarray:
    img = cv2.cvtColor(patch_bgr, cv2.COLOR_BGR2RGB) if channel_order.upper() == "RGB" else patch_bgr
    arr = img.astype(np.float32)
    if norm == "raw_0_255":
        pass
    elif norm == "imagenet":
        arr = (arr / 255.0 - _IMAGENET_MEAN) / _IMAGENET_STD
    elif norm == "half":
        arr = (arr / 255.0 - 0.5) / 0.5
    elif norm == "unit_0_1":
        arr = arr / 255.0
    else:
        raise ValueError(f"Unknown PAD norm: {norm}")
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1))[None, ...], dtype=np.float32)


def infer_frame(
    frame_bgr: np.ndarray,
    pipe: dict[str, Any],
    pad_cfg: Optional[dict[str, Any]] = None,
    run_attention_gate: bool = True,
) -> dict[str, Any]:
    t0 = time.perf_counter()
    det = pipe["detector"].detect_primary(frame_bgr)
    t_det = (time.perf_counter() - t0) * 1000.0
    if det is None:
        return {"face_detected": False, "det_ms": t_det, "total_inf_ms": t_det}

    bbox_xyxy, kps5 = det
    x1, y1, x2, y2 = [float(v) for v in bbox_xyxy[:4]]
    bbox_xywh = [max(0.0, x1), max(0.0, y1), max(4.0, x2 - x1), max(4.0, y2 - y1)]
    active_pad_cfg = pad_cfg if pad_cfg is not None else pipe.get("pad_cfg", {})

    def run_rec_and_att() -> tuple[np.ndarray, float, Optional[dict[str, Any]]]:
        tr0 = time.perf_counter()
        aligned = align_face_112(frame_bgr, kps5)
        blob_rec = preprocess_face_112(aligned, channel_order=pipe["rec_ch"], norm=pipe["rec_norm"])
        emb_out = l2_normalize(pipe["recognizer"].run(blob_rec))[0]
        rec_ms = (time.perf_counter() - tr0) * 1000.0

        att_res: Optional[dict[str, Any]] = None
        if run_attention_gate and pipe.get("attention") is not None:
            frame_rgb = cv2.cvtColor(frame_bgr, cv2.COLOR_BGR2RGB)
            att_res = run_attention(frame_rgb, kps5, pipe["attention"], pipe.get("att_cfg"))
        return emb_out, rec_ms, att_res

    def run_pad() -> dict[str, Any]:
        tp0 = time.perf_counter()
        score_space = str(active_pad_cfg.get("score_space", "logit"))
        pad_threshold = float(active_pad_cfg.get("threshold", 1.52))
        pad_model_probs: dict[str, float] = {}
        pad_score = 0.0

        for entry in pipe["pad_runners"]:
            spec = entry["spec"]
            name = str(spec["name"])
            scale = float(spec.get("scale", 1.2))
            in_w, in_h = [int(v) for v in spec.get("input_size", [80, 80])]
            ch_order = str(spec.get("channel_order", "RGB"))
            norm = str(spec.get("norm", "imagenet"))
            live_idx = int(spec.get("live_index", 0))
            weight = float(spec.get("weight", 0.25))

            patch = silent_face_crop(frame_bgr, bbox_xywh, scale=scale, out_size=in_w)
            if in_w != in_h:
                patch = cv2.resize(patch, (in_w, in_h))
            blob = _preprocess_pad_patch(patch, ch_order, norm)
            prob = float(softmax_np(entry["runner"].run(blob))[0][live_idx])
            pad_model_probs[name] = prob
            pad_score += weight * (_prob_to_logit(prob) if score_space == "logit" else prob)

        s_v2 = pad_model_probs.get("2.7_80x80_MiniFASNetV2")
        s_v1 = pad_model_probs.get("4_0_0_80x80_MiniFASNetV1SE")
        s_fast = (0.5 * s_v2 + 0.5 * s_v1) if (s_v2 is not None and s_v1 is not None) else None

        res: dict[str, Any] = {
            "pad_model_probs": pad_model_probs,
            "pad_score": pad_score,
            "pad_threshold": pad_threshold,
            "pad_passed": bool(pad_score >= pad_threshold),
            "pad_ms": (time.perf_counter() - tp0) * 1000.0,
        }
        if s_v2 is not None:
            res["s_v2"] = s_v2
        if s_v1 is not None:
            res["s_v1"] = s_v1
        if s_fast is not None:
            res["s_fast"] = s_fast
        if "vit_liveness" in pad_model_probs:
            res["s_vit"] = pad_model_probs["vit_liveness"]
        if "mobilevitv2_liveness" in pad_model_probs:
            res["s_mobvit"] = pad_model_probs["mobilevitv2_liveness"]
        if "dinov2_liveness" in pad_model_probs:
            res["s_dino"] = pad_model_probs["dinov2_liveness"]
        if "dinov2_small_liveness" in pad_model_probs:
            res["s_dinov2_small"] = pad_model_probs["dinov2_small_liveness"]
        if "convnext_tiny_liveness" in pad_model_probs:
            res["s_convnext"] = pad_model_probs["convnext_tiny_liveness"]
        if "molkaatb_liveness" in pad_model_probs:
            res["s_molkaatb"] = pad_model_probs["molkaatb_liveness"]
        if "molkaatb_liveness_int8" in pad_model_probs:
            res["s_molkaatb"] = pad_model_probs["molkaatb_liveness_int8"]
        return res

    f_rec = pipe["pool"].submit(run_rec_and_att)
    f_pad = pipe["pool"].submit(run_pad)
    emb, t_rec, att_res = f_rec.result()
    pad_res = f_pad.result()
    t_total = (time.perf_counter() - t0) * 1000.0

    out: dict[str, Any] = {
        "face_detected": True,
        "bbox_xywh": bbox_xywh,
        "kps5": kps5,
        "embedding_norm": float(np.linalg.norm(emb)),
        **pad_res,
        "det_ms": t_det,
        "rec_ms": t_rec,
        "att_ms": att_res["attention_ms"] if att_res is not None else 0.0,
        "total_inf_ms": t_total,
    }
    if att_res is not None:
        out["attention"] = att_res
    return out


def run_capture_frames(
    device: str = "/dev/video0",
    width: int = 640,
    height: int = 480,
    fps: int = 30,
    n_frames: int = 12,
) -> dict[str, Any]:
    t_open_0 = time.perf_counter()
    cap = cv2.VideoCapture(device, cv2.CAP_V4L2)
    if not cap.isOpened():
        raise RuntimeError(f"Failed to open {device} via V4L2")
    cap.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
    cap.set(cv2.CAP_PROP_FRAME_WIDTH, width)
    cap.set(cv2.CAP_PROP_FRAME_HEIGHT, height)
    cap.set(cv2.CAP_PROP_FPS, fps)
    cap.set(cv2.CAP_PROP_BUFFERSIZE, 1)
    open_ms = (time.perf_counter() - t_open_0) * 1000.0

    frames = []
    frame_deltas_ms = []
    t_prev = time.perf_counter()
    try:
        for _ in range(n_frames):
            ok, frame = cap.read()
            t_now = time.perf_counter()
            dt = (t_now - t_prev) * 1000.0
            t_prev = t_now
            if not ok or frame is None:
                raise RuntimeError(f"V4L2 frame read failed on {device}")
            frames.append(frame)
            frame_deltas_ms.append(dt)
    finally:
        cap.release()

    return {
        "open_ms": open_ms,
        "cold_f1_ms": frame_deltas_ms[0],
        "steady_capture_ms": frame_deltas_ms[1:],
        "frames": frames,
    }


def _find_probe_image(image_path: Optional[str] = None) -> Optional[Path]:
    if image_path:
        p = Path(image_path)
        return p if p.is_file() else None
    candidates = [
        *sorted((BENCH_DIR / "assets" / "datasets" / "lfw").rglob("*.jpg"))[:3],
        *sorted((BENCH_DIR / "assets" / "datasets" / "celeba_spoof" / "test" / "live").glob("*.png"))[:3],
    ]
    for p in candidates:
        if p.is_file():
            return p
    return None


def _run_pose_sanity_checks(att_cfg: dict[str, Any]) -> dict[str, Any]:
    # Canonical centered 5-point face (inter-ocular=80 px, eye-to-mouth=76 px)
    frontal = np.array(
        [
            [200.0, 180.0],
            [280.0, 180.0],
            [240.0, 218.0],
            [212.0, 256.0],
            [268.0, 256.0],
        ],
        dtype=np.float32,
    )
    yaw_averted = frontal.copy()
    yaw_averted[2, 0] += 32.0  # yaw_ratio = 0.40 > 0.30
    pitch_up = frontal.copy()
    pitch_up[2, 1] -= 28.0  # pitch_ratio ~ 0.13 < 0.22
    pitch_down = frontal.copy()
    pitch_down[2, 1] += 26.0  # pitch_ratio ~ 0.84 > 0.78
    roll_20 = frontal.copy()
    rad20 = math.radians(20.0)
    center = np.array([240.0, 210.0], dtype=np.float32)
    rot20 = np.array([[math.cos(rad20), -math.sin(rad20)], [math.sin(rad20), math.cos(rad20)]], dtype=np.float32)
    roll_20 = (roll_20 - center) @ rot20.T + center

    roll_35 = frontal.copy()
    rad35 = math.radians(35.0)
    rot35 = np.array([[math.cos(rad35), -math.sin(rad35)], [math.sin(rad35), math.cos(rad35)]], dtype=np.float32)
    roll_35 = (roll_35 - center) @ rot35.T + center

    cases = {
        "frontal": (check_head_pose(frontal, att_cfg), True),
        "roll_20deg_ok": (check_head_pose(roll_20, att_cfg), True),
        "yaw_averted": (check_head_pose(yaw_averted, att_cfg), False),
        "pitch_up_averted": (check_head_pose(pitch_up, att_cfg), False),
        "pitch_down_averted": (check_head_pose(pitch_down, att_cfg), False),
        "roll_35deg_averted": (check_head_pose(roll_35, att_cfg), False),
    }
    all_ok = all(res["facing_screen"] == expected for res, expected in cases.values())
    return {
        "all_passed": all_ok,
        "cases": {k: {"expected": exp, **res} for k, (res, exp) in cases.items()},
    }


def run_attention_benchmark(
    sel: Optional[dict[str, Any]] = None,
    pipe: Optional[dict[str, Any]] = None,
    live_face_samples: Optional[list[dict[str, Any]]] = None,
    camera_pin: Optional[dict[str, Any]] = None,
    probe_image: Optional[str] = None,
    write_files: bool = True,
) -> dict[str, Any]:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    if sel is None:
        sel = load_selection()
    att_cfg = {**DEFAULT_ATTENTION_CFG, **(sel.get("attention", {}) if isinstance(sel.get("attention"), dict) else {})}
    att_file = _ensure_onnx_name(str(att_cfg.get("model", "ocec_m")))
    att_path = MODELS_DIR / att_name_or_file(att_file)
    if not att_path.is_file():
        raise FileNotFoundError(f"Missing attention ONNX model: {att_path}")

    in_w, in_h = [int(v) for v in att_cfg.get("input_size", [40, 24])]
    sample_eye = np.full((1, 3, in_h, in_w), 0.5, dtype=np.float32)

    standalone_threads: dict[str, Any] = {}
    for n_threads in (1, 2):
        runner = OrtModelRunner(att_path, intra_threads=n_threads, allow_spinning=False)
        single = benchmark_latency_ms(runner.run, sample_eye, warmup=25, iters=250)

        def run_pair(_blob: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
            return runner.run(_blob), runner.run(_blob)

        pair = benchmark_latency_ms(run_pair, sample_eye, warmup=25, iters=250)
        standalone_threads[f"threads_{n_threads}"] = {
            "intra_threads": n_threads,
            "allow_spinning": False,
            "single_eye_p50_ms": round(single["p50_ms"], 3),
            "single_eye_p95_ms": round(single["p95_ms"], 3),
            "single_eye_mean_ms": round(single["mean_ms"], 3),
            "two_eyes_p50_ms": round(pair["p50_ms"], 3),
            "two_eyes_p95_ms": round(pair["p95_ms"], 3),
            "two_eyes_mean_ms": round(pair["mean_ms"], 3),
        }

    pose_checks = _run_pose_sanity_checks(att_cfg)

    probe_result: Optional[dict[str, Any]] = None
    probe_path = _find_probe_image(probe_image)
    if probe_path is not None:
        if pipe is None:
            pipe = load_pipeline_runners(sel)
        img = cv2.imread(str(probe_path), cv2.IMREAD_COLOR)
        if img is not None:
            probe_inf = infer_frame(img, pipe, sel.get("pad", {}), run_attention_gate=True)
            probe_inf.pop("kps5", None)
            probe_inf.pop("bbox_xywh", None)
            probe_result = {"image": str(probe_path.relative_to(BENCH_DIR)) if probe_path.is_relative_to(BENCH_DIR) else str(probe_path), **probe_inf}

    live_summary: Optional[dict[str, Any]] = None
    if live_face_samples:
        att_times = [float(s["att_ms"]) for s in live_face_samples]
        tot_times = [float(s["total_inf_ms"]) for s in live_face_samples]
        rec_times = [float(s["rec_ms"]) for s in live_face_samples]
        pad_times = [float(s["pad_ms"]) for s in live_face_samples]
        det_times = [float(s["det_ms"]) for s in live_face_samples]
        l_probs = [
            float(s["attention"]["left_eye_open_prob"])
            for s in live_face_samples
            if s.get("attention", {}).get("left_eye_open_prob") is not None
        ]
        r_probs = [
            float(s["attention"]["right_eye_open_prob"])
            for s in live_face_samples
            if s.get("attention", {}).get("right_eye_open_prob") is not None
        ]
        passed_cnt = sum(1 for s in live_face_samples if s.get("attention", {}).get("passed"))
        live_summary = {
            "frames_with_face": len(live_face_samples),
            "attention_passed_frames": passed_cnt,
            "attention_pass_rate": round(passed_cnt / len(live_face_samples), 4),
            "det_p50_ms": round(float(np.percentile(det_times, 50)), 2),
            "rec_p50_ms": round(float(np.percentile(rec_times, 50)), 2),
            "att_p50_ms": round(float(np.percentile(att_times, 50)), 2),
            "att_p95_ms": round(float(np.percentile(att_times, 95)), 2),
            "pad_p50_ms": round(float(np.percentile(pad_times, 50)), 2),
            "full_pipeline_p50_ms": round(float(np.percentile(tot_times, 50)), 2),
            "full_pipeline_p95_ms": round(float(np.percentile(tot_times, 95)), 2),
            "mean_left_eye_open_prob": round(float(np.mean(l_probs)), 4) if l_probs else None,
            "mean_right_eye_open_prob": round(float(np.mean(r_probs)), 4) if r_probs else None,
        }

    result: dict[str, Any] = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "model": att_file,
        "model_size_bytes": att_path.stat().st_size,
        "sha256": att_cfg.get("sha256"),
        "input_shape": [1, 3, in_h, in_w],
        "eye_crop_inter_ocular": [0.40, 0.18],
        "channel_order": att_cfg.get("channel_order", "RGB"),
        "norm": att_cfg.get("norm", "unit_0_1"),
        "eye_open_threshold": float(att_cfg.get("eye_open_threshold", 0.30)),
        "head_pose_tolerances": {
            "max_yaw_ratio": float(att_cfg.get("max_yaw_ratio", 0.30)),
            "min_pitch_ratio": float(att_cfg.get("min_pitch_ratio", 0.22)),
            "max_pitch_ratio": float(att_cfg.get("max_pitch_ratio", 0.78)),
            "max_roll_deg": float(att_cfg.get("max_roll_deg", 25.0)),
        },
        "camera_pin": camera_pin,
        "standalone_latency": standalone_threads,
        "head_pose_sanity": pose_checks,
        "live_face_evaluation": live_summary,
        "reference_probe": probe_result,
    }

    if write_files:
        json_path = RESULTS_DIR / "attention_results.json"
        md_path = RESULTS_DIR / "attention_results.md"
        json_path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")

        t1 = standalone_threads["threads_1"]
        t2 = standalone_threads["threads_2"]
        lines = [
            "# Eyes-Open & Attention Gate Benchmark (`ocec_m.onnx`)",
            "",
            f"- **Model:** `{att_file}` ({result['model_size_bytes']:,} bytes, SHA-256 `{result['sha256']}`)",
            f"- **Input Tensor:** `float32 [1, 3, {in_h}, {in_w}]` (`{result['channel_order']}`, `{result['norm']}`, `0.40×d × 0.18×d` eye crop)",
            f"- **Head-Pose Tolerances:** `|yaw_ratio| <= {result['head_pose_tolerances']['max_yaw_ratio']}`, "
            f"`{result['head_pose_tolerances']['min_pitch_ratio']} <= pitch_ratio <= {result['head_pose_tolerances']['max_pitch_ratio']}`, "
            f"`|roll_deg| <= {result['head_pose_tolerances']['max_roll_deg']} deg`",
            f"- **Eye-Open Threshold:** `{result['eye_open_threshold']}` (both eyes required, blink-tolerant keep-scanning)",
            "",
            "## Standalone `ocec_m.onnx` CPU Latency (`allow_spinning = false`)",
            "",
            "| Config | 1-Eye p50 (ms) | 1-Eye p95 (ms) | 2-Eye Pair p50 (ms) | 2-Eye Pair p95 (ms) |",
            "|---|---|---|---|---|",
            f"| `intra_threads = 1` | {t1['single_eye_p50_ms']:.3f} | {t1['single_eye_p95_ms']:.3f} | {t1['two_eyes_p50_ms']:.3f} | {t1['two_eyes_p95_ms']:.3f} |",
            f"| `intra_threads = 2` | {t2['single_eye_p50_ms']:.3f} | {t2['single_eye_p95_ms']:.3f} | {t2['two_eyes_p50_ms']:.3f} | {t2['two_eyes_p95_ms']:.3f} |",
            "",
            f"## Geometric 5-Landmark Head-Pose Sanity: `{'PASS' if pose_checks['all_passed'] else 'FAIL'}`",
            "",
            "| Case | Expected | Facing | `yaw_ratio` | `pitch_ratio` | `roll_deg` | Reason |",
            "|---|---|---|---|---|---|---|",
        ]
        for cname, cdata in pose_checks["cases"].items():
            lines.append(
                f"| `{cname}` | `{cdata['expected']}` | `{cdata['facing_screen']}` | "
                f"{cdata['yaw_ratio']} | {cdata['pitch_ratio']} | {cdata['roll_deg']} | `{cdata['reason']}` |"
            )

        if live_summary is not None:
            lines.extend([
                "",
                "## Live Webcam Full Pipeline (`det + [rec + att || pad]`)",
                "",
                f"- **Camera:** `{camera_pin.get('product') or camera_pin.get('vendor_id', '')}:{camera_pin.get('product_id', '')}` on `{camera_pin.get('device', '/dev/video0')}` (`{camera_pin.get('driver', '')}`)" if camera_pin else "- **Camera:** Live V4L2",
                f"- **Frames with face:** {live_summary['frames_with_face']} (attention passed: {live_summary['attention_passed_frames']}, rate={live_summary['attention_pass_rate']})",
                f"- **Stage p50 (ms):** `det={live_summary['det_p50_ms']}`, `rec={live_summary['rec_p50_ms']}`, `att={live_summary['att_p50_ms']}` (p95 `{live_summary['att_p95_ms']}`), `pad={live_summary['pad_p50_ms']}`",
                f"- **Full Frame p50 / p95 (ms):** `{live_summary['full_pipeline_p50_ms']}` / `{live_summary['full_pipeline_p95_ms']}`",
                f"- **Mean Eye Open Prob:** left={live_summary['mean_left_eye_open_prob']}, right={live_summary['mean_right_eye_open_prob']}",
            ])
        else:
            lines.extend([
                "",
                "## Live Webcam Face Evaluation",
                "",
                "- `live_faces_detected = 0` during headless automated capture (empty scene in front of camera; detector-only steady-state latency recorded in `live_smoke.json`).",
            ])

        if probe_result is not None:
            p_att = probe_result.get("attention", {})
            lines.extend([
                "",
                "## Reference Face Probe (`det + [rec + att || pad]`)",
                "",
                f"- **Image:** `{probe_result['image']}`",
                f"- **Stage ms:** `det={probe_result['det_ms']:.2f}`, `rec={probe_result['rec_ms']:.2f}`, `att={probe_result['att_ms']:.2f}`, `pad={probe_result['pad_ms']:.2f}`, `total={probe_result['total_inf_ms']:.2f}`",
                f"- **PAD Score:** `{probe_result['pad_score']:.4f}` (threshold `{probe_result['pad_threshold']}`, passed=`{probe_result['pad_passed']}`)",
                f"- **Attention:** `passed={p_att.get('passed')}`, `left_open={p_att.get('left_eye_open_prob')}`, `right_open={p_att.get('right_eye_open_prob')}`",
            ])

        md_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
        print(f"Saved {json_path} and {md_path}")

    return result


def att_name_or_file(att_file: str) -> str:
    return att_file if att_file.endswith(".onnx") else f"{att_file}.onnx"


def cmd_smoke(
    device: str,
    camera_profile: str = "auto",
    vid: Optional[str] = None,
    pid: Optional[str] = None,
    probe_image: Optional[str] = None,
) -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    sel = load_selection()
    pin_info = verify_usb_camera_pin(device, camera_profile=camera_profile, expected_vid=vid, expected_pid=pid)
    cont_info = check_device_uncontended(device)
    if not cont_info["uncontended"]:
        raise RuntimeError(f"{device} is held by another process: {cont_info['holders']}")

    pipe = load_pipeline_runners(sel)
    pad_cfg = sel.get("pad", {})

    cap_res = run_capture_frames(device=device, width=640, height=480, fps=30, n_frames=12)
    frames = cap_res["frames"]

    inf_records = []
    gl_eval = MultiFrameGlanceEvaluator(mode=LivenessMode.LIGHT)
    for frm in frames:
        t_step0 = time.perf_counter()
        res = infer_frame(frm, pipe, pad_cfg, run_attention_gate=True)
        if res["face_detected"]:
            frm_rgb = cv2.cvtColor(frm, cv2.COLOR_BGR2RGB)
            res["glance_light"] = gl_eval.observe_frame(frm_rgb, res["bbox_xywh"], res["kps5"])
        res["step_ms"] = (time.perf_counter() - t_step0) * 1000.0
        res.pop("kps5", None)
        res.pop("bbox_xywh", None)
        inf_records.append(res)

    face_frames = [r for r in inf_records if r["face_detected"]]
    e2e_fallback_sample = None
    if not face_frames:
        probe_path = _find_probe_image(probe_image)
        if probe_path is not None:
            samp = cv2.imread(str(probe_path), cv2.IMREAD_COLOR)
            if samp is not None:
                e2e_fallback_sample = infer_frame(samp, pipe, pad_cfg, run_attention_gate=True)
                e2e_fallback_sample.pop("kps5", None)
                e2e_fallback_sample.pop("bbox_xywh", None)

    steady_cap = np.array(cap_res["steady_capture_ms"], dtype=np.float64)
    steady_inf = np.array([r["total_inf_ms"] for r in inf_records[1:]], dtype=np.float64)

    # Verify camera fd is released synchronously after cap.release()
    post_cont = check_device_uncontended(device)

    att_bench = run_attention_benchmark(
        sel=sel,
        pipe=pipe,
        live_face_samples=face_frames,
        camera_pin=pin_info,
        probe_image=probe_image,
        write_files=True,
    )

    out = {
        "mode": "smoke",
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "camera_pin": pin_info,
        "pre_open_contention": cont_info,
        "post_close_contention": post_cont,
        "pipeline": {
            "detector": pipe["det_name"],
            "recognizer": pipe["rec_name"],
            "pad_models": [e["file"] for e in pipe["pad_runners"]],
            "pad_threshold": float(pad_cfg.get("threshold", 1.52)),
            "pad_score_space": str(pad_cfg.get("score_space", "logit")),
            "attention_model": pipe["att_name"],
        },
        "capture": {
            "resolution": "640x480@30 MJPG",
            "frames_captured": len(frames),
            "open_ms": round(cap_res["open_ms"], 2),
            "cold_f1_ms": round(cap_res["cold_f1_ms"], 2),
            "steady_f2_f12_capture_p50_ms": round(float(np.percentile(steady_cap, 50)), 2),
            "steady_f2_f12_capture_p95_ms": round(float(np.percentile(steady_cap, 95)), 2),
        },
        "inference": {
            "live_faces_detected": len(face_frames),
            "steady_f2_f12_inf_p50_ms": round(float(np.percentile(steady_inf, 50)), 2),
            "steady_f2_f12_inf_p95_ms": round(float(np.percentile(steady_inf, 95)), 2),
            "e2e_face_probe_fallback": e2e_fallback_sample,
        },
        "attention_benchmark": {
            "model": att_bench["model"],
            "standalone_latency": att_bench["standalone_latency"],
            "head_pose_sanity_passed": att_bench["head_pose_sanity"]["all_passed"],
            "live_face_evaluation": att_bench["live_face_evaluation"],
        },
        "cold_total_open_to_f1_decision_ms": round(
            cap_res["open_ms"] + cap_res["cold_f1_ms"] + inf_records[0]["total_inf_ms"], 2
        ),
        "prewarmed_3frame_decision_ms": round(
            float(np.sum(steady_cap[:3]) + np.sum(steady_inf[:3])), 2
        ),
        "frames": inf_records,
    }
    out_path = RESULTS_DIR / "live_smoke.json"
    out_path.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: v for k, v in out.items() if k != "frames"}, indent=2))
    print(f"Saved {out_path}")


def cmd_trial(
    device: str,
    trial_type: str,
    label: str,
    n_frames: int,
    camera_profile: str = "auto",
    vid: Optional[str] = None,
    pid: Optional[str] = None,
) -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    sel = load_selection()
    pin_info = verify_usb_camera_pin(device, camera_profile=camera_profile, expected_vid=vid, expected_pid=pid)
    cont_info = check_device_uncontended(device)
    if not cont_info["uncontended"]:
        raise RuntimeError(f"{device} is held by another process: {cont_info['holders']}")

    pipe = load_pipeline_runners(sel)
    pad_cfg = sel.get("pad", {})
    pad_thresh = float(pad_cfg.get("threshold", 1.52))

    cap_res = run_capture_frames(device=device, width=640, height=480, fps=30, n_frames=n_frames)
    gl_light = MultiFrameGlanceEvaluator(mode=LivenessMode.LIGHT)
    gl_heavy = MultiFrameGlanceEvaluator(mode=LivenessMode.HEAVY)

    face_inf_ms = []
    pad_scores = []
    att_passed = []
    att_ms_list = []
    light_decisions = []
    heavy_decisions = []

    for frm in cap_res["frames"]:
        res = infer_frame(frm, pipe, pad_cfg, run_attention_gate=True)
        if not res["face_detected"]:
            continue
        face_inf_ms.append(res["total_inf_ms"])
        pad_scores.append(res["pad_score"])
        if "attention" in res:
            att_passed.append(bool(res["attention"]["passed"]))
            att_ms_list.append(float(res["att_ms"]))
        frm_rgb = cv2.cvtColor(frm, cv2.COLOR_BGR2RGB)
        light_decisions.append(gl_light.observe_frame(frm_rgb, res["bbox_xywh"], res["kps5"])["decision"])
        heavy_decisions.append(gl_heavy.observe_frame(frm_rgb, res["bbox_xywh"], res["kps5"])["decision"])

    mean_pad = float(np.mean(pad_scores)) if pad_scores else 0.0
    accepted_neural = (len(pad_scores) > 0) and (mean_pad >= pad_thresh)
    accepted_glance_light = ("confirmed" in light_decisions) and ("denied" not in light_decisions)
    accepted_glance_heavy = ("confirmed" in heavy_decisions) and ("denied" not in heavy_decisions)
    att_pass_rate = (sum(1 for x in att_passed if x) / len(att_passed)) if att_passed else None

    trial_rec = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "species": trial_type,
        "label": label,
        "camera_pin": pin_info,
        "frames_captured": len(cap_res["frames"]),
        "frames_with_face": len(pad_scores),
        "cold_f1_ms": round(cap_res["cold_f1_ms"], 2),
        "prewarmed_inf_p50_ms": round(float(np.percentile(face_inf_ms, 50)), 2) if face_inf_ms else None,
        "prewarmed_inf_p95_ms": round(float(np.percentile(face_inf_ms, 95)), 2) if face_inf_ms else None,
        "attention_p50_ms": round(float(np.percentile(att_ms_list, 50)), 2) if att_ms_list else None,
        "attention_pass_rate": round(att_pass_rate, 4) if att_pass_rate is not None else None,
        "mean_pad_score": round(mean_pad, 4),
        "pad_threshold": pad_thresh,
        "neural_accepted": accepted_neural,
        "glance_light_accepted": accepted_glance_light,
        "glance_heavy_accepted": accepted_glance_heavy,
    }

    trials_path = RESULTS_DIR / "live_pai_trials.json"
    existing = json.loads(trials_path.read_text()) if trials_path.exists() else {"trials": []}
    existing["trials"].append(trial_rec)
    trials_path.write_text(json.dumps(existing, indent=2) + "\n")
    print(json.dumps(trial_rec, indent=2))


def main() -> None:
    parser = argparse.ArgumentParser(description="Miru live webcam PAI harness & attention benchmark")
    parser.add_argument("--device", default="/dev/video0", help="V4L2 video device path (default: /dev/video0)")
    parser.add_argument(
        "--camera-profile",
        choices=["auto", "framework", "logitech"],
        default="auto",
        help="USB camera pinning profile (default: auto)",
    )
    parser.add_argument("--vid", default=None, help="Optional USB idVendor hex override (e.g. 046d)")
    parser.add_argument("--pid", default=None, help="Optional USB idProduct hex override (e.g. 085c)")
    parser.add_argument("--smoke", action="store_true", help="Run automated non-interactive webcam + pipeline + attention smoke test")
    parser.add_argument("--attention-bench", action="store_true", help="Run standalone ocec_m.onnx & head-pose benchmark")
    parser.add_argument("--probe-image", default=None, help="Optional still face image path for E2E probe")
    parser.add_argument("--trial", choices=["bonafide", "print", "screen_photo", "video_replay"])
    parser.add_argument("--label", default="default")
    parser.add_argument("--frames", type=int, default=45)
    args = parser.parse_args()

    if args.smoke:
        cmd_smoke(
            device=args.device,
            camera_profile=args.camera_profile,
            vid=args.vid,
            pid=args.pid,
            probe_image=args.probe_image,
        )
    elif args.attention_bench:
        res = run_attention_benchmark(probe_image=args.probe_image, write_files=True)
        print(json.dumps(res, indent=2))
    elif args.trial:
        cmd_trial(
            device=args.device,
            trial_type=args.trial,
            label=args.label,
            n_frames=args.frames,
            camera_profile=args.camera_profile,
            vid=args.vid,
            pid=args.pid,
        )
    else:
        parser.error("Specify --smoke, --attention-bench, or --trial <species>")


if __name__ == "__main__":
    main()
