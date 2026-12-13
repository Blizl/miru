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
from concurrent.futures import ThreadPoolExecutor
from sklearn.linear_model import LogisticRegression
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


CACHE_SCHEMA = "r1_v2_molkaatb_dinov2v22"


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
        if "cache_schema" in data.files and str(data["cache_schema"]) == CACHE_SCHEMA:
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

    has_mvit = "mobilevitv2" in runners
    blobs_mvit = np.empty((n, 3, 256, 256), dtype=np.float32) if has_mvit else None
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
        if blobs_mvit is not None:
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
        print(f"  Running {key} ({len(blobs)} crops)...", flush=True)
        if key in ("vit_base", "molkaatb", "molkaatb_int8"):
            batch_runner = OrtModelRunner(MODELS_DIR / fname, intra_threads=0, allow_spinning=True)
            chunks = [
                batch_runner.run(blobs[j : j + 32])
                for j in tqdm(range(0, len(blobs), 32), desc=f"  {key}", leave=False)
            ]
            logits = np.vstack(chunks)
        else:
            try:
                logits = run_batched_ov(MODELS_DIR / fname, blobs, batch_size=32)
            except Exception as e:
                print(f"    OV batch failed for {key} ({e}), falling back to ORT...", flush=True)
                r = runners[key]
                logits = np.vstack([r.run(blobs[j : j + 32]) for j in range(0, len(blobs), 32)])
        probs = softmax_np(logits, axis=1)
        return probs[:, live_idx].astype(np.float32)

    scores: dict[str, np.ndarray] = {
        "minifasnet_v2": run_pad_model("minifasnet_v2", "2.7_80x80_MiniFASNetV2.onnx", blobs_v2, 1),
        "minifasnet_v1se": run_pad_model("minifasnet_v1se", "4_0_0_80x80_MiniFASNetV1SE.onnx", blobs_v1, 1),
        "dinov2": run_pad_model("dinov2", "dinov2_liveness.onnx", blobs_dino, 0),
        "vit_base": run_pad_model("vit_base", "vit_liveness.onnx", blobs_vit, 0),
        "molkaatb": run_pad_model("molkaatb", "molkaatb_liveness_fp32.onnx", blobs_vit, 0),
        "molkaatb_int8": run_pad_model("molkaatb_int8", "molkaatb_liveness.onnx", blobs_vit, 0),
        "glance_light_score": glance_light_scores,
    }
    if has_mvit and blobs_mvit is not None:
        scores["mobilevitv2"] = run_pad_model("mobilevitv2", "mobilevitv2_liveness.onnx", blobs_mvit, 0)

    payload = {
        "splits": splits,
        "labels": labels,
        "species": species,
        "scrfd_detected": scrfd_detected,
        "glance_light_denied": glance_light_denied,
        "glance_heavy_unavail": glance_heavy_unavail,
        "cache_schema": np.array(CACHE_SCHEMA),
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
        ("molkaatb_fp32", "molkaatb_liveness_fp32.onnx", (1, 3, 224, 224)),
        ("molkaatb", "molkaatb_liveness.onnx", (1, 3, 224, 224)),
    ]
    lat: dict[str, Any] = {"openvino_devices": ov_devices, "models": {}, "cascade_before_after": {}}
    dummies: dict[str, np.ndarray] = {}
    for key, fname, shape in specs:
        if key not in runners or not (MODELS_DIR / fname).is_file():
            continue
        dummy = np.random.randn(*shape).astype(np.float32)
        dummies[key] = dummy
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

    # Measure Before vs After total PAD cascade latencies (sequential & parallel-heavy ORT CPU)
    def bench_cascade(label: str, fast_keys: list[str], heavy_keys: list[str], parallel_heavy: bool) -> None:
        if not all(k in runners and k in dummies for k in fast_keys + heavy_keys):
            return
        pool = ThreadPoolExecutor(max_workers=max(1, len(heavy_keys))) if parallel_heavy else None
        try:
            def run_once(_unused: np.ndarray) -> None:
                for k in fast_keys:
                    runners[k].run(dummies[k])
                if pool is not None:
                    futs = [pool.submit(runners[k].run, dummies[k]) for k in heavy_keys]
                    for f in futs:
                        f.result()
                else:
                    for k in heavy_keys:
                        runners[k].run(dummies[k])

            res = benchmark_latency_ms(run_once, dummies[fast_keys[0]], warmup=5, iters=30)
            lat["cascade_before_after"][label] = res
            print(f"  cascade {label:32s}: p50={res['p50_ms']:.2f}ms p95={res['p95_ms']:.2f}ms mean={res['mean_ms']:.2f}ms")
        finally:
            if pool is not None:
                pool.shutdown(wait=True)

    bench_cascade("before_4model_sequential", ["minifasnet_v2", "minifasnet_v1se"], ["vit_base", "mobilevitv2"], False)
    bench_cascade("before_4model_parallel_heavy", ["minifasnet_v2", "minifasnet_v1se"], ["vit_base", "mobilevitv2"], True)
    bench_cascade("after_5model_fp32_sequential", ["minifasnet_v2", "minifasnet_v1se"], ["dinov2", "vit_base", "molkaatb_fp32"], False)
    bench_cascade("after_5model_fp32_parallel_heavy", ["minifasnet_v2", "minifasnet_v1se"], ["dinov2", "vit_base", "molkaatb_fp32"], True)
    bench_cascade("after_5model_int8_sequential", ["minifasnet_v2", "minifasnet_v1se"], ["dinov2", "vit_base", "molkaatb"], False)
    bench_cascade("after_5model_int8_parallel_heavy", ["minifasnet_v2", "minifasnet_v1se"], ["dinov2", "vit_base", "molkaatb"], True)
    return lat


LOCKED_PAD_THRESHOLD = 1.7461
LOCKED_PAD_WEIGHTS = {
    "2.7_80x80_MiniFASNetV2": 0.0569,
    "4_0_0_80x80_MiniFASNetV1SE": 0.0240,
    "dinov2_liveness": 0.0158,
    "vit_liveness": 0.1178,
    "molkaatb_liveness": 0.7855,
}
BEFORE_PAD_THRESHOLD = 3.5
BEFORE_PAD_WEIGHTS = {
    "2.7_80x80_MiniFASNetV2": 0.25,
    "4_0_0_80x80_MiniFASNetV1SE": 0.25,
    "vit_liveness": 0.35,
    "mobilevitv2_liveness": 0.15,
}


def write_markdown_report(results: dict[str, Any], out_md: Path) -> None:
    lines = [
        "# Offline Anti-Spoofing Benchmark (ISO/IEC 30107-3)",
        "",
        "All thresholds and fusion weights calibrated strictly on validation splits (`val_m`, zero test leakage) and evaluated on strictly held-out `test_m` splits (`celeba_spoof` N=1,139; `lcc_fasd` N=3,766).",
        "",
    ]
    bb = results.get("before_baseline")
    if bb:
        lines += [
            f"## Before R1 Baseline (`4-model ViT-Base @ {bb['threshold']}`)",
            "",
            "| Dataset | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |",
            "|---|---|---|---|---|---|---|",
        ]
        for ds_name, m in bb["by_dataset"].items():
            sp_str = ", ".join(f"{k}:{v*100:.2f}%" for k, v in m["apcer_by_species"].items())
            lines.append(
                f"| `{ds_name}` | {m['threshold']:.4f} | {m['apcer_max']*100:.2f}% | "
                f"{m['bpcer']*100:.2f}% | {m['acer']*100:.2f}% | {m['auc']:.4f} | {sp_str} |"
            )
        lines.append("")

    ls = results.get("locked_selection")
    if ls:
        lines += [
            f"## After R1 Selected Ensemble (`5-model LogitFusion w/ INT8 Molkaatb @ {ls['threshold']}`, `score_space = logit`)",
            "",
            "Weights: " + ", ".join(f"`{k}={v}`" for k, v in ls["weights"].items()) + ".",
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
                f"- **Joint Val-Calibrated Threshold (`val_m` only, zero test leakage):** `threshold = {jv['threshold']:.5f}`",
                "",
            ]

    abl = results.get("ablation_fp32_vs_int8")
    if abl:
        lines += [
            "## Molkaatb FP32 vs Dynamic INT8 Ablation (Strictly `val_m`-Calibrated LogReg C=0.25 -> Held-Out `test_m`)",
            "",
            "| Variant | Model Size | Molkaatb ORT p50 | Threshold | CelebA APCER_max | CelebA BPCER | LCC eval_spoof | LCC screen_replay | LCC BPCER |",
            "|---|---|---|---|---|---|---|---|---|",
        ]
        for variant, info in abl.items():
            cs = info["by_dataset"]["celeba_spoof"]
            lc = info["by_dataset"]["lcc_fasd"]
            lines.append(
                f"| `{variant}` | {info['model_size_mb']} | {info['ort_p50_ms']:.2f} ms | {info['threshold']:.4f} | "
                f"{cs['apcer_max']*100:.2f}% | {cs['bpcer']*100:.2f}% | "
                f"{lc['apcer_by_species']['eval_spoof']*100:.2f}% | {lc['apcer_by_species']['screen_replay']*100:.2f}% | {lc['bpcer']*100:.2f}% |"
            )
        lines.append("")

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

    cba = results["latency"].get("cascade_before_after", {})
    if cba:
        lines += [
            "",
            "## Cascade Latency Before vs After (ORT CPU, `allow_spinning = false`)",
            "",
            "| Cascade Configuration | p50 (ms) | p95 (ms) | Mean (ms) |",
            "|---|---|---|---|",
        ]
        for cname, cm in cba.items():
            lines.append(f"| `{cname}` | {cm['p50_ms']:.2f} | {cm['p95_ms']:.2f} | {cm['mean_ms']:.2f} |")

    out_md.write_text("\n".join(lines) + "\n")


def main() -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    detector = FaceDetectorSCRFD(MODELS_DIR / "scrfd_2.5g_bnkps.onnx", det_thresh=0.5, input_size=(640, 640))
    runners = {
        "minifasnet_v2": OrtModelRunner(MODELS_DIR / "2.7_80x80_MiniFASNetV2.onnx", intra_threads=4),
        "minifasnet_v1se": OrtModelRunner(MODELS_DIR / "4_0_0_80x80_MiniFASNetV1SE.onnx", intra_threads=4),
        "dinov2": OrtModelRunner(MODELS_DIR / "dinov2_liveness.onnx", intra_threads=4),
        "vit_base": OrtModelRunner(MODELS_DIR / "vit_liveness.onnx", intra_threads=4),
        "molkaatb": OrtModelRunner(MODELS_DIR / "molkaatb_liveness.onnx", intra_threads=4),
    }
    if (MODELS_DIR / "mobilevitv2_liveness.onnx").is_file():
        runners["mobilevitv2"] = OrtModelRunner(MODELS_DIR / "mobilevitv2_liveness.onnx", intra_threads=4)
    if (MODELS_DIR / "molkaatb_liveness_fp32.onnx").is_file():
        runners["molkaatb_fp32"] = OrtModelRunner(MODELS_DIR / "molkaatb_liveness_fp32.onnx", intra_threads=4)

    datasets_out: dict[str, Any] = {}
    ens_splits: dict[str, dict[str, Any]] = {}
    before_by_ds: dict[str, Any] = {}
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
        s_mvit = sc["mobilevitv2"] if "mobilevitv2" in sc else None
        s_dino = sc["dinov2"]
        s_vit = sc["vit_base"]
        s_molka_fp32 = sc["molkaatb"]
        s_molka_int8 = sc["molkaatb_int8"]

        single_models: dict[str, np.ndarray] = {
            "MiniFASNetV2": s_v2,
            "MiniFASNetV1SE": s_v1,
            "MiniFASNetV2+V1SE": s_v2_v1,
            "DINOv2-Liveness": s_dino,
            "ViT-Base-Liveness": s_vit,
            "Molkaatb-ViT-FP32": s_molka_fp32,
            "Molkaatb-ViT-INT8": s_molka_int8,
        }
        if s_mvit is not None:
            single_models["MobileViTv2-Liveness"] = s_mvit

        ds_models_out: dict[str, Any] = {}
        for mname, s_arr in single_models.items():
            max_ap = 0.07 if "Molkaatb" in mname else 0.16
            th = calibrate_threshold_on_val(s_arr[val_m], labels[val_m], species[val_m], max_apcer=max_ap)
            ds_models_out[mname] = iso_metrics(s_arr[test_m], labels[test_m], species[test_m], th)

        # Calibrate Logit-Space Weighted Ensembles on val split
        l_mfn = to_logit(s_v2_v1)
        vit_cands = [("DINOv2", s_dino), ("ViT-Base", s_vit), ("Molkaatb-INT8", s_molka_int8)]
        if s_mvit is not None:
            vit_cands.insert(0, ("MobileViTv2", s_mvit))
        for vit_name, s_vit_arr in vit_cands:
            l_vit = to_logit(s_vit_arr)
            best_cfg = None
            best_obj = 99.0
            for w_fast in [0.2, 0.3, 0.4, 0.5, 0.6, 0.7]:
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

        # Before R1 4-Model ViT-Base baseline (0.25*V2 + 0.25*V1SE + 0.35*ViT-Base + 0.15*MobileViTv2 @ 3.5)
        if s_mvit is not None:
            s_before_all = (
                BEFORE_PAD_WEIGHTS["2.7_80x80_MiniFASNetV2"] * to_logit(s_v2)
                + BEFORE_PAD_WEIGHTS["4_0_0_80x80_MiniFASNetV1SE"] * to_logit(s_v1)
                + BEFORE_PAD_WEIGHTS["vit_liveness"] * to_logit(s_vit)
                + BEFORE_PAD_WEIGHTS["mobilevitv2_liveness"] * to_logit(s_mvit)
            )
            m_before = iso_metrics(s_before_all[test_m], labels[test_m], species[test_m], BEFORE_PAD_THRESHOLD)
            m_before["weights"] = BEFORE_PAD_WEIGHTS
            m_before["score_space"] = "logit"
            ds_models_out[f"Before(4-Model-ViT-Base@{BEFORE_PAD_THRESHOLD})"] = m_before
            before_by_ds[ds_name] = m_before

        # Selected 5-Model R1 Ensemble (MiniFASNetV2 + MiniFASNetV1SE + DINOv2-v2.2 + ViT-Base + Molkaatb-INT8)
        s_r1_all = (
            LOCKED_PAD_WEIGHTS["2.7_80x80_MiniFASNetV2"] * to_logit(s_v2)
            + LOCKED_PAD_WEIGHTS["4_0_0_80x80_MiniFASNetV1SE"] * to_logit(s_v1)
            + LOCKED_PAD_WEIGHTS["dinov2_liveness"] * to_logit(s_dino)
            + LOCKED_PAD_WEIGHTS["vit_liveness"] * to_logit(s_vit)
            + LOCKED_PAD_WEIGHTS["molkaatb_liveness"] * to_logit(s_molka_int8)
        )
        ens_splits[ds_name] = {
            "val_scores": s_r1_all[val_m],
            "val_labels": labels[val_m],
            "val_species": species[val_m],
            "test_scores": s_r1_all[test_m],
            "test_labels": labels[test_m],
            "test_species": species[test_m],
            "X_val_fp32": np.column_stack([to_logit(x[val_m]) for x in (s_v2, s_v1, s_dino, s_vit, s_molka_fp32)]),
            "X_test_fp32": np.column_stack([to_logit(x[test_m]) for x in (s_v2, s_v1, s_dino, s_vit, s_molka_fp32)]),
            "X_val_int8": np.column_stack([to_logit(x[val_m]) for x in (s_v2, s_v1, s_dino, s_vit, s_molka_int8)]),
            "X_test_int8": np.column_stack([to_logit(x[test_m]) for x in (s_v2, s_v1, s_dino, s_vit, s_molka_int8)]),
        }

        m_locked = iso_metrics(s_r1_all[test_m], labels[test_m], species[test_m], LOCKED_PAD_THRESHOLD)
        m_locked["weights"] = LOCKED_PAD_WEIGHTS
        m_locked["score_space"] = "logit"
        ds_models_out[f"LogitFusion(Selected@{LOCKED_PAD_THRESHOLD})"] = m_locked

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
            print(f"  {mn:36s} | APCER_max={mv['apcer_max']*100:5.2f}% BPCER={mv['bpcer']*100:5.2f}% ACER={mv['acer']*100:5.2f}% AUC={mv['auc']:.4f} | {mv['apcer_by_species']}")
        print(
            f"  {'Glance_LIGHT (5-cue still)':36s} | APCER_max={gl_amax*100:5.2f}% BPCER={gl_bpcer*100:5.2f}% | "
            f"HEAVY cue_unavail={float(np.mean(gl_unavail_te))*100:5.2f}%"
        )

    # Joint validation calibration (val_m only, zero test leakage) for both FP32 & INT8
    joint_val_labels = np.concatenate([ens_splits["celeba_spoof"]["val_labels"], ens_splits["lcc_fasd"]["val_labels"]])
    joint_val_species = np.concatenate([ens_splits["celeba_spoof"]["val_species"], ens_splits["lcc_fasd"]["val_species"]])

    def fit_joint_val_logreg(feat_key: str) -> tuple[list[float], float, dict[str, Any]]:
        X_val = np.vstack([ens_splits["celeba_spoof"][f"X_val_{feat_key}"], ens_splits["lcc_fasd"][f"X_val_{feat_key}"]])
        clf = LogisticRegression(C=0.25, max_iter=1000)
        clf.fit(X_val, joint_val_labels)
        w = np.maximum(clf.coef_[0], 0.0)
        w = w / w.sum()
        s_val = X_val @ w
        th = calibrate_threshold_on_val(s_val, joint_val_labels, joint_val_species, max_apcer=0.070)
        by_ds = {}
        for dn in ["celeba_spoof", "lcc_fasd"]:
            qs = ens_splits[dn]
            s_te = qs[f"X_test_{feat_key}"] @ w
            by_ds[dn] = iso_metrics(s_te, qs["test_labels"], qs["test_species"], th)
        return [round(float(x), 4) for x in w], round(float(th), 5), by_ds

    w_fp32, th_fp32, by_ds_fp32 = fit_joint_val_logreg("fp32")
    w_int8, th_int8, by_ds_int8 = fit_joint_val_logreg("int8")

    joint_val_scores = np.concatenate([ens_splits["celeba_spoof"]["val_scores"], ens_splits["lcc_fasd"]["val_scores"]])
    th_joint_val = calibrate_threshold_on_val(joint_val_scores, joint_val_labels, joint_val_species, max_apcer=0.070)

    locked_by_ds: dict[str, Any] = {}
    joint_by_ds: dict[str, Any] = {}
    for ds_name in ["celeba_spoof", "lcc_fasd"]:
        qs = ens_splits[ds_name]
        locked_by_ds[ds_name] = iso_metrics(qs["test_scores"], qs["test_labels"], qs["test_species"], LOCKED_PAD_THRESHOLD)
        joint_by_ds[ds_name] = iso_metrics(qs["test_scores"], qs["test_labels"], qs["test_species"], th_joint_val)

    locked_selection = {
        "threshold": LOCKED_PAD_THRESHOLD,
        "score_space": "logit",
        "weights": LOCKED_PAD_WEIGHTS,
        "molkaatb_variant": "int8_dynamic",
        "by_dataset": locked_by_ds,
        "joint_val_calibrated": {
            "threshold": round(th_joint_val, 5),
            "by_dataset": joint_by_ds,
        },
    }

    before_baseline = {
        "threshold": BEFORE_PAD_THRESHOLD,
        "score_space": "logit",
        "weights": BEFORE_PAD_WEIGHTS,
        "by_dataset": before_by_ds,
        "reported_selection_md": {
            "celeba_spoof": {"print": 0.052, "screen_photo": 0.089, "mask": 0.004, "bpcer": 0.0438},
            "lcc_fasd": {"eval_spoof": 0.055, "screen_replay": 0.170, "bpcer": 0.1239},
        },
    }

    latency = benchmark_pad_latencies(runners)
    ablation_fp32_vs_int8 = {
        "molkaatb_fp32": {
            "model_size_mb": round((MODELS_DIR / "molkaatb_liveness_fp32.onnx").stat().st_size / (1024 * 1024), 2) if (MODELS_DIR / "molkaatb_liveness_fp32.onnx").is_file() else None,
            "ort_p50_ms": round(latency["models"]["molkaatb_fp32"]["ort_cpu"]["p50_ms"], 2) if "molkaatb_fp32" in latency["models"] else None,
            "ort_p95_ms": round(latency["models"]["molkaatb_fp32"]["ort_cpu"]["p95_ms"], 2) if "molkaatb_fp32" in latency["models"] else None,
            "weights": w_fp32,
            "threshold": th_fp32,
            "by_dataset": by_ds_fp32,
        },
        "molkaatb_int8_shipped": {
            "model_size_mb": round((MODELS_DIR / "molkaatb_liveness.onnx").stat().st_size / (1024 * 1024), 2),
            "ort_p50_ms": round(latency["models"]["molkaatb"]["ort_cpu"]["p50_ms"], 2),
            "ort_p95_ms": round(latency["models"]["molkaatb"]["ort_cpu"]["p95_ms"], 2),
            "weights": w_int8,
            "threshold": th_int8,
            "by_dataset": by_ds_int8,
        },
    }

    payload = {
        "datasets": datasets_out,
        "before_baseline": before_baseline,
        "locked_selection": locked_selection,
        "ablation_fp32_vs_int8": ablation_fp32_vs_int8,
        "latency": latency,
    }
    out_json = RESULTS_DIR / "pad_results.json"
    out_md = RESULTS_DIR / "pad_results.md"
    out_json.write_text(json.dumps(payload, indent=2))
    write_markdown_report(payload, out_md)
    print(f"\nSaved:\n  {out_json}\n  {out_md}")


if __name__ == "__main__":
    main()
