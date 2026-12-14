"""Live webcam E2E sanity check for Miru Ensemble C (ConvNeXt-Tiny-FT + DINOv2-Small-FT + MiniFASNetV2 + V1SE).

Uses exact Miru production preprocessing:
  - SCRFD primary face detection
  - MiniFASNetV2 (scale=2.7, 80x80 BGR [0,255], live_idx=1, w=0.10)
  - MiniFASNetV1SE (scale=4.0, 80x80 BGR [0,255], live_idx=1, w=0.10)
  - ConvNeXt-Tiny-FT INT8 (scale=1.2, 224x224 RGB norm=half, live_idx=0, w=0.40)
  - DINOv2-Small-FT INT8 (scale=1.2, 224x224 RGB norm=half, live_idx=0, w=0.40)
  - Locked val_m threshold = +2.09 (logit space), fast seq + heavy parallel (4 threads, allow_spinning=False)
"""

from __future__ import annotations

import argparse
import importlib.util
import sys
import time
import types
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import cv2
import numpy as np

BENCH_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(BENCH_DIR))
_bench_venv_sp = BENCH_DIR / ".venv/lib/python3.12/site-packages"
if _bench_venv_sp.is_dir() and str(_bench_venv_sp) not in sys.path:
    sys.path.append(str(_bench_venv_sp))

_missing_roots = {r for r in ("openvino", "insightface") if r not in sys.modules and importlib.util.find_spec(r) is None}
for _opt_mod in ("openvino", "insightface", "insightface.model_zoo", "insightface.model_zoo.scrfd"):
    if _opt_mod.split(".")[0] in _missing_roots and _opt_mod not in sys.modules:
        _m = types.ModuleType(_opt_mod)
        if _opt_mod.endswith(".scrfd"):
            _m.SCRFD = object  # type: ignore[attr-defined]
        sys.modules[_opt_mod] = _m

from common_vision import (  # noqa: E402
    MODELS_DIR,
    RESULTS_DIR,
    FaceDetectorSCRFD,
    OrtModelRunner,
    silent_face_crop,
    softmax_np,
)


def to_logit(p: float) -> float:
    pc = float(np.clip(p, 1e-6, 1.0 - 1e-6))
    return float(np.log(pc / (1.0 - pc)))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--convnext", type=Path, default=MODELS_DIR / "convnext_tiny_liveness.onnx")
    ap.add_argument("--dinov2", type=Path, default=MODELS_DIR / "dinov2_small_liveness.onnx")
    ap.add_argument("--threshold", type=float, default=2.09)
    ap.add_argument("--device", type=int, default=0)
    ap.add_argument("--frames", type=int, default=12)
    ap.add_argument("--interval", type=float, default=0.35)
    args = ap.parse_args()

    detector = FaceDetectorSCRFD(MODELS_DIR / "scrfd_2.5g_bnkps.onnx", det_thresh=0.5, input_size=(640, 640), num_threads=4)
    r_v2 = OrtModelRunner(MODELS_DIR / "2.7_80x80_MiniFASNetV2.onnx", intra_threads=4, allow_spinning=False)
    r_v1 = OrtModelRunner(MODELS_DIR / "4_0_0_80x80_MiniFASNetV1SE.onnx", intra_threads=4, allow_spinning=False)
    r_conv = OrtModelRunner(args.convnext, intra_threads=4, allow_spinning=False)
    r_dino = OrtModelRunner(args.dinov2, intra_threads=4, allow_spinning=False)

    cap = cv2.VideoCapture(args.device, cv2.CAP_V4L2)
    cap.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
    cap.set(cv2.CAP_PROP_FRAME_WIDTH, 1920)
    cap.set(cv2.CAP_PROP_FRAME_HEIGHT, 1080)
    if not cap.isOpened():
        raise RuntimeError(f"Failed to open /dev/video{args.device}")

    actual_w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    actual_h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    for _ in range(10):
        cap.read()

    print(f"Camera: /dev/video{args.device} ({actual_w}x{actual_h} MJPG) | Ensemble C threshold={args.threshold:+.2f}")
    print(f"{'Frm':>3s} | {'FacePx':>9s} | {'p_conv':>6s} | {'p_dino':>6s} | {'p_v2':>6s} | {'p_v1':>6s} | {'FusedL':>7s} | {'p_eff':>6s} | {'PAD ms':>6s} | Decision")
    print("-" * 92)

    fused_list: list[float] = []
    conv_list: list[float] = []
    dino_list: list[float] = []
    ms_list: list[float] = []

    with ThreadPoolExecutor(max_workers=2) as pool:
        try:
            for i in range(1, args.frames + 1):
                ok, frame = cap.read()
                if not ok or frame is None:
                    print(f"{i:3d} | read failed")
                    continue
                det = detector.detect_primary(frame)
                if det is None:
                    print(f"{i:3d} |   NO_FACE |")
                    time.sleep(args.interval)
                    continue
                bbox_xyxy, _ = det
                x1, y1, x2, y2 = [float(v) for v in bbox_xyxy[:4]]
                bw, bh = max(4.0, x2 - x1), max(4.0, y2 - y1)
                bbox = [max(0.0, x1), max(0.0, y1), bw, bh]

                b_v2 = np.ascontiguousarray(np.transpose(silent_face_crop(frame, bbox, 2.7, 80).astype(np.float32), (2, 0, 1))[None, ...])
                b_v1 = np.ascontiguousarray(np.transpose(silent_face_crop(frame, bbox, 4.0, 80).astype(np.float32), (2, 0, 1))[None, ...])
                p224 = cv2.cvtColor(silent_face_crop(frame, bbox, 1.2, 224), cv2.COLOR_BGR2RGB).astype(np.float32) / 255.0
                b_224 = np.ascontiguousarray(np.transpose((p224 - 0.5) / 0.5, (2, 0, 1))[None, ...], dtype=np.float32)

                t0 = time.perf_counter()
                o_v2 = r_v2.run(b_v2)
                o_v1 = r_v1.run(b_v1)
                f_c = pool.submit(r_conv.run, b_224)
                f_d = pool.submit(r_dino.run, b_224)
                o_conv = f_c.result()
                o_dino = f_d.result()
                dt_ms = (time.perf_counter() - t0) * 1000.0

                p_v2 = float(softmax_np(o_v2, axis=1)[0, 1])
                p_v1 = float(softmax_np(o_v1, axis=1)[0, 1])
                p_conv = float(softmax_np(o_conv, axis=1)[0, 0])
                p_dino = float(softmax_np(o_dino, axis=1)[0, 0])
                fused = 0.40 * to_logit(p_conv) + 0.40 * to_logit(p_dino) + 0.10 * to_logit(p_v2) + 0.10 * to_logit(p_v1)
                p_eff = 1.0 / (1.0 + np.exp(-np.clip(fused, -20.0, 20.0)))
                dec = "LIVE" if fused >= args.threshold else "SPOOF"

                fused_list.append(fused)
                conv_list.append(p_conv)
                dino_list.append(p_dino)
                ms_list.append(dt_ms)
                print(
                    f"{i:3d} | {int(bw):4d}x{int(bh):<4d} | {p_conv:6.4f} | {p_dino:6.4f} | {p_v2:6.4f} | {p_v1:6.4f} | "
                    f"{fused:+7.3f} | {p_eff:6.4f} | {dt_ms:6.2f} | {dec}",
                    flush=True,
                )
                if i < args.frames:
                    time.sleep(args.interval)
        finally:
            cap.release()

    if fused_list:
        print("-" * 92)
        print(
            f"Summary ({len(fused_list)} frames): "
            f"p_conv med={np.median(conv_list):.4f} | p_dino med={np.median(dino_list):.4f} | "
            f"fused logit med={np.median(fused_list):+.3f} (min={np.min(fused_list):+.3f}, max={np.max(fused_list):+.3f}) | "
            f"PAD CPU p50={np.median(ms_list):.2f} ms"
        )


if __name__ == "__main__":
    main()
