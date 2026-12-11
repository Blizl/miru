"""Benchmark 3: Live Framework 13 Pro /dev/video0 PAI Harness & Smoke Test.

Modes:
  1. --smoke (automated, non-interactive):
     - Verifies USB 32ac:001c pinning & uvcvideo driver on /dev/video0 (no v4l2loopback).
     - Verifies no other process (including `glanced`) holds /dev/video0 open.
     - Captures cold f1 + steady-state f2..f15 frames via V4L2 MJPG 640x480@30.
     - Runs full E2E inference (SCRFD + selected recognizer + PAD cascade + Glance 5-cue),
       measuring open_ms, cold_f1_ms, steady_capture_ms, inference_p50/p95_ms.
     - Writes benchmarks/results/live_smoke.json.

  2. --trial <bonafide|print|screen_photo|video_replay> --label <lighting_angle>
     - Interactive 45-frame PAI trial logging per-species SAR / bonafide FRR,
       Glance LIGHT vs HEAVY multi-frame decisions, and cold/prewarmed latency
       into benchmarks/results/live_pai_trials.json.
"""

from __future__ import annotations

import argparse
import json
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
    l2_normalize,
    preprocess_face_112,
    silent_face_crop,
    softmax_np,
)
from glance_pad import LivenessMode, MultiFrameGlanceEvaluator


def verify_usb_camera_pin(device: str = "/dev/video0", expected_vid: str = "32ac", expected_pid: str = "001c") -> dict[str, Any]:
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

    # Walk parent sysfs directories for idVendor / idProduct / serial
    cur = (sys_v4l / "device").resolve()
    vid = pid = serial = None
    for _ in range(6):
        if (cur / "idVendor").exists() and (cur / "idProduct").exists():
            vid = (cur / "idVendor").read_text().strip().lower()
            pid = (cur / "idProduct").read_text().strip().lower()
            serial = (cur / "serial").read_text().strip() if (cur / "serial").exists() else None
            break
        if cur.parent == cur:
            break
        cur = cur.parent

    if vid != expected_vid or pid != expected_pid:
        raise RuntimeError(f"Camera {device} USB pin mismatch: got {vid}:{pid}, expected {expected_vid}:{expected_pid}")
    return {
        "device": device,
        "driver": driver,
        "vendor_id": vid,
        "product_id": pid,
        "serial": serial,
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


def load_pipeline_runners() -> dict[str, Any]:
    sel_path = BENCH_DIR / "selection.json"
    if sel_path.exists():
        sel = json.loads(sel_path.read_text())
        det_name = sel["detector"]["model"]
        if not det_name.endswith(".onnx"):
            det_name += ".onnx"
        det_size = tuple(int(x) for x in sel["detector"].get("input_size", [480, 480]))
        rec_name = sel["recognizer"]["model"]
        if not rec_name.endswith(".onnx"):
            rec_name += ".onnx"
        rec_ch = sel["recognizer"].get("channel_order", "RGB")
        rec_norm = sel["recognizer"].get("norm", "arcface")
    else:
        det_name = "scrfd_2.5g_bnkps.onnx"
        det_size = (480, 480)
        rec_name = "w600k_r50.onnx"
        rec_ch = "RGB"
        rec_norm = "arcface"

    detector = FaceDetectorSCRFD(MODELS_DIR / det_name, det_thresh=0.5, input_size=det_size, num_threads=8, allow_spinning=False)
    recognizer = OrtModelRunner(MODELS_DIR / rec_name, intra_threads=5, allow_spinning=False)
    v2 = OrtModelRunner(MODELS_DIR / "2.7_80x80_MiniFASNetV2.onnx", intra_threads=3, allow_spinning=False)
    v1 = OrtModelRunner(MODELS_DIR / "4_0_0_80x80_MiniFASNetV1SE.onnx", intra_threads=3, allow_spinning=False)
    dino = OrtModelRunner(MODELS_DIR / "dinov2_liveness.onnx", intra_threads=3, allow_spinning=False)
    mobvit = OrtModelRunner(MODELS_DIR / "mobilevitv2_liveness.onnx", intra_threads=3, allow_spinning=False)

    # Warm up ONNX Runtime sessions once (matches daemon startup warmup)
    dummy_det = np.zeros((480, 640, 3), dtype=np.uint8)
    detector.detect_primary(dummy_det)
    recognizer.run(np.zeros((1, 3, 112, 112), dtype=np.float32))
    v2.run(np.zeros((1, 3, 80, 80), dtype=np.float32))
    v1.run(np.zeros((1, 3, 80, 80), dtype=np.float32))
    dino.run(np.zeros((1, 3, 112, 112), dtype=np.float32))
    mobvit.run(np.zeros((1, 3, 256, 256), dtype=np.float32))

    return {
        "det_name": det_name,
        "det_size": det_size,
        "rec_name": rec_name,
        "rec_ch": rec_ch,
        "rec_norm": rec_norm,
        "detector": detector,
        "recognizer": recognizer,
        "v2": v2,
        "v1": v1,
        "dino": dino,
        "mobvit": mobvit,
        "pool": ThreadPoolExecutor(max_workers=2),
    }


def infer_frame(frame_bgr: np.ndarray, pipe: dict[str, Any], pad_cfg: Optional[dict[str, Any]] = None) -> dict[str, Any]:
    t0 = time.perf_counter()
    det = pipe["detector"].detect_primary(frame_bgr)
    t_det = (time.perf_counter() - t0) * 1000.0
    if det is None:
        return {"face_detected": False, "det_ms": t_det, "total_inf_ms": t_det}

    bbox_xyxy, kps5 = det
    x1, y1, x2, y2 = [float(v) for v in bbox_xyxy[:4]]
    bbox_xywh = [max(0.0, x1), max(0.0, y1), max(4.0, x2 - x1), max(4.0, y2 - y1)]

    def run_rec() -> tuple[np.ndarray, float]:
        tr0 = time.perf_counter()
        aligned = align_face_112(frame_bgr, kps5)
        blob_rec = preprocess_face_112(aligned, channel_order=pipe["rec_ch"], norm=pipe["rec_norm"])
        emb_out = l2_normalize(pipe["recognizer"].run(blob_rec))[0]
        return emb_out, (time.perf_counter() - tr0) * 1000.0

    def run_pad() -> dict[str, Any]:
        tp0 = time.perf_counter()
        p27 = silent_face_crop(frame_bgr, bbox_xywh, scale=2.7, out_size=80)
        p40 = silent_face_crop(frame_bgr, bbox_xywh, scale=4.0, out_size=80)
        b27 = np.ascontiguousarray(np.transpose(p27.astype(np.float32), (2, 0, 1))[None, ...])
        b40 = np.ascontiguousarray(np.transpose(p40.astype(np.float32), (2, 0, 1))[None, ...])
        s_v2 = float(softmax_np(pipe["v2"].run(b27))[0][1])
        s_v1 = float(softmax_np(pipe["v1"].run(b40))[0][1])
        s_fast = 0.5 * s_v2 + 0.5 * s_v1

        mean = np.array([0.485, 0.456, 0.406], dtype=np.float32).reshape(1, 1, 3)
        std = np.array([0.229, 0.224, 0.225], dtype=np.float32).reshape(1, 1, 3)

        patch_d = silent_face_crop(frame_bgr, bbox_xywh, scale=1.2, out_size=112)
        patch_d = cv2.cvtColor(patch_d, cv2.COLOR_BGR2RGB).astype(np.float32) / 255.0
        b_dino = np.ascontiguousarray(np.transpose((patch_d - mean) / std, (2, 0, 1))[None, ...], dtype=np.float32)
        s_dino = float(softmax_np(pipe["dino"].run(b_dino))[0][0])

        patch_m = silent_face_crop(frame_bgr, bbox_xywh, scale=1.2, out_size=256)
        patch_m = cv2.cvtColor(patch_m, cv2.COLOR_BGR2RGB).astype(np.float32) / 255.0
        b_mob = np.ascontiguousarray(np.transpose((patch_m - mean) / std, (2, 0, 1))[None, ...], dtype=np.float32)
        s_mob = float(softmax_np(pipe["mobvit"].run(b_mob))[0][0])

        # Weights from selection.json (default 0.2/0.2/0.3/0.3 logit fusion)
        weights = {m["name"]: float(m["weight"]) for m in (pad_cfg or {}).get("models", [])}
        w_v2 = weights.get("2.7_80x80_MiniFASNetV2", 0.2)
        w_v1 = weights.get("4_0_0_80x80_MiniFASNetV1SE", 0.2)
        w_dino = weights.get("dinov2_liveness", 0.3)
        w_mob = weights.get("mobilevitv2_liveness", 0.3)
        if (pad_cfg or {}).get("score_space", "logit") == "logit":
            pad_score = (
                w_v2 * _prob_to_logit(s_v2)
                + w_v1 * _prob_to_logit(s_v1)
                + w_dino * _prob_to_logit(s_dino)
                + w_mob * _prob_to_logit(s_mob)
            )
        else:
            pad_score = w_v2 * s_v2 + w_v1 * s_v1 + w_dino * s_dino + w_mob * s_mob
        return {
            "s_v2": s_v2,
            "s_v1": s_v1,
            "s_fast": s_fast,
            "s_dino": s_dino,
            "s_mobvit": s_mob,
            "pad_score": pad_score,
            "pad_ms": (time.perf_counter() - tp0) * 1000.0,
        }

    f_rec = pipe["pool"].submit(run_rec)
    f_pad = pipe["pool"].submit(run_pad)
    emb, t_rec = f_rec.result()
    pad_res = f_pad.result()
    t_total = (time.perf_counter() - t0) * 1000.0

    return {
        "face_detected": True,
        "bbox_xywh": bbox_xywh,
        "kps5": kps5,
        "embedding_norm": float(np.linalg.norm(emb)),
        **pad_res,
        "det_ms": t_det,
        "rec_ms": t_rec,
        "total_inf_ms": t_total,
    }


def run_capture_frames(device: str = "/dev/video0", width: int = 640, height: int = 480, fps: int = 30, n_frames: int = 12) -> dict[str, Any]:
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


def cmd_smoke(device: str) -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    pin_info = verify_usb_camera_pin(device)
    cont_info = check_device_uncontended(device)
    if not cont_info["uncontended"]:
        raise RuntimeError(f"{device} is held by another process: {cont_info['holders']}")

    pipe = load_pipeline_runners()
    sel_path = BENCH_DIR / "selection.json"
    pad_cfg = json.loads(sel_path.read_text()).get("pad", {}) if sel_path.exists() else {}

    cap_res = run_capture_frames(device=device, width=640, height=480, fps=30, n_frames=12)
    frames = cap_res["frames"]

    # Also test inference latency on both captured frames and a real face sample (in case headless smoke sees empty room)
    inf_records = []
    gl_eval = MultiFrameGlanceEvaluator(mode=LivenessMode.LIGHT)
    for idx, frm in enumerate(frames):
        t_step0 = time.perf_counter()
        res = infer_frame(frm, pipe, pad_cfg)
        if res["face_detected"]:
            frm_rgb = cv2.cvtColor(frm, cv2.COLOR_BGR2RGB)
            res["glance_light"] = gl_eval.observe_frame(frm_rgb, res["bbox_xywh"], res["kps5"])
        res["step_ms"] = (time.perf_counter() - t_step0) * 1000.0
        res.pop("kps5", None)
        res.pop("bbox_xywh", None)
        inf_records.append(res)

    face_frames = [r for r in inf_records if r["face_detected"]]
    # If camera points at empty room/wall in automated smoke, also verify full face E2E inference using a real benchmark image
    e2e_fallback_sample = None
    if not face_frames:
        sample_candidates = list((BENCH_DIR / "assets" / "datasets" / "lfw").rglob("*.jpg"))
        if sample_candidates:
            samp = cv2.imread(str(sample_candidates[0]), cv2.IMREAD_COLOR)
            e2e_fallback_sample = infer_frame(samp, pipe, pad_cfg)
            e2e_fallback_sample.pop("kps5", None)
            e2e_fallback_sample.pop("bbox_xywh", None)

    steady_cap = np.array(cap_res["steady_capture_ms"], dtype=np.float64)
    steady_inf = np.array([r["total_inf_ms"] for r in inf_records[1:]], dtype=np.float64)

    # Verify camera fd is released after cap.release()
    post_cont = check_device_uncontended(device)

    out = {
        "mode": "smoke",
        "camera_pin": pin_info,
        "pre_open_contention": cont_info,
        "post_close_contention": post_cont,
        "pipeline": {
            "detector": pipe["det_name"],
            "recognizer": pipe["rec_name"],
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
        "cold_total_open_to_f1_decision_ms": round(
            cap_res["open_ms"] + cap_res["cold_f1_ms"] + inf_records[0]["total_inf_ms"], 2
        ),
        "prewarmed_3frame_decision_ms": round(
            float(np.sum(steady_cap[:3]) + np.sum(steady_inf[:3])), 2
        ),
        "frames": inf_records,
    }
    out_path = RESULTS_DIR / "live_smoke.json"
    out_path.write_text(json.dumps(out, indent=2))
    print(json.dumps({k: v for k, v in out.items() if k != "frames"}, indent=2))
    print(f"Saved {out_path}")


def cmd_trial(device: str, trial_type: str, label: str, n_frames: int) -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    pin_info = verify_usb_camera_pin(device)
    cont_info = check_device_uncontended(device)
    if not cont_info["uncontended"]:
        raise RuntimeError(f"{device} is held by another process: {cont_info['holders']}")

    pipe = load_pipeline_runners()
    sel_path = BENCH_DIR / "selection.json"
    pad_cfg = json.loads(sel_path.read_text()).get("pad", {}) if sel_path.exists() else {}
    pad_thresh = float(pad_cfg.get("threshold", 0.5))

    cap_res = run_capture_frames(device=device, width=640, height=480, fps=30, n_frames=n_frames)
    gl_light = MultiFrameGlanceEvaluator(mode=LivenessMode.LIGHT)
    gl_heavy = MultiFrameGlanceEvaluator(mode=LivenessMode.HEAVY)

    face_inf_ms = []
    pad_scores = []
    light_decisions = []
    heavy_decisions = []

    for frm in cap_res["frames"]:
        res = infer_frame(frm, pipe, pad_cfg)
        if not res["face_detected"]:
            continue
        face_inf_ms.append(res["total_inf_ms"])
        pad_scores.append(res["pad_score"])
        frm_rgb = cv2.cvtColor(frm, cv2.COLOR_BGR2RGB)
        light_decisions.append(gl_light.observe_frame(frm_rgb, res["bbox_xywh"], res["kps5"])["decision"])
        heavy_decisions.append(gl_heavy.observe_frame(frm_rgb, res["bbox_xywh"], res["kps5"])["decision"])

    mean_pad = float(np.mean(pad_scores)) if pad_scores else 0.0
    accepted_neural = (len(pad_scores) > 0) and (mean_pad >= pad_thresh)
    accepted_glance_light = ("confirmed" in light_decisions) and ("denied" not in light_decisions)
    accepted_glance_heavy = ("confirmed" in heavy_decisions) and ("denied" not in heavy_decisions)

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
        "mean_pad_score": round(mean_pad, 4),
        "pad_threshold": pad_thresh,
        "neural_accepted": accepted_neural,
        "glance_light_accepted": accepted_glance_light,
        "glance_heavy_accepted": accepted_glance_heavy,
    }

    trials_path = RESULTS_DIR / "live_pai_trials.json"
    existing = json.loads(trials_path.read_text()) if trials_path.exists() else {"trials": []}
    existing["trials"].append(trial_rec)
    trials_path.write_text(json.dumps(existing, indent=2))
    print(json.dumps(trial_rec, indent=2))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--device", default="/dev/video0")
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--trial", choices=["bonafide", "print", "screen_photo", "video_replay"])
    parser.add_argument("--label", default="default")
    parser.add_argument("--frames", type=int, default=45)
    args = parser.parse_args()

    if args.smoke:
        cmd_smoke(args.device)
    elif args.trial:
        cmd_trial(args.device, args.trial, args.label, args.frames)
    else:
        parser.error("Specify --smoke or --trial <species>")


if __name__ == "__main__":
    main()
