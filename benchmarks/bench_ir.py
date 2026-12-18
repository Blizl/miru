"""Real 850nm NIR Baseline Benchmark for Miru on EricJaebeom/CBSR-NIR-Face.

Measures on strictly held-out CBSR-NIR-Face subjects (60% train / 20% val / 20% test, seed=42):
  1. SCRFD-2.5G face detection rate (production 480x480, det_thresh=0.5).
  2. ArcFace w600k_r50 genuine vs imposter cosine similarity distributions:
     - 1:1 pairwise AND 5-frame enrollment centroid (matching Miru's `centroid` strategy)
     - FRR, FAR, and Clopper-Pearson 95% FAR upper bound at tau=0.45 and sweep thresholds.
  3. OCEC-M eyes-open + 5-landmark head-pose attention gate pass rate (exact parity with
     crates/face-core/src/attention.rs: 0.40*d x 0.18*d eye crops, 40x24 RGB [0,1], thr=0.50),
     including glasses (`-g`) vs no-glasses breakdown.
  4. Miru's current 4-model RGB PAD ensemble on real 850nm NIR live faces (proving why a
     dedicated IR PAD model is required).
  5. Optional evaluation of a dedicated IR PAD ONNX model alongside the RGB baseline.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any, Optional

import cv2
import numpy as np
from sklearn.metrics import roc_auc_score, roc_curve
from tqdm import tqdm

BENCH_DIR = Path(__file__).resolve().parent
REPO_ROOT = BENCH_DIR.parent
REPO_MODELS_DIR = REPO_ROOT / "models"
sys.path.insert(0, str(BENCH_DIR))

from common_vision import (  # noqa: E402
    FaceDetectorSCRFD,
    OrtModelRunner,
    align_face_112,
    clopper_pearson_upper,
    l2_normalize,
    preprocess_face_112,
    silent_face_crop,
    softmax_np,
)

CBSR_FNAME_RE = re.compile(r"^(\d{4})-\d{2}-[a-z](-g)?\.bmp$", re.IGNORECASE)

ATTENTION_CFG = {
    "eye_open_threshold": 0.50,
    "max_yaw_ratio": 0.30,
    "min_pitch_ratio": 0.22,
    "max_pitch_ratio": 0.78,
    "max_roll_deg": 25.0,
}

RGB_PAD_SPECS = [
    {
        "key": "minifasnet_v2",
        "filename": "2.7_80x80_MiniFASNetV2.onnx",
        "scale": 2.7,
        "size": 80,
        "channel_order": "BGR",
        "norm": "raw_0_255",
        "live_index": 1,
        "weight": 0.10,
    },
    {
        "key": "minifasnet_v1se",
        "filename": "4_0_0_80x80_MiniFASNetV1SE.onnx",
        "scale": 4.0,
        "size": 80,
        "channel_order": "BGR",
        "norm": "raw_0_255",
        "live_index": 1,
        "weight": 0.10,
    },
    {
        "key": "convnext_tiny_rgb",
        "filename": "convnext_tiny_liveness.onnx",
        "scale": 1.2,
        "size": 224,
        "channel_order": "RGB",
        "norm": "half",
        "live_index": 0,
        "weight": 0.40,
    },
    {
        "key": "dinov2_small_rgb",
        "filename": "dinov2_small_liveness.onnx",
        "scale": 1.2,
        "size": 224,
        "channel_order": "RGB",
        "norm": "half",
        "live_index": 0,
        "weight": 0.40,
    },
]
RGB_PAD_THRESHOLD = 2.09


def to_logit(p: np.ndarray) -> np.ndarray:
    pc = np.clip(p, 1e-6, 1.0 - 1e-6)
    return np.log(pc / (1.0 - pc))


def build_cbsr_nir_splits(cbsr_dir: Path, seed: int = 42) -> dict[str, Any]:
    """Deterministically split CBSR-NIR-Face by SUBJECT ID: 60% train / 20% val / 20% test."""
    bmps = sorted(cbsr_dir.rglob("*.bmp"))
    if not bmps:
        raise FileNotFoundError(f"No .bmp files found under {cbsr_dir}")

    by_subj: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for p in bmps:
        m = CBSR_FNAME_RE.match(p.name)
        if not m:
            raise ValueError(f"Unexpected CBSR-NIR-Face filename format: {p.name}")
        subj = f"cbsr_{m.group(1)}"
        has_glasses = bool(m.group(2))
        by_subj[subj].append({
            "abs_path": str(p),
            "fname": p.name,
            "subject_id": subj,
            "has_glasses": has_glasses,
        })

    subjs = sorted(by_subj.keys())
    rng = np.random.default_rng(seed)
    perm = rng.permutation(len(subjs))
    n_total = len(subjs)
    n_train = int(round(0.60 * n_total))
    n_val = int(round(0.20 * n_total))

    train_subjs = {subjs[i] for i in perm[:n_train]}
    val_subjs = {subjs[i] for i in perm[n_train : n_train + n_val]}
    test_subjs = {subjs[i] for i in perm[n_train + n_val :]}

    assert train_subjs.isdisjoint(val_subjs), "Overlap between train and val subjects!"
    assert train_subjs.isdisjoint(test_subjs), "Overlap between train and test subjects!"
    assert val_subjs.isdisjoint(test_subjs), "Overlap between val and test subjects!"
    assert len(train_subjs) + len(val_subjs) + len(test_subjs) == n_total

    records_by_split: dict[str, list[dict[str, Any]]] = {"train": [], "val": [], "test": []}
    for subj in subjs:
        sp = "train" if subj in train_subjs else ("val" if subj in val_subjs else "test")
        for rec in by_subj[subj]:
            r = dict(rec)
            r["split"] = sp
            records_by_split[sp].append(r)

    return {
        "seed": seed,
        "total_images": len(bmps),
        "total_subjects": n_total,
        "subject_counts": {
            "train": len(train_subjs),
            "val": len(val_subjs),
            "test": len(test_subjs),
        },
        "image_counts": {k: len(v) for k, v in records_by_split.items()},
        "subjects_by_split": {
            "train": sorted(train_subjs),
            "val": sorted(val_subjs),
            "test": sorted(test_subjs),
        },
        "records_by_split": records_by_split,
    }


def check_head_pose_exact(kps5: np.ndarray) -> dict[str, Any]:
    """Exact port of crates/face-core/src/attention.rs::check_head_pose."""
    pts = np.asarray(kps5, dtype=np.float64).reshape(5, 2)
    le, re, nose, lm, rm = pts[0], pts[1], pts[2], pts[3], pts[4]
    dx = float(re[0] - le[0])
    dy = float(re[1] - le[1])
    inter_ocular = math.hypot(dx, dy)
    if not math.isfinite(inter_ocular) or inter_ocular < 12.0:
        return {"facing_screen": False, "reason": "degenerate_landmarks", "inter_ocular_px": inter_ocular}

    ux = np.array([dx / inter_ocular, dy / inter_ocular], dtype=np.float64)
    uy = np.array([-ux[1], ux[0]], dtype=np.float64)
    roll_deg = math.degrees(math.atan2(dy, dx))
    eye_mid = 0.5 * (le + re)
    mouth_mid = 0.5 * (lm + rm)
    eye_to_mouth = float(np.dot(mouth_mid - eye_mid, uy))
    if not math.isfinite(eye_to_mouth) or eye_to_mouth < 12.0:
        return {"facing_screen": False, "reason": "degenerate_landmarks", "inter_ocular_px": inter_ocular}

    yaw_ratio = float(np.dot(nose - eye_mid, ux) / inter_ocular)
    pitch_ratio = float(np.dot(nose - eye_mid, uy) / eye_to_mouth)
    facing = (
        abs(yaw_ratio) <= ATTENTION_CFG["max_yaw_ratio"]
        and ATTENTION_CFG["min_pitch_ratio"] <= pitch_ratio <= ATTENTION_CFG["max_pitch_ratio"]
        and abs(roll_deg) <= ATTENTION_CFG["max_roll_deg"]
    )
    return {
        "facing_screen": bool(facing),
        "reason": None if facing else "pose_averted",
        "yaw_ratio": yaw_ratio,
        "pitch_ratio": pitch_ratio,
        "roll_deg": roll_deg,
        "inter_ocular_px": inter_ocular,
    }


def extract_eye_crop_exact(frame_rgb: np.ndarray, kps5: np.ndarray, eye_idx: int) -> Optional[np.ndarray]:
    """Exact port of crates/face-core/src/attention.rs::extract_eye_crop_nchw_rgb (0.40*d x 0.18*d)."""
    pts = np.asarray(kps5, dtype=np.float64).reshape(5, 2)
    le, re = pts[0], pts[1]
    dx = float(re[0] - le[0])
    dy = float(re[1] - le[1])
    d = math.hypot(dx, dy)
    if not math.isfinite(d) or d < 12.0:
        return None
    ux = np.array([dx / d, dy / d], dtype=np.float64)
    uy = np.array([-ux[1], ux[0]], dtype=np.float64)
    crop_w = 0.40 * d
    crop_h = 0.18 * d
    center = pts[eye_idx]
    out_w, out_h = 40, 24
    nx = (np.arange(out_w, dtype=np.float32) + 0.5) / float(out_w) - 0.5
    ny = (np.arange(out_h, dtype=np.float32) + 0.5) / float(out_h) - 0.5
    gx, gy = np.meshgrid(nx * crop_w, ny * crop_h)
    map_x = (float(center[0]) + gx * float(ux[0]) + gy * float(uy[0])).astype(np.float32)
    map_y = (float(center[1]) + gx * float(ux[1]) + gy * float(uy[1])).astype(np.float32)
    patch = cv2.remap(
        frame_rgb,
        map_x,
        map_y,
        interpolation=cv2.INTER_LINEAR,
        borderMode=cv2.BORDER_REPLICATE,
    )
    arr = np.clip(patch.astype(np.float32) / 255.0, 0.0, 1.0)
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1))[None, ...], dtype=np.float32)


def preprocess_pad_crop(img_bgr: np.ndarray, bbox_xywh: list[float], spec: dict[str, Any]) -> np.ndarray:
    patch = silent_face_crop(img_bgr, bbox_xywh, scale=float(spec["scale"]), out_size=int(spec["size"]))
    if spec["channel_order"] == "RGB":
        patch = cv2.cvtColor(patch, cv2.COLOR_BGR2RGB)
    arr = patch.astype(np.float32)
    if spec["norm"] == "half":
        arr = (arr / 255.0 - 0.5) / 0.5
    elif spec["norm"] == "raw_0_255":
        pass
    else:
        raise ValueError(f"Unknown norm: {spec['norm']}")
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1)), dtype=np.float32)


def dist_stats(arr: np.ndarray) -> dict[str, float]:
    if len(arr) == 0:
        return {}
    return {
        "n": int(len(arr)),
        "mean": round(float(np.mean(arr)), 5),
        "std": round(float(np.std(arr)), 5),
        "min": round(float(np.min(arr)), 5),
        "p01": round(float(np.percentile(arr, 1)), 5),
        "p05": round(float(np.percentile(arr, 5)), 5),
        "p10": round(float(np.percentile(arr, 10)), 5),
        "median": round(float(np.median(arr)), 5),
        "p95": round(float(np.percentile(arr, 95)), 5),
        "p99": round(float(np.percentile(arr, 99)), 5),
        "p99_9": round(float(np.percentile(arr, 99.9)), 5),
        "max": round(float(np.max(arr)), 5),
    }


def compute_verification_metrics(
    gen: np.ndarray,
    imp: np.ndarray,
    thresholds: list[float],
) -> dict[str, Any]:
    y_true = np.concatenate([np.ones(len(gen), dtype=np.int32), np.zeros(len(imp), dtype=np.int32)])
    y_score = np.concatenate([gen, imp])
    auc = float(roc_auc_score(y_true, y_score))
    fpr, tpr, roc_ths = roc_curve(y_true, y_score)
    fnr = 1.0 - tpr
    eer_idx = int(np.argmin(np.abs(fpr - fnr)))
    eer = float(0.5 * (fpr[eer_idx] + fnr[eer_idx]))
    eer_th = float(roc_ths[eer_idx])

    sweep = {}
    for tau in thresholds:
        fn = int(np.sum(gen < tau))
        fp = int(np.sum(imp >= tau))
        frr = fn / max(len(gen), 1)
        far = fp / max(len(imp), 1)
        far_u95 = clopper_pearson_upper(fp, len(imp), alpha=0.05)
        sweep[f"{tau:.2f}"] = {
            "tau": tau,
            "frr": round(frr, 6),
            "fn": fn,
            "n_gen": int(len(gen)),
            "far": round(far, 7),
            "fp": fp,
            "n_imp": int(len(imp)),
            "far_upper_95": far_u95,
        }

    return {
        "genuine": dist_stats(gen),
        "imposter": dist_stats(imp),
        "auc": round(auc, 6),
        "eer": round(eer, 6),
        "eer_threshold": round(eer_th, 5),
        "at_0_45": sweep["0.45"],
        "threshold_sweep": sweep,
    }


def evaluate_arcface_split(embeddings: np.ndarray, subjects: list[str]) -> dict[str, Any]:
    """Compute both 1:1 pairwise and 5-frame enrollment centroid verification metrics."""
    n = len(embeddings)
    sim = embeddings @ embeddings.T
    subj_arr = np.array(subjects, dtype=object)

    # 1:1 all unordered pairs (i < j)
    iu, ju = np.triu_indices(n, k=1)
    same = subj_arr[iu] == subj_arr[ju]
    gen_1v1 = sim[iu[same], ju[same]]
    imp_1v1 = sim[iu[~same], ju[~same]]

    # 5-frame enrollment centroid matching Miru's production `centroid` strategy
    by_subj: dict[str, list[int]] = defaultdict(list)
    for idx, s in enumerate(subjects):
        by_subj[s].append(idx)

    enroll_k = 5
    centroids = []
    centroid_subjs = []
    probe_indices = []
    probe_subjs = []
    for s in sorted(by_subj.keys()):
        idxs = by_subj[s]
        if len(idxs) <= enroll_k:
            continue
        c = l2_normalize(embeddings[idxs[:enroll_k]].mean(axis=0, keepdims=True))[0]
        centroids.append(c)
        centroid_subjs.append(s)
        for pi in idxs[enroll_k:]:
            probe_indices.append(pi)
            probe_subjs.append(s)

    thresholds = [0.30, 0.35, 0.38, 0.40, 0.42, 0.45, 0.48, 0.50]
    out: dict[str, Any] = {
        "n_embeddings": n,
        "n_subjects": len(by_subj),
        "pairwise_1v1": compute_verification_metrics(gen_1v1, imp_1v1, thresholds),
    }

    if centroids and probe_indices:
        C = np.vstack(centroids)
        P = embeddings[probe_indices]
        csim = P @ C.T  # [n_probes, n_centroids]
        p_s = np.array(probe_subjs, dtype=object)[:, None]
        c_s = np.array(centroid_subjs, dtype=object)[None, :]
        same_c = p_s == c_s
        gen_c = csim[same_c]
        imp_c = csim[~same_c]
        out["centroid_5frame"] = compute_verification_metrics(gen_c, imp_c, thresholds)

    return out


def summarize_subset(
    indices: list[int],
    records: list[dict[str, Any]],
    det_direct: np.ndarray,
    det_primary: np.ndarray,
    det_scores: np.ndarray,
    embeddings: list[Optional[np.ndarray]],
    pose_ok: np.ndarray,
    eyes_open: np.ndarray,
    left_eye_p: np.ndarray,
    right_eye_p: np.ndarray,
    pad_probs: dict[str, np.ndarray],
    ir_pad_logits: Optional[np.ndarray],
    ir_threshold: Optional[float],
) -> dict[str, Any]:
    idx = np.array(indices, dtype=np.int64)
    n = len(idx)
    det_m = det_primary[idx]
    n_det = int(np.sum(det_m))
    n_dir = int(np.sum(det_direct[idx]))
    det_idx = idx[det_m]

    # ArcFace on detected faces
    valid_emb = []
    valid_subjs = []
    for i in det_idx:
        if embeddings[i] is not None:
            valid_emb.append(embeddings[i])
            valid_subjs.append(records[i]["subject_id"])
    arcface_res = evaluate_arcface_split(np.vstack(valid_emb), valid_subjs) if valid_emb else {}

    # OCEC-M & Head Pose on detected faces
    pose_det = pose_ok[det_idx]
    eyes_det = eyes_open[det_idx]
    min_eye_det = np.minimum(left_eye_p[det_idx], right_eye_p[det_idx])
    glasses_det = np.array([records[i]["has_glasses"] for i in det_idx], dtype=bool)
    full_att_det = pose_det & eyes_det

    def eye_pass_rate(mask: np.ndarray) -> Optional[float]:
        return round(float(np.mean(eyes_det[mask])), 5) if np.any(mask) else None

    att_res = {
        "n_detected": n_det,
        "head_pose_pass_rate": round(float(np.mean(pose_det)), 5) if n_det else 0.0,
        "ocec_eyes_open_pass_rate_all_detected": round(float(np.mean(eyes_det)), 5) if n_det else 0.0,
        "ocec_eyes_open_pass_rate_pose_passed": eye_pass_rate(pose_det),
        "ocec_eyes_open_pass_rate_no_glasses": eye_pass_rate(~glasses_det),
        "ocec_eyes_open_pass_rate_glasses": eye_pass_rate(glasses_det),
        "n_glasses_detected": int(np.sum(glasses_det)),
        "n_no_glasses_detected": int(np.sum(~glasses_det)),
        "full_attention_gate_pass_rate": round(float(np.mean(full_att_det)), 5) if n_det else 0.0,
        "min_eye_prob_stats": dist_stats(min_eye_det),
    }

    # Current 4-model RGB PAD on detected real 850nm NIR live faces
    fused_logits = np.zeros(len(det_idx), dtype=np.float64)
    per_model_pad: dict[str, Any] = {}
    for spec in RGB_PAD_SPECS:
        k = spec["key"]
        p = pad_probs[k][det_idx]
        lg = to_logit(p)
        fused_logits += float(spec["weight"]) * lg
        per_model_pad[k] = {
            "weight": spec["weight"],
            "prob_live_median": round(float(np.median(p)), 5),
            "prob_live_p05": round(float(np.percentile(p, 5)), 5),
            "prob_live_p95": round(float(np.percentile(p, 95)), 5),
            "logit_median": round(float(np.median(lg)), 5),
            "bpcer_at_p0_5": round(float(np.mean(p < 0.5)), 5),
        }

    rgb_pad_res = {
        "threshold_logit": RGB_PAD_THRESHOLD,
        "fused_logit_stats": dist_stats(fused_logits),
        "bpcer_at_2_09": round(float(np.mean(fused_logits < RGB_PAD_THRESHOLD)), 5) if len(fused_logits) else 0.0,
        "pass_rate_at_2_09": round(float(np.mean(fused_logits >= RGB_PAD_THRESHOLD)), 5) if len(fused_logits) else 0.0,
        "per_model": per_model_pad,
    }

    out: dict[str, Any] = {
        "n_images": n,
        "n_subjects": len({records[i]["subject_id"] for i in idx}),
        "scrfd_480x480": {
            "direct_detect_rate": round(n_dir / max(n, 1), 5),
            "primary_detect_rate": round(n_det / max(n, 1), 5),
            "n_detected": n_det,
            "n_missed": n - n_det,
            "det_score_stats": dist_stats(det_scores[det_idx]),
        },
        "arcface_w600k_r50": arcface_res,
        "attention_ocec_m": att_res,
        "current_rgb_pad_ensemble": rgb_pad_res,
    }

    if ir_pad_logits is not None and ir_threshold is not None:
        ir_lg = ir_pad_logits[det_idx]
        out["dedicated_ir_pad"] = {
            "threshold_logit": round(float(ir_threshold), 5),
            "logit_stats": dist_stats(ir_lg),
            "bpcer": round(float(np.mean(ir_lg < ir_threshold)), 5) if len(ir_lg) else 0.0,
            "pass_rate": round(float(np.mean(ir_lg >= ir_threshold)), 5) if len(ir_lg) else 0.0,
        }

    return out


def run_benchmark(
    cbsr_dir: Path,
    models_dir: Path,
    out_json: Path,
    ir_pad_onnx: Optional[Path] = None,
    ir_threshold: Optional[float] = None,
    batch_size: int = 64,
) -> dict[str, Any]:
    split_info = build_cbsr_nir_splits(cbsr_dir, seed=42)
    eval_records = split_info["records_by_split"]["val"] + split_info["records_by_split"]["test"]
    n = len(eval_records)
    print(
        f"[bench_ir] CBSR-NIR-Face: total={split_info['total_images']} imgs ({split_info['total_subjects']} subjs) | "
        f"split images={split_info['image_counts']} subjects={split_info['subject_counts']}",
        flush=True,
    )
    print(f"[bench_ir] Evaluating {n} held-out val+test real 850nm NIR images (batch={batch_size})...", flush=True)

    detector = FaceDetectorSCRFD(
        models_dir / "scrfd_2.5g_bnkps.onnx",
        det_thresh=0.5,
        input_size=(480, 480),
        num_threads=4,
    )
    rec_runner = OrtModelRunner(models_dir / "w600k_r50.onnx", intra_threads=8, allow_spinning=True)
    ocec_runner = OrtModelRunner(models_dir / "ocec_m.onnx", intra_threads=2, allow_spinning=False)
    pad_runners = {
        spec["key"]: OrtModelRunner(models_dir / spec["filename"], intra_threads=4, allow_spinning=True)
        for spec in RGB_PAD_SPECS
    }
    ir_runner = (
        OrtModelRunner(ir_pad_onnx, intra_threads=4, allow_spinning=True)
        if ir_pad_onnx is not None
        else None
    )

    det_direct = np.zeros(n, dtype=bool)
    det_primary = np.zeros(n, dtype=bool)
    det_scores = np.zeros(n, dtype=np.float32)
    embeddings: list[Optional[np.ndarray]] = [None] * n
    pose_ok = np.zeros(n, dtype=bool)
    eyes_open = np.zeros(n, dtype=bool)
    left_eye_p = np.zeros(n, dtype=np.float32)
    right_eye_p = np.zeros(n, dtype=np.float32)
    pad_probs = {spec["key"]: np.zeros(n, dtype=np.float32) for spec in RGB_PAD_SPECS}
    ir_pad_logits = np.zeros(n, dtype=np.float32) if ir_runner is not None else None

    # Stream in small chunks <= 64 to keep RAM tiny
    for start in tqdm(range(0, n, batch_size), desc="CBSR-NIR val+test"):
        end = min(start + batch_size, n)
        rec_blobs: list[np.ndarray] = []
        rec_indices: list[int] = []
        pad_blobs: dict[str, list[np.ndarray]] = {spec["key"]: [] for spec in RGB_PAD_SPECS}
        pad_indices: list[int] = []

        for idx in range(start, end):
            rec = eval_records[idx]
            img_bgr = cv2.imread(rec["abs_path"], cv2.IMREAD_COLOR)
            if img_bgr is None:
                continue

            # Direct 480x480 SCRFD pass (exact Miru production path)
            bb_dir, _ = detector.det.detect(img_bgr, input_size=(480, 480), max_num=1, metric="default")
            if bb_dir is not None and len(bb_dir) > 0:
                det_direct[idx] = True

            det = detector.detect_primary(img_bgr)
            if det is None:
                continue
            b, kps5 = det
            det_primary[idx] = True
            det_scores[idx] = float(b[4])
            x1, y1, x2, y2 = [float(v) for v in b[:4]]
            bbox_xywh = [max(0.0, x1), max(0.0, y1), max(4.0, x2 - x1), max(4.0, y2 - y1)]

            # ArcFace aligned 112x112
            aligned = align_face_112(img_bgr, kps5)
            if aligned is not None:
                rec_blobs.append(preprocess_face_112(aligned, channel_order="RGB", norm="arcface")[0])
                rec_indices.append(idx)

            # Attention: exact Rust head pose + OCEC-M eye open probs (even if pose averted, measure OCEC-M too)
            pose = check_head_pose_exact(kps5)
            pose_ok[idx] = bool(pose["facing_screen"])
            img_rgb = cv2.cvtColor(img_bgr, cv2.COLOR_BGR2RGB)
            lb = extract_eye_crop_exact(img_rgb, kps5, 0)
            rb = extract_eye_crop_exact(img_rgb, kps5, 1)
            if lb is not None and rb is not None:
                lp = float(np.clip(np.asarray(ocec_runner.run(lb)).reshape(-1)[0], 0.0, 1.0))
                rp = float(np.clip(np.asarray(ocec_runner.run(rb)).reshape(-1)[0], 0.0, 1.0))
                left_eye_p[idx] = lp
                right_eye_p[idx] = rp
                eyes_open[idx] = (lp >= ATTENTION_CFG["eye_open_threshold"]) and (
                    rp >= ATTENTION_CFG["eye_open_threshold"]
                )

            # PAD crops (streamed per chunk)
            for spec in RGB_PAD_SPECS:
                pad_blobs[spec["key"]].append(preprocess_pad_crop(img_bgr, bbox_xywh, spec))
            pad_indices.append(idx)

        # Batched inference on this <=64 chunk
        if rec_blobs:
            emb_raw = rec_runner.run(np.stack(rec_blobs, axis=0))
            emb_norm = l2_normalize(emb_raw, axis=1)
            for j, orig_i in enumerate(rec_indices):
                embeddings[orig_i] = emb_norm[j]

        if pad_indices:
            for spec in RGB_PAD_SPECS:
                k = spec["key"]
                batch_arr = np.stack(pad_blobs[k], axis=0)
                logits = pad_runners[k].run(batch_arr)
                probs = softmax_np(logits, axis=1)[:, int(spec["live_index"])]
                for j, orig_i in enumerate(pad_indices):
                    pad_probs[k][orig_i] = float(probs[j])

            if ir_runner is not None and ir_pad_logits is not None:
                # Reuses exact same scale=1.2, 224x224, RGB, half blob as convnext_tiny_rgb!
                batch_ir = np.stack(pad_blobs["convnext_tiny_rgb"], axis=0)
                logits_ir = ir_runner.run(batch_ir)
                p_ir = softmax_np(logits_ir, axis=1)[:, 0]
                lg_ir = to_logit(p_ir)
                for j, orig_i in enumerate(pad_indices):
                    ir_pad_logits[orig_i] = float(lg_ir[j])

    val_indices = [i for i, r in enumerate(eval_records) if r["split"] == "val"]
    test_indices = [i for i, r in enumerate(eval_records) if r["split"] == "test"]
    all_indices = list(range(n))

    report = {
        "dataset": "EricJaebeom/CBSR-NIR-Face",
        "split_summary": {
            "seed": split_info["seed"],
            "total_images": split_info["total_images"],
            "total_subjects": split_info["total_subjects"],
            "subject_counts": split_info["subject_counts"],
            "image_counts": split_info["image_counts"],
        },
        "val_plus_test": summarize_subset(
            all_indices, eval_records, det_direct, det_primary, det_scores,
            embeddings, pose_ok, eyes_open, left_eye_p, right_eye_p,
            pad_probs, ir_pad_logits, ir_threshold,
        ),
        "val_only": summarize_subset(
            val_indices, eval_records, det_direct, det_primary, det_scores,
            embeddings, pose_ok, eyes_open, left_eye_p, right_eye_p,
            pad_probs, ir_pad_logits, ir_threshold,
        ),
        "test_only": summarize_subset(
            test_indices, eval_records, det_direct, det_primary, det_scores,
            embeddings, pose_ok, eyes_open, left_eye_p, right_eye_p,
            pad_probs, ir_pad_logits, ir_threshold,
        ),
    }

    out_json.parent.mkdir(parents=True, exist_ok=True)
    out_json.write_text(json.dumps(report, indent=2))
    print(f"\n[bench_ir] Saved report -> {out_json}", flush=True)

    for tag in ("val_plus_test", "test_only"):
        s = report[tag]
        print(f"\n=== CBSR-NIR-Face ({tag}: {s['n_images']} imgs, {s['n_subjects']} subjects) ===")
        d = s["scrfd_480x480"]
        print(f"  SCRFD 480x480: direct={d['direct_detect_rate']*100:.2f}% | primary={d['primary_detect_rate']*100:.2f}% ({d['n_detected']}/{s['n_images']})")
        a1 = s["arcface_w600k_r50"]["pairwise_1v1"]
        ac = s["arcface_w600k_r50"].get("centroid_5frame", {})
        print(
            f"  ArcFace 1:1  : gen med={a1['genuine']['median']:.4f} (p05={a1['genuine']['p05']:.4f}) | "
            f"imp med={a1['imposter']['median']:.4f} (p99.9={a1['imposter']['p99_9']:.4f}, max={a1['imposter']['max']:.4f}) | "
            f"AUC={a1['auc']:.5f} EER={a1['eer']*100:.3f}%"
        )
        print(
            f"    @ tau=0.45 : FRR={a1['at_0_45']['frr']*100:.3f}% ({a1['at_0_45']['fn']}/{a1['at_0_45']['n_gen']}) | "
            f"FAR={a1['at_0_45']['far']*100:.5f}% ({a1['at_0_45']['fp']}/{a1['at_0_45']['n_imp']}, U95={a1['at_0_45']['far_upper_95']:.2e})"
        )
        if ac:
            print(
                f"  ArcFace Cent5: gen med={ac['genuine']['median']:.4f} (p05={ac['genuine']['p05']:.4f}) | "
                f"imp max={ac['imposter']['max']:.4f} | @0.45 FRR={ac['at_0_45']['frr']*100:.3f}% "
                f"FAR={ac['at_0_45']['far']*100:.5f}% (U95={ac['at_0_45']['far_upper_95']:.2e})"
            )
        att = s["attention_ocec_m"]
        print(
            f"  Attention    : pose={att['head_pose_pass_rate']*100:.2f}% | "
            f"OCEC eyes_open={att['ocec_eyes_open_pass_rate_all_detected']*100:.2f}% "
            f"(no-glasses={att['ocec_eyes_open_pass_rate_no_glasses']*100 if att['ocec_eyes_open_pass_rate_no_glasses'] is not None else 0:.2f}%, "
            f"glasses={att['ocec_eyes_open_pass_rate_glasses']*100 if att['ocec_eyes_open_pass_rate_glasses'] is not None else 0:.2f}%) | "
            f"full_gate={att['full_attention_gate_pass_rate']*100:.2f}%"
        )
        rp = s["current_rgb_pad_ensemble"]
        print(
            f"  RGB PAD (4m) : fused logit med={rp['fused_logit_stats']['median']:+.3f} "
            f"(p05={rp['fused_logit_stats']['p05']:+.3f}, p95={rp['fused_logit_stats']['p95']:+.3f}) | "
            f"BPCER @ +2.09 = {rp['bpcer_at_2_09']*100:.2f}%"
        )
        for k, pm in rp["per_model"].items():
            print(f"    - {k:18s}: med_p={pm['prob_live_median']:.4f} med_logit={pm['logit_median']:+.3f} BPCER@0.5={pm['bpcer_at_p0_5']*100:.2f}%")
        if "dedicated_ir_pad" in s:
            ip = s["dedicated_ir_pad"]
            print(
                f"  NEW IR PAD   : logit med={ip['logit_stats']['median']:+.3f} "
                f"(p05={ip['logit_stats']['p05']:+.3f}) | BPCER @ {ip['threshold_logit']:+.3f} = {ip['bpcer']*100:.2f}%"
            )

    return report


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cbsr-dir", type=Path, default=Path("/tmp/miru_ir_pad_train/cbsr_nir"))
    parser.add_argument("--models-dir", type=Path, default=REPO_MODELS_DIR)
    parser.add_argument("--out-json", type=Path, default=BENCH_DIR / "results" / "ir_baseline_report.json")
    parser.add_argument("--ir-pad-onnx", type=Path, default=None)
    parser.add_argument("--ir-threshold", type=float, default=None)
    parser.add_argument("--batch-size", type=int, default=64)
    args = parser.parse_args()
    run_benchmark(
        cbsr_dir=args.cbsr_dir,
        models_dir=args.models_dir,
        out_json=args.out_json,
        ir_pad_onnx=args.ir_pad_onnx,
        ir_threshold=args.ir_threshold,
        batch_size=args.batch_size,
    )


if __name__ == "__main__":
    main()
