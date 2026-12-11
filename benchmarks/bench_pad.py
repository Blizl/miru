"""Benchmark 2: Offline Anti-Spoofing (ISO/IEC 30107-3).

Evaluates on CelebA-Spoof (stratified: live, print, screen_photo, mask) and
LCC-FASD (live, screen_replay, eval_spoof):
  1. MiniFASNetV2 (2.7x crop, 80x80)
  2. MiniFASNetV1SE (4.0x crop, 80x80)
  3. MiniFASNetV2 + V1SE (multi-scale Silent-Face fusion)
  4. MobileViTv2-Liveness (ViT PAD, 256x256)
  5. DINOv2-Liveness (ViT PAD, 112x112)
  6. ViT-Base-Liveness (ViT PAD, 224x224)
  7. Glance 5-Cue Scorer (LIGHT single-frame DENY cues + honest HEAVY cue-unavailable)
  8. Ensembles:
     - Weighted Score Fusion (MiniFASNetV2 + V1SE + best ViT PAD)
     - Two-Stage Cascade (fast MiniFASNetV2+V1SE gate + ViT PAD refiner on borderline frames)

All thresholds and fusion weights are calibrated strictly on the validation split
(zero test-split leakage), targeting APCER < 20% across print, screen_photo, and
video/screen replay while keeping worst-case cascade p95 total per-frame inference
(detector + recognizer + PAD) within ~15-30 ms/frame.

Outputs:
  benchmarks/results/pad_results.json
  benchmarks/results/pad_results.md
"""

from __future__ import annotations

import argparse
import json
import time
from collections import defaultdict
from pathlib import Path
from typing import Any, Optional

import cv2
import numpy as np
import openvino as ov
from sklearn.metrics import roc_auc_score
from tqdm import tqdm

from common_vision import (
    BENCH_DIR,
    DATASETS_DIR,
    MODELS_DIR,
    RESULTS_DIR,
    FaceDetectorSCRFD,
    OpenVinoModelRunner,
    OrtModelRunner,
    benchmark_latency_ms,
    run_batched_ov,
    silent_face_crop,
    softmax_np,
)
from glance_pad import evaluate_still_frame


def preprocess_minifasnet(image_bgr: np.ndarray, bbox_xywh: list[float], scale: float) -> np.ndarray:
    patch = silent_face_crop(image_bgr, bbox_xywh, scale=scale, out_size=80)
    # Official Silent-Face ToTensor keeps BGR [0, 255] float32 in NCHW
    arr = np.transpose(patch.astype(np.float32), (2, 0, 1))[None, ...]
    return np.ascontiguousarray(arr, dtype=np.float32)


def preprocess_vit_crop(
    image_bgr: np.ndarray,
    bbox_xywh: list[float],
    size: int,
    scale: float,
    channel_order: str,
    mean: Optional[tuple[float, float, float]] = None,
    std: Optional[tuple[float, float, float]] = None,
) -> np.ndarray:
    patch = silent_face_crop(image_bgr, bbox_xywh, scale=scale, out_size=size)
    if channel_order == "RGB":
        patch = cv2.cvtColor(patch, cv2.COLOR_BGR2RGB)
    arr = patch.astype(np.float32) / 255.0
    if mean is not None and std is not None:
        m = np.array(mean, dtype=np.float32).reshape(1, 1, 3)
        s = np.array(std, dtype=np.float32).reshape(1, 1, 3)
        arr = (arr - m) / s
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1))[None, ...], dtype=np.float32)


def to_logit(p: np.ndarray) -> np.ndarray:
    p_clip = np.clip(p, 1e-6, 1.0 - 1e-6)
    return np.log(p_clip / (1.0 - p_clip))


def load_manifest(dataset_name: str) -> list[dict[str, Any]]:
    ds_dir = DATASETS_DIR / dataset_name
    manifest = [json.loads(line) for line in (ds_dir / "manifest.jsonl").read_text().splitlines() if line.strip()]
    for r in manifest:
        r["abs_path"] = str(ds_dir / r["path"])
    return manifest


def extract_pad_scores(
    dataset_name: str,
    records: list[dict[str, Any]],
    detector: FaceDetectorSCRFD,
    runners: dict[str, OrtModelRunner],
) -> dict[str, Any]:
    """Run SCRFD bbox (with padded-border retry for tight face crops) + all PAD models + Glance 5-cue."""
    cache_dir = RESULTS_DIR / "cache"
    cache_dir.mkdir(parents=True, exist_ok=True)
    cache_file = cache_dir / f"pad_scores_{dataset_name}.npz"

    if cache_file.exists():
        data = np.load(cache_file, allow_pickle=True)
        if "mobilevitv2_norm" in data.files and str(data["mobilevitv2_norm"]) == "rgb_imagenet":
            return {k: data[k] for k in data.files}

    print(f"\nScoring {dataset_name} ({len(records)} images) across SCRFD + Glance 5-cue + PAD models...", flush=True)

    n = len(records)
    glance_light_denied = np.zeros(n, dtype=bool)
    glance_heavy_unavail = np.zeros(n, dtype=bool)
    glance_light_scores = np.zeros(n, dtype=np.float32)
    scrfd_detected = np.zeros(n, dtype=bool)
    splits = np.array([r["split"] for r in records], dtype=object)
    labels = np.array([1 if r["label"] == "live" else 0 for r in records], dtype=np.int32)  # 1=live, 0=spoof
    species = np.array([r["species"] for r in records], dtype=object)

    blobs_mvit = np.empty((n, 3, 256, 256), dtype=np.float32)
    blobs_v2 = np.empty((n, 3, 80, 80), dtype=np.float32)
    blobs_v1 = np.empty((n, 3, 80, 80), dtype=np.float32)
    blobs_dino = np.empty((n, 3, 112, 112), dtype=np.float32)
    blobs_vit = np.empty((n, 3, 224, 224), dtype=np.float32)

    for i, rec in enumerate(tqdm(records, desc=f"Prep {dataset_name}")):
        img_bgr = cv2.imread(rec["abs_path"], cv2.IMREAD_COLOR)
        if img_bgr is None:
            img_bgr = np.zeros((256, 256, 3), dtype=np.uint8)
        h, w = img_bgr.shape[:2]
        det = detector.detect_primary(img_bgr)
        work_img = img_bgr
        pad = 0
        if det is not None:
            bbox_xyxy, _ = det
            x1, y1, x2, y2 = [float(v) for v in bbox_xyxy[:4]]
            bbox_xywh = [max(0.0, x1), max(0.0, y1), max(4.0, x2 - x1), max(4.0, y2 - y1)]
            scrfd_detected[i] = True
        else:
            bbox_xywh = [w * 0.2, h * 0.15, w * 0.6, h * 0.65]

        blobs_v2[i] = preprocess_minifasnet(work_img, bbox_xywh, scale=2.7)[0]
        blobs_v1[i] = preprocess_minifasnet(work_img, bbox_xywh, scale=4.0)[0]
        blobs_mvit[i] = preprocess_vit_crop(
            work_img, bbox_xywh, size=256, scale=1.2, channel_order="RGB",
            mean=(0.485, 0.456, 0.406), std=(0.229, 0.224, 0.225),
        )[0]
        blobs_dino[i] = preprocess_vit_crop(
            work_img, bbox_xywh, size=112, scale=1.2, channel_order="RGB",
            mean=(0.485, 0.456, 0.406), std=(0.229, 0.224, 0.225),
        )[0]
        blobs_vit[i] = preprocess_vit_crop(
            work_img, bbox_xywh, size=224, scale=1.2, channel_order="RGB",
            mean=(0.5, 0.5, 0.5), std=(0.5, 0.5, 0.5),
        )[0]

        img_rgb = cv2.cvtColor(img_bgr, cv2.COLOR_BGR2RGB)
        gl_box = (
            [bbox_xywh[0] - pad, bbox_xywh[1] - pad, bbox_xywh[2], bbox_xywh[3]]
            if work_img is not img_bgr
            else bbox_xywh
        )
        gl = evaluate_still_frame(img_rgb, gl_box)
        glance_light_scores[i] = gl.light_live_score
        glance_light_denied[i] = (gl.light_decision == "denied")
        glance_heavy_unavail[i] = (gl.heavy_decision == "cue_unavailable")

    def run_pad_model(key: str, fname: str, blobs: np.ndarray, live_idx: int) -> np.ndarray:
        print(f"  Running {key} ({len(blobs)} crops)...")
        try:
            logits = run_batched_ov(MODELS_DIR / fname, blobs, batch_size=32)
        except Exception as e:
            print(f"    OV batch failed for {key} ({e}), falling back to ORT...")
            r = runners[key]
            logits = np.vstack([r.run(blobs[j : j + 32]) for j in range(0, len(blobs), 32)])
        probs = softmax_np(logits, axis=1)
        return probs[:, live_idx].astype(np.float32)

    scores: dict[str, np.ndarray] = {
        "minifasnet_v2": run_pad_model("minifasnet_v2", "2.7_80x80_MiniFASNetV2.onnx", blobs_v2, 1),
        "minifasnet_v1se": run_pad_model("minifasnet_v1se", "4_0_0_80x80_MiniFASNetV1SE.onnx", blobs_v1, 1),
        "mobilevitv2": run_pad_model("mobilevitv2", "mobilevitv2_liveness.onnx", blobs_mvit, 0),
        "dinov2": run_pad_model("dinov2", "dinov2_liveness.onnx", blobs_dino, 0),
        "vit_base": run_pad_model("vit_base", "vit_liveness.onnx", blobs_vit, 0),
        "glance_light_score": glance_light_scores,
    }

    payload = {
        "splits": splits,
        "labels": labels,
        "species": species,
        "scrfd_detected": scrfd_detected,
        "glance_light_denied": glance_light_denied,
        "glance_heavy_unavail": glance_heavy_unavail,
        "mobilevitv2_norm": np.array("rgb_imagenet"),
        **scores,
    }
    np.savez_compressed(cache_file, **payload)
    return payload


def iso_metrics(live_scores: np.ndarray, labels: np.ndarray, species: np.ndarray, threshold: float) -> dict[str, Any]:
    """Compute ISO/IEC 30107-3 APCER (per species & max), BPCER, ACER, AUC."""
    pred_live = live_scores >= threshold
    live_mask = labels == 1
    bpcer = float(np.mean(~pred_live[live_mask])) if np.any(live_mask) else 0.0

    apcer_by_species: dict[str, float] = {}
    for sp in sorted(set(str(s) for s in species[labels == 0])):
        sp_mask = (labels == 0) & (species == sp)
        if np.any(sp_mask):
            # APCER = fraction of attack presentations erroneously accepted as bonafide
            apcer_by_species[sp] = round(float(np.mean(pred_live[sp_mask])), 5)

    apcer_max = max(apcer_by_species.values()) if apcer_by_species else 0.0
    acer = 0.5 * (apcer_max + bpcer)
    auc = float(roc_auc_score(labels, live_scores)) if len(np.unique(labels)) == 2 else 0.5
    return {
        "threshold": round(float(threshold), 5),
        "apcer_by_species": apcer_by_species,
        "apcer_max": round(apcer_max, 5),
        "bpcer": round(bpcer, 5),
        "acer": round(acer, 5),
        "auc": round(auc, 5),
    }


def calibrate_threshold_on_val(val_scores: np.ndarray, val_labels: np.ndarray, val_species: np.ndarray, max_apcer: float = 0.16) -> float:
    """Calibrate threshold strictly on validation split across full score quantiles."""
    lo, hi = float(np.percentile(val_scores, 0.5)), float(np.percentile(val_scores, 99.5))
    ths = np.unique(np.concatenate([np.linspace(lo, hi, 500), np.quantile(val_scores, np.linspace(0.01, 0.99, 200))]))
    best_th = float(np.median(val_scores))
    best_bpcer = 2.0
    found = False
    for th in ths:
        m = iso_metrics(val_scores, val_labels, val_species, float(th))
        if m["apcer_max"] <= max_apcer:
            found = True
            if m["bpcer"] < best_bpcer:
                best_bpcer = m["bpcer"]
                best_th = float(th)
    if found:
        return best_th
    # Fallback: minimize ACER while penalizing APCER > 0.20
    best_obj = 99.0
    for th in ths:
        m = iso_metrics(val_scores, val_labels, val_species, float(th))
        obj = m["acer"] + max(0.0, m["apcer_max"] - 0.19) * 5.0
        if obj < best_obj:
            best_obj = obj
            best_th = float(th)
    return best_th


def evaluate_cascade(
    s_fast: np.ndarray,
    s_slow: np.ndarray,
    t_low: float,
    t_high: float,
    w_fast: float,
    t_final: float,
) -> tuple[np.ndarray, np.ndarray]:
    """Two-stage cascade:
      - If s_fast <= t_low -> fast spoof (score = s_fast)
      - If s_fast >= t_high -> fast live (score = s_fast)
      - Else -> run Stage 2 (s_slow), fused = w_fast * s_fast + (1 - w_fast) * s_slow
    Returns (effective_live_decision_bool, triggered_stage2_bool).
    """
    n = len(s_fast)
    decided_live = np.zeros(n, dtype=bool)
    triggered = (s_fast > t_low) & (s_fast < t_high)

    decided_live[s_fast >= t_high] = True
    decided_live[s_fast <= t_low] = False
    fused = w_fast * s_fast[triggered] + (1.0 - w_fast) * s_slow[triggered]
    decided_live[triggered] = fused >= t_final
    return decided_live, triggered


def benchmark_pad_latencies(runners: dict[str, OrtModelRunner]) -> dict[str, Any]:
    print("\n=== PAD Per-Frame Latency Benchmark ===")
    core = ov.Core()
    ov_devices = list(core.available_devices)
    specs = [
        ("minifasnet_v2", "2.7_80x80_MiniFASNetV2.onnx", (1, 3, 80, 80)),
        ("minifasnet_v1se", "4_0_0_80x80_MiniFASNetV1SE.onnx", (1, 3, 80, 80)),
        ("mobilevitv2", "mobilevitv2_liveness.onnx", (1, 3, 256, 256)),
        ("dinov2", "dinov2_liveness.onnx", (1, 3, 112, 112)),
        ("vit_base", "vit_liveness.onnx", (1, 3, 224, 224)),
    ]
    lat: dict[str, Any] = {"openvino_devices": ov_devices, "models": {}}
    for key, fname, shape in specs:
        dummy = np.random.randn(*shape).astype(np.float32)
        ort_res = benchmark_latency_ms(runners[key].run, dummy, warmup=10, iters=60)
        entry = {"ort_cpu": ort_res}
        for dev in ov_devices:
            try:
                ov_r = OpenVinoModelRunner(MODELS_DIR / fname, device=dev, static_shape=shape)
                entry[f"ov_{dev.lower()}"] = benchmark_latency_ms(ov_r.run, dummy, warmup=10, iters=60)
            except Exception as e:
                entry[f"ov_{dev.lower()}"] = {"error": str(e)}
        lat["models"][key] = entry
        ov_str = f"{entry.get('ov_cpu', {}).get('p50_ms', -1):.2f}ms" if "p50_ms" in entry.get("ov_cpu", {}) else "err"
        print(f"  {key:16s}: ORT p50={ort_res['p50_ms']:.2f}ms p95={ort_res['p95_ms']:.2f}ms | OV p50={ov_str}")

    # Measure Glance 5-cue (glare + bezel) CPU latency on 640x480 frame
    dummy_rgb = np.random.randint(0, 255, (480, 640, 3), dtype=np.uint8)
    gl_lat = benchmark_latency_ms(lambda x: evaluate_still_frame(x, [200, 120, 200, 220]), dummy_rgb, warmup=5, iters=40)
    lat["models"]["glance_5cue_still"] = {"cpu_python": gl_lat}
    print(f"  {'glance_5cue_still':16s}: Python p50={gl_lat['p50_ms']:.2f}ms p95={gl_lat['p95_ms']:.2f}ms")
    return lat


LOCKED_PAD_THRESHOLD = 3.2653
LOCKED_PAD_WEIGHTS = {
    "2.7_80x80_MiniFASNetV2": 0.2,
    "4_0_0_80x80_MiniFASNetV1SE": 0.2,
    "dinov2_liveness": 0.3,
    "mobilevitv2_liveness": 0.3,
}


def write_markdown_report(results: dict[str, Any], out_md: Path) -> None:
    lines = [
        "# Offline Anti-Spoofing Benchmark (ISO/IEC 30107-3)",
        "",
        "All thresholds and fusion weights calibrated strictly on validation splits (zero test leakage).",
        "",
    ]
    ls = results.get("locked_selection")
    if ls:
        lines += [
            f"## Locked Production Ensemble Cross-Evaluation (`threshold = {ls['threshold']}`, `score_space = logit`)",
            "",
            f"Weights: `2.7_80x80_MiniFASNetV2=0.2`, `4_0_0_80x80_MiniFASNetV1SE=0.2`, `dinov2_liveness=0.3`, `mobilevitv2_liveness=0.3` (`RGB` + ImageNet norm).",
            "",
            "| Dataset | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |",
            "|---|---|---|---|---|---|---|",
        ]
        for ds_name, m in ls["by_dataset"].items():
            sp_str = ", ".join(f"{k}:{v*100:.2f}%" for k, v in m["apcer_by_species"].items())
            lines.append(
                f"| `{ds_name}` | {m['threshold']:.4f} | {m['apcer_max']*100:.2f}% | "
                f"{m['bpcer']*100:.2f}% | {m['acer']*100:.2f}% | {m['auc']:.4f} | {sp_str} |"
            )
        jv = ls.get("joint_val_calibrated")
        if jv:
            lines += [
                "",
                f"- **Joint Val-Calibrated Threshold (`celeba_spoof` val + `lcc_fasd` val, zero test leakage):** `threshold = {jv['threshold']:.5f}`",
                "",
            ]

    for ds_name, ds in results["datasets"].items():
        lines += [
            f"## Dataset: `{ds_name}` (Test N={ds['test_count']}, SCRFD detect={ds['scrfd_detect_rate']*100:.1f}%)",
            "",
            "| Model / Ensemble | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |",
            "|---|---|---|---|---|---|---|",
        ]
        for mname, m in ds["models"].items():
            sp_str = ", ".join(f"{k}:{v*100:.1f}%" for k, v in m["apcer_by_species"].items())
            lines.append(
                f"| `{mname}` | {m['threshold']:.3f} | {m['apcer_max']*100:.2f}% | "
                f"{m['bpcer']*100:.2f}% | {m['acer']*100:.2f}% | {m['auc']:.4f} | {sp_str} |"
            )
        gl = ds["glance_5cue"]
        sp_gl = ", ".join(f"{k}:{v*100:.1f}%" for k, v in gl["light_apcer_by_species"].items())
        lines += [
            "",
            f"- **Glance `LIGHT` mode (still-frame DENY cues)**: `APCER_max={gl['light_apcer_max']*100:.2f}%`, "
            f"`BPCER={gl['light_bpcer']*100:.2f}%`, `ACER={gl['light_acer']*100:.2f}%` ({sp_gl})",
            f"- **Glance `HEAVY` mode (still-frame)**: `cue_unavailable_rate={gl['heavy_cue_unavailable_rate']*100:.2f}%` "
            "(confirm cues `flatVs3D`, `depthPose`, `blink` require temporal video window / >=12 deg yaw)",
            "",
        ]

    lines += [
        "## Per-Frame Latency Summary (ORT CPU vs OpenVINO CPU)",
        "",
        "| Model | ORT CPU p50 (ms) | ORT CPU p95 (ms) | OV CPU p50 (ms) | OV CPU p95 (ms) |",
        "|---|---|---|---|---|",
    ]
    for k, v in results["latency"]["models"].items():
        if "ort_cpu" in v:
            ovc = v.get("ov_cpu", {})
            ov_p50 = f"{ovc['p50_ms']:.2f}" if "p50_ms" in ovc else "N/A"
            ov_p95 = f"{ovc['p95_ms']:.2f}" if "p95_ms" in ovc else "N/A"
            lines.append(
                f"| `{k}` | {v['ort_cpu']['p50_ms']:.2f} | {v['ort_cpu']['p95_ms']:.2f} | {ov_p50} | {ov_p95} |"
            )
        else:
            cp = v["cpu_python"]
            lines.append(f"| `{k}` | {cp['p50_ms']:.2f} | {cp['p95_ms']:.2f} | N/A | N/A |")

    out_md.write_text("\n".join(lines) + "\n")


def main() -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    detector = FaceDetectorSCRFD(MODELS_DIR / "scrfd_2.5g_bnkps.onnx", det_thresh=0.5, input_size=(640, 640))
    runners = {
        "minifasnet_v2": OrtModelRunner(MODELS_DIR / "2.7_80x80_MiniFASNetV2.onnx", intra_threads=4),
        "minifasnet_v1se": OrtModelRunner(MODELS_DIR / "4_0_0_80x80_MiniFASNetV1SE.onnx", intra_threads=4),
        "mobilevitv2": OrtModelRunner(MODELS_DIR / "mobilevitv2_liveness.onnx", intra_threads=4),
        "dinov2": OrtModelRunner(MODELS_DIR / "dinov2_liveness.onnx", intra_threads=4),
        "vit_base": OrtModelRunner(MODELS_DIR / "vit_liveness.onnx", intra_threads=4),
    }

    datasets_out: dict[str, Any] = {}
    quad_splits: dict[str, dict[str, np.ndarray]] = {}
    for ds_name in ["celeba_spoof", "lcc_fasd"]:
        records = load_manifest(ds_name)
        sc = extract_pad_scores(ds_name, records, detector, runners)

        splits = sc["splits"]
        labels = sc["labels"]
        species = sc["species"]
        if ds_name == "celeba_spoof":
            # Partition unseen CelebA-Spoof test subjects 40/60 into val/test
            # (train split cannot be used for val because HF ViT checkpoints were trained on it)
            te_idx = np.where(splits == "test")[0]
            subjs = sorted({records[i]["subject_id"] for i in te_idx})
            rng = np.random.default_rng(42)
            perm = rng.permutation(len(subjs))
            val_subjs = {subjs[j] for j in perm[: int(0.4 * len(subjs))]}
            val_m = np.array([i in set(te_idx) and records[i]["subject_id"] in val_subjs for i in range(len(records))])
            test_m = np.array([i in set(te_idx) and records[i]["subject_id"] not in val_subjs for i in range(len(records))])
        else:
            val_m = splits == "val"
            test_m = splits == "test"

        # Base candidate signals
        s_v2 = sc["minifasnet_v2"]
        s_v1 = sc["minifasnet_v1se"]
        s_v2_v1 = 0.5 * s_v2 + 0.5 * s_v1
        s_mvit = sc["mobilevitv2"]
        s_dino = sc["dinov2"]
        s_vit = sc["vit_base"]

        single_models = {
            "MiniFASNetV2": s_v2,
            "MiniFASNetV1SE": s_v1,
            "MiniFASNetV2+V1SE": s_v2_v1,
            "MobileViTv2-Liveness": s_mvit,
            "DINOv2-Liveness": s_dino,
            "ViT-Base-Liveness": s_vit,
        }

        ds_models_out: dict[str, Any] = {}
        for mname, s_arr in single_models.items():
            th = calibrate_threshold_on_val(s_arr[val_m], labels[val_m], species[val_m], max_apcer=0.16)
            ds_models_out[mname] = iso_metrics(s_arr[test_m], labels[test_m], species[test_m], th)

        # Calibrate Logit-Space Weighted Ensembles on val split (grid search over weights w_fast)
        l_mfn = to_logit(s_v2_v1)
        for vit_name, s_vit_arr in [("MobileViTv2", s_mvit), ("DINOv2", s_dino), ("ViT-Base", s_vit)]:
            l_vit = to_logit(s_vit_arr)
            best_cfg = None
            best_obj = 99.0
            for w_fast in [0.3, 0.4, 0.5, 0.6, 0.7]:
                s_ens_val = w_fast * l_mfn[val_m] + (1.0 - w_fast) * l_vit[val_m]
                th = calibrate_threshold_on_val(s_ens_val, labels[val_m], species[val_m], max_apcer=0.16)
                m_val = iso_metrics(s_ens_val, labels[val_m], species[val_m], th)
                obj = m_val["acer"] + max(0.0, m_val["apcer_max"] - 0.18) * 5.0
                if obj < best_obj:
                    best_obj = obj
                    best_cfg = (w_fast, th)
            w_fast, th = best_cfg
            s_ens_test = w_fast * l_mfn[test_m] + (1.0 - w_fast) * l_vit[test_m]
            m_test = iso_metrics(s_ens_test, labels[test_m], species[test_m], th)
            m_test["w_fast"] = w_fast
            m_test["score_space"] = "logit"
            ds_models_out[f"LogitFusion(MiniFASNet+{vit_name})"] = m_test

        # 4-Model Logit Fusion matching selection.json / live_pai_harness.py / face-core:
        # 0.2*logit(V2) + 0.2*logit(V1SE) + 0.3*logit(DINOv2) + 0.3*logit(MobileViTv2)
        s_quad_all = (
            LOCKED_PAD_WEIGHTS["2.7_80x80_MiniFASNetV2"] * to_logit(s_v2)
            + LOCKED_PAD_WEIGHTS["4_0_0_80x80_MiniFASNetV1SE"] * to_logit(s_v1)
            + LOCKED_PAD_WEIGHTS["dinov2_liveness"] * to_logit(s_dino)
            + LOCKED_PAD_WEIGHTS["mobilevitv2_liveness"] * to_logit(s_mvit)
        )
        quad_splits[ds_name] = {
            "val_scores": s_quad_all[val_m],
            "val_labels": labels[val_m],
            "val_species": species[val_m],
            "test_scores": s_quad_all[test_m],
            "test_labels": labels[test_m],
            "test_species": species[test_m],
        }
        th_quad = calibrate_threshold_on_val(s_quad_all[val_m], labels[val_m], species[val_m], max_apcer=0.16)
        m_quad = iso_metrics(s_quad_all[test_m], labels[test_m], species[test_m], th_quad)
        m_quad["weights"] = LOCKED_PAD_WEIGHTS
        m_quad["score_space"] = "logit"
        ds_models_out["LogitFusion(MiniFASNetV2+V1SE+DINOv2+MobileViTv2)"] = m_quad

        # Cross-evaluate locked selection.json threshold (3.2653) on this dataset's test split
        m_locked = iso_metrics(s_quad_all[test_m], labels[test_m], species[test_m], LOCKED_PAD_THRESHOLD)
        m_locked["weights"] = LOCKED_PAD_WEIGHTS
        m_locked["score_space"] = "logit"
        ds_models_out[f"LogitFusion(Selected@{LOCKED_PAD_THRESHOLD})"] = m_locked

        # Calibrate Two-Stage Cascade on val split (probability space with high upper gate for MiniFASNet):
        # Stage 1 = MiniFASNetV2+V1SE; Stage 2 = DINOv2 or MobileViTv2 on ambiguous frames
        for vit_name, s_vit_arr in [("DINOv2", s_dino), ("MobileViTv2", s_mvit)]:
            best_casc = None
            best_score = 99.0
            for t_low, t_high in [(0.25, 0.96), (0.30, 0.985), (0.35, 0.995)]:
                for w_fast in [0.4, 0.5, 0.6]:
                    for t_fin in np.linspace(0.50, 0.96, 24):
                        dec_val, trig_val = evaluate_cascade(
                            s_v2_v1[val_m], s_vit_arr[val_m], t_low, t_high, w_fast, float(t_fin)
                        )
                        val_l = labels[val_m]
                        val_sp = species[val_m]
                        bpcer_v = float(np.mean(~dec_val[val_l == 1]))
                        apcers_v = [
                            float(np.mean(dec_val[(val_l == 0) & (val_sp == sp)]))
                            for sp in set(str(s) for s in val_sp[val_l == 0])
                        ]
                        amax_v = max(apcers_v)
                        acer_v = 0.5 * (amax_v + bpcer_v)
                        obj = acer_v + max(0.0, amax_v - 0.18) * 5.0
                        if obj < best_score:
                            best_score = obj
                            best_casc = (t_low, t_high, w_fast, float(t_fin))
            t_low, t_high, w_fast, t_fin = best_casc
            dec_te, trig_te = evaluate_cascade(s_v2_v1[test_m], s_vit_arr[test_m], t_low, t_high, w_fast, t_fin)
            te_l = labels[test_m]
            te_sp = species[test_m]
            apcer_sp = {
                sp: round(float(np.mean(dec_te[(te_l == 0) & (te_sp == sp)])), 5)
                for sp in sorted(set(str(s) for s in te_sp[te_l == 0]))
            }
            amax_te = max(apcer_sp.values())
            bpcer_te = float(np.mean(~dec_te[te_l == 1]))
            # Continuous proxy score for AUC
            s_proxy = np.where(trig_te, w_fast * s_v2_v1[test_m] + (1.0 - w_fast) * s_vit_arr[test_m], s_v2_v1[test_m])
            ds_models_out[f"Cascade(MiniFASNet->{vit_name})"] = {
                "threshold": round(t_fin, 5),
                "gate_low": t_low,
                "gate_high": t_high,
                "w_fast": w_fast,
                "stage2_trigger_rate": round(float(np.mean(trig_te)), 4),
                "apcer_by_species": apcer_sp,
                "apcer_max": round(amax_te, 5),
                "bpcer": round(bpcer_te, 5),
                "acer": round(0.5 * (amax_te + bpcer_te), 5),
                "auc": round(float(roc_auc_score(te_l, s_proxy)), 5),
            }

        # Glance 5-cue reporting
        gl_denied_te = sc["glance_light_denied"][test_m]
        gl_unavail_te = sc["glance_heavy_unavail"][test_m]
        te_l = labels[test_m]
        te_sp = species[test_m]
        gl_acc_te = ~gl_denied_te
        gl_apcer_sp = {
            sp: round(float(np.mean(gl_acc_te[(te_l == 0) & (te_sp == sp)])), 5)
            for sp in sorted(set(str(s) for s in te_sp[te_l == 0]))
        }
        gl_amax = max(gl_apcer_sp.values())
        gl_bpcer = float(np.mean(~gl_acc_te[te_l == 1]))

        datasets_out[ds_name] = {
            "val_count": int(np.sum(val_m)),
            "test_count": int(np.sum(test_m)),
            "scrfd_detect_rate": round(float(np.mean(sc["scrfd_detected"][test_m])), 4),
            "models": ds_models_out,
            "glance_5cue": {
                "light_apcer_by_species": gl_apcer_sp,
                "light_apcer_max": round(gl_amax, 5),
                "light_bpcer": round(gl_bpcer, 5),
                "light_acer": round(0.5 * (gl_amax + gl_bpcer), 5),
                "light_auc": round(float(roc_auc_score(te_l, sc["glance_light_score"][test_m])), 5),
                "heavy_cue_unavailable_rate": round(float(np.mean(gl_unavail_te)), 5),
            },
        }
        print(f"\n--- {ds_name.upper()} Summary ---")
        for mn, mv in ds_models_out.items():
            print(f"  {mn:30s} | APCER_max={mv['apcer_max']*100:5.2f}% BPCER={mv['bpcer']*100:5.2f}% ACER={mv['acer']*100:5.2f}% AUC={mv['auc']:.4f} | {mv['apcer_by_species']}")
        print(
            f"  {'Glance_LIGHT (5-cue still)':30s} | APCER_max={gl_amax*100:5.2f}% BPCER={gl_bpcer*100:5.2f}% | "
            f"HEAVY cue_unavail={float(np.mean(gl_unavail_te))*100:5.2f}%"
        )

    # Joint validation calibration & locked-threshold cross-evaluation across both datasets
    joint_val_scores = np.concatenate([quad_splits["celeba_spoof"]["val_scores"], quad_splits["lcc_fasd"]["val_scores"]])
    joint_val_labels = np.concatenate([quad_splits["celeba_spoof"]["val_labels"], quad_splits["lcc_fasd"]["val_labels"]])
    joint_val_species = np.concatenate([quad_splits["celeba_spoof"]["val_species"], quad_splits["lcc_fasd"]["val_species"]])
    th_joint_val = calibrate_threshold_on_val(joint_val_scores, joint_val_labels, joint_val_species, max_apcer=0.16)

    locked_by_ds: dict[str, Any] = {}
    joint_by_ds: dict[str, Any] = {}
    for ds_name in ["celeba_spoof", "lcc_fasd"]:
        qs = quad_splits[ds_name]
        locked_by_ds[ds_name] = iso_metrics(qs["test_scores"], qs["test_labels"], qs["test_species"], LOCKED_PAD_THRESHOLD)
        joint_by_ds[ds_name] = iso_metrics(qs["test_scores"], qs["test_labels"], qs["test_species"], th_joint_val)

    locked_selection = {
        "threshold": LOCKED_PAD_THRESHOLD,
        "score_space": "logit",
        "weights": LOCKED_PAD_WEIGHTS,
        "by_dataset": locked_by_ds,
        "joint_val_calibrated": {
            "threshold": round(th_joint_val, 5),
            "by_dataset": joint_by_ds,
        },
    }

    latency = benchmark_pad_latencies(runners)
    payload = {"datasets": datasets_out, "locked_selection": locked_selection, "latency": latency}
    out_json = RESULTS_DIR / "pad_results.json"
    out_md = RESULTS_DIR / "pad_results.md"
    out_json.write_text(json.dumps(payload, indent=2))
    write_markdown_report(payload, out_md)
    print(f"\nSaved:\n  {out_json}\n  {out_md}")


if __name__ == "__main__":
    main()
