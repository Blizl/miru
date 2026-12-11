"""Shared vision, ONNX Runtime / OpenVINO inference, alignment, and metrics helpers."""

from __future__ import annotations

import math
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Optional, Sequence

import cv2
import numpy as np
import onnxruntime as ort
import openvino as ov
from insightface.model_zoo.scrfd import SCRFD
from scipy.stats import beta as beta_dist

BENCH_DIR = Path(__file__).resolve().parent
ASSETS_DIR = BENCH_DIR / "assets"
MODELS_DIR = ASSETS_DIR / "models"
DATASETS_DIR = ASSETS_DIR / "datasets"
RESULTS_DIR = BENCH_DIR / "results"

# Canonical ArcFace 5-point destination template for 112x112 crop
ARCFACE_TEMPLATE = np.array(
    [
        [38.2946, 51.6963],
        [73.5318, 51.5014],
        [56.0252, 71.7366],
        [41.5493, 92.3655],
        [70.7299, 92.2041],
    ],
    dtype=np.float32,
)


def solve_similarity_transform(src: np.ndarray, dst: np.ndarray) -> Optional[np.ndarray]:
    src = np.asarray(src, dtype=np.float64).reshape(-1, 2)
    dst = np.asarray(dst, dtype=np.float64).reshape(-1, 2)
    if len(src) != len(dst) or len(src) < 2:
        return None
    src_mean = src.mean(axis=0)
    dst_mean = dst.mean(axis=0)
    p = src - src_mean
    q = dst - dst_mean
    num_r = float(np.sum(q[:, 0] * p[:, 0] + q[:, 1] * p[:, 1]))
    num_i = float(np.sum(q[:, 1] * p[:, 0] - q[:, 0] * p[:, 1]))
    den = float(np.sum(p[:, 0] ** 2 + p[:, 1] ** 2))
    if den <= 1e-12:
        return None
    sc = num_r / den
    ss = num_i / den
    a, b, c, d = sc, ss, -ss, sc
    tx = dst_mean[0] - (a * src_mean[0] + c * src_mean[1])
    ty = dst_mean[1] - (b * src_mean[0] + d * src_mean[1])
    return np.array([[a, c, tx], [b, d, ty]], dtype=np.float64)


def align_face_112(image_bgr: np.ndarray, kps5: np.ndarray) -> Optional[np.ndarray]:
    mat = solve_similarity_transform(kps5, ARCFACE_TEMPLATE)
    if mat is None:
        return None
    return cv2.warpAffine(image_bgr, mat, (112, 112), flags=cv2.INTER_LINEAR, borderValue=0)


def silent_face_crop(image_bgr: np.ndarray, bbox_xywh: Sequence[float], scale: float, out_size: int = 80) -> np.ndarray:
    """Exact port of Silent-Face-Anti-Spoofing `CropImage.crop()`."""
    src_h, src_w = image_bgr.shape[:2]
    x, y, box_w, box_h = [float(v) for v in bbox_xywh]
    box_w = max(box_w, 1.0)
    box_h = max(box_h, 1.0)
    eff_scale = min((src_h - 1) / box_h, min((src_w - 1) / box_w, scale))
    new_w = box_w * eff_scale
    new_h = box_h * eff_scale
    cx = box_w / 2.0 + x
    cy = box_h / 2.0 + y
    x1 = cx - new_w / 2.0
    y1 = cy - new_h / 2.0
    x2 = cx + new_w / 2.0
    y2 = cy + new_h / 2.0
    if x1 < 0:
        x2 -= x1
        x1 = 0.0
    if y1 < 0:
        y2 -= y1
        y1 = 0.0
    if x2 > src_w - 1:
        x1 -= x2 - (src_w - 1)
        x2 = float(src_w - 1)
    if y2 > src_h - 1:
        y1 -= y2 - (src_h - 1)
        y2 = float(src_h - 1)
    ix1, iy1 = max(0, int(x1)), max(0, int(y1))
    ix2, iy2 = min(src_w - 1, int(x2)), min(src_h - 1, int(y2))
    patch = image_bgr[iy1 : iy2 + 1, ix1 : ix2 + 1]
    if patch.size == 0:
        return cv2.resize(image_bgr, (out_size, out_size))
    return cv2.resize(patch, (out_size, out_size))


class FaceDetectorSCRFD:
    def __init__(self, model_path: Path, det_thresh: float = 0.5, input_size: tuple[int, int] = (640, 640), num_threads: int = 0, allow_spinning: bool = False):
        so = ort.SessionOptions()
        so.log_severity_level = 3
        so.intra_op_num_threads = num_threads
        so.inter_op_num_threads = 1
        so.add_session_config_entry("session.intra_op.allow_spinning", "1" if allow_spinning else "0")
        sess = ort.InferenceSession(str(model_path), sess_options=so, providers=["CPUExecutionProvider"])
        self.det = SCRFD(model_file=str(model_path), session=sess, static_shape_sessions=True)
        self.det.prepare(-1, det_thresh=det_thresh, input_size=input_size)
        self.input_size = input_size

    def detect_primary(self, image_bgr: np.ndarray) -> Optional[tuple[np.ndarray, np.ndarray]]:
        """Return (bbox_xyxy_score [5], kps5 [5,2]) for the largest centered face, or None.
        If direct detection misses (e.g. tight pre-cropped face images), retries once with
        a 45% replicated border at the same strict confidence threshold (no noisy 0.2 fallback).
        """
        bboxes, kpss = self.det.detect(image_bgr, input_size=self.input_size, max_num=1, metric="default")
        if bboxes is not None and len(bboxes) > 0:
            return bboxes[0], kpss[0]

        h, w = image_bgr.shape[:2]
        pad = int(0.45 * max(h, w))
        if pad > 0:
            im_pad = cv2.copyMakeBorder(image_bgr, pad, pad, pad, pad, cv2.BORDER_REPLICATE)
            bboxes, kpss = self.det.detect(im_pad, input_size=self.input_size, max_num=1, metric="default")
            if bboxes is not None and len(bboxes) > 0:
                b = bboxes[0].copy()
                k = kpss[0].copy()
                b[0] -= pad; b[1] -= pad; b[2] -= pad; b[3] -= pad
                k[:, 0] -= pad; k[:, 1] -= pad
                return b, k
        return None


class OrtModelRunner:
    def __init__(self, model_path: Path, intra_threads: int = 0, allow_spinning: bool = False):
        so = ort.SessionOptions()
        so.log_severity_level = 3
        so.intra_op_num_threads = intra_threads
        so.inter_op_num_threads = 1
        so.add_session_config_entry("session.intra_op.allow_spinning", "1" if allow_spinning else "0")
        so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        self.sess = ort.InferenceSession(str(model_path), sess_options=so, providers=["CPUExecutionProvider"])
        self.input_name = self.sess.get_inputs()[0].name
        self.output_names = [o.name for o in self.sess.get_outputs()]

    def run(self, blob: np.ndarray) -> np.ndarray:
        return self.sess.run(self.output_names, {self.input_name: blob})[0]


class OpenVinoModelRunner:
    def __init__(self, model_path: Path, device: str = "CPU", static_shape: Optional[tuple[int, ...]] = None, hint: str = "LATENCY"):
        core = ov.Core()
        model = core.read_model(str(model_path))
        if static_shape is not None:
            model.reshape({model.inputs[0].any_name: list(static_shape)})
        self.compiled = core.compile_model(model, device, {"PERFORMANCE_HINT": hint})
        self.input_port = self.compiled.inputs[0]
        self.output_port = self.compiled.outputs[0]

    def run(self, blob: np.ndarray) -> np.ndarray:
        res = self.compiled({self.input_port: blob})
        return np.asarray(res[self.output_port])


def run_batched_ov(model_path: Path, blobs: np.ndarray, batch_size: int = 64) -> np.ndarray:
    """Fast OpenVINO CPU batch inference using LATENCY hint (all physical cores per batch)."""
    core = ov.Core()
    model = core.read_model(str(model_path))
    n = len(blobs)
    c, h, w = blobs.shape[1:]
    model.reshape({model.inputs[0].any_name: [batch_size, c, h, w]})
    compiled = core.compile_model(model, "CPU", {"PERFORMANCE_HINT": "LATENCY"})
    in_port = compiled.inputs[0]
    out_port = compiled.outputs[0]
    out_dim = out_port.shape[-1]
    results = np.empty((n, out_dim), dtype=np.float32)

    for start in range(0, n, batch_size):
        end = min(start + batch_size, n)
        chunk = blobs[start:end]
        valid = len(chunk)
        if valid < batch_size:
            pad = np.zeros((batch_size - valid, c, h, w), dtype=np.float32)
            chunk = np.concatenate([chunk, pad], axis=0)
        res = compiled({in_port: chunk})
        results[start:end] = np.asarray(res[out_port])[:valid]
    return results


def preprocess_face_112(crop_bgr: np.ndarray, channel_order: str = "RGB", norm: str = "arcface") -> np.ndarray:
    """Convert 112x112 BGR uint8 crop to NCHW float32 tensor."""
    img = cv2.cvtColor(crop_bgr, cv2.COLOR_BGR2RGB) if channel_order.upper() == "RGB" else crop_bgr
    arr = img.astype(np.float32)
    if norm == "arcface":
        arr = (arr - 127.5) / 127.5
    elif norm == "adaface":
        arr = (arr / 255.0 - 0.5) / 0.5
    else:
        raise ValueError(f"Unknown norm: {norm}")
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1))[None, ...], dtype=np.float32)


def l2_normalize(vecs: np.ndarray, axis: int = -1) -> np.ndarray:
    norms = np.linalg.norm(vecs, axis=axis, keepdims=True)
    norms = np.maximum(norms, 1e-12)
    return (vecs / norms).astype(np.float32)


def clopper_pearson_upper(k: int, n: int, alpha: float = 0.05) -> float:
    """One-sided (1 - alpha) Clopper-Pearson upper confidence bound on Binomial proportion."""
    if n <= 0:
        return 1.0
    if k >= n:
        return 1.0
    return float(beta_dist.ppf(1.0 - alpha, k + 1, n - k))


def softmax_np(logits: np.ndarray, axis: int = -1) -> np.ndarray:
    m = np.max(logits, axis=axis, keepdims=True)
    e = np.exp(logits - m)
    return e / np.sum(e, axis=axis, keepdims=True)


def benchmark_latency_ms(fn, sample_input: np.ndarray, warmup: int = 10, iters: int = 100) -> dict[str, float]:
    for _ in range(warmup):
        fn(sample_input)
    times = []
    for _ in range(iters):
        t0 = time.perf_counter()
        fn(sample_input)
        times.append((time.perf_counter() - t0) * 1000.0)
    arr = np.array(times, dtype=np.float64)
    return {
        "p50_ms": float(np.percentile(arr, 50)),
        "p95_ms": float(np.percentile(arr, 95)),
        "mean_ms": float(np.mean(arr)),
    }
