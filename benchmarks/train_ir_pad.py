"""Train, export, quantize, and evaluate a dedicated MIT-licensed IR PAD model on GPU.

Backbone:
  - timm `convnext_tiny.fb_in22k_ft_in1k` (MIT license, 27.8M params)
  - Exact production crop parity: `common_vision.silent_face_crop(scale=1.2, out_size=224)`
  - Input: 3-channel replicated monochrome RGB, `norm="half"` ((x/255 - 0.5) / 0.5)
  - Output: 2-logit `[live, spoof]` (`live_index=0`, `spoof_index=1`)

Zero-leakage protocol:
  - Reuses `train_pad.load_eval_manifests_and_splits()` so ZERO `val_m` or `test_m`
    subjects/files from CelebA-Spoof or LCC-FASD ever enter training.
  - Reuses `bench_ir.build_cbsr_nir_splits(seed=42)` (60% train / 20% val / 20% test by
    subject ID) so ZERO val/test subjects from CBSR-NIR-Face ever enter training.
  - Hard assertions verify 0 overlapping filenames and 0 overlapping subjects across all datasets.
  - Threshold (`ir_threshold`, logit space) is calibrated ONLY on the validation splits
    before a single held-out evaluation on the test splits.

Usage:
  python train_ir_pad.py --prepare-data --work-dir /tmp/miru_ir_pad_train
  python train_ir_pad.py --train --work-dir /tmp/miru_ir_pad_train --epochs 8
  python train_ir_pad.py --export --work-dir /tmp/miru_ir_pad_train
  python train_ir_pad.py --eval-test --work-dir /tmp/miru_ir_pad_train
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
import os
import random
import shutil
import struct
import sys
import threading
import time
import types
import zipfile
import zlib
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import Any, Optional

import cv2
import numpy as np
import onnx
import onnxruntime as ort
import requests
import timm
import torch
import torch.nn as nn
import torch.nn.functional as F
from huggingface_hub import hf_hub_url
from onnxruntime.quantization import QuantType, quantize_dynamic
from sklearn.metrics import roc_auc_score
from torch.utils.data import DataLoader, Dataset, WeightedRandomSampler
from tqdm import tqdm

BENCH_DIR = Path(__file__).resolve().parent
REPO_ROOT = BENCH_DIR.parent
REPO_MODELS_DIR = REPO_ROOT / "models"
sys.path.insert(0, str(BENCH_DIR))

# Allow CUDA training overlay (without openvino/insightface) to import common_vision/train_pad/bench_ir
_missing_roots = {
    r for r in ("openvino", "insightface") if r not in sys.modules and importlib.util.find_spec(r) is None
}
for _opt_mod in ("openvino", "insightface", "insightface.model_zoo", "insightface.model_zoo.scrfd"):
    if _opt_mod.split(".")[0] in _missing_roots and _opt_mod not in sys.modules:
        _m = types.ModuleType(_opt_mod)
        if _opt_mod.endswith(".scrfd"):
            _m.SCRFD = object  # type: ignore[attr-defined]
        sys.modules[_opt_mod] = _m

from bench_ir import build_cbsr_nir_splits  # noqa: E402
from common_vision import (  # noqa: E402
    DATASETS_DIR,
    FaceDetectorSCRFD,
    OrtModelRunner,
    benchmark_latency_ms,
    silent_face_crop,
    softmax_np,
)
from train_pad import (  # noqa: E402
    _assert_single_file_onnx,
    _get_lcc_subj,
    apply_3d_perspective_and_bbox,
    detect_bbox_xywh,
    extract_context_crop,
    focal_smooth_ce_loss,
    iso_metrics,
    load_eval_manifests_and_splits,
    seed_everything,
    sha256_file,
    to_logit,
)


def bgr_to_gray_u8(img_bgr: np.ndarray) -> np.ndarray:
    if img_bgr.ndim == 2:
        return img_bgr
    return cv2.cvtColor(img_bgr, cv2.COLOR_BGR2GRAY)


def bgr_to_pseudo_nir_gray(img_bgr: np.ndarray, rng: np.random.Generator) -> np.ndarray:
    """Convert BGR image to single-channel monochrome luminance or Red-weighted pseudo-NIR."""
    if img_bgr.ndim == 2:
        return img_bgr
    if rng.random() < 0.50:
        return cv2.cvtColor(img_bgr, cv2.COLOR_BGR2GRAY)
    # 850nm NIR reflects strongly from skin/lips (closer to Red channel than Blue)
    w_r = float(rng.uniform(0.50, 0.88))
    w_g = float(rng.uniform(0.10, min(0.45, 1.0 - w_r)))
    w_b = max(0.0, 1.0 - w_r - w_g)
    b = img_bgr[:, :, 0].astype(np.float32)
    g = img_bgr[:, :, 1].astype(np.float32)
    r = img_bgr[:, :, 2].astype(np.float32)
    gray = np.clip(w_r * r + w_g * g + w_b * b, 0.0, 255.0).astype(np.uint8)
    return gray


def synthesize_dark_nir_screen(gray_224: np.ndarray, rng: np.random.Generator, mode: str = "random") -> np.ndarray:
    """Simulate a real 850nm IR camera viewing a phone/laptop screen (emits 0 IR light).

    Produces a pitch-black / near-black glass pane (intensity 0-15) with optional faint
    ambient/IR-LED specular reflection or dim ghost reflection of a face.
    """
    h, w = gray_224.shape[:2]
    if mode == "random":
        mode = "ghost" if rng.random() < 0.70 else "glare"

    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    if mode == "ghost":
        # Dim ghost reflection (max intensity 4..15) + faint glossy glass gradient
        peak = float(rng.uniform(4.0, 15.0))
        base = (gray_224.astype(np.float32) / 255.0) * peak
        if rng.random() < 0.5:
            base = cv2.GaussianBlur(base, (5, 5), sigmaX=1.2)
    else:
        # Near-black glass pane (0..10) with ambient diagonal sheen
        base = np.full((h, w), float(rng.uniform(0.0, 5.0)), dtype=np.float32)
        angle = float(rng.uniform(0.0, math.pi))
        grad = (np.cos(angle) * (xx / w - 0.5) + np.sin(angle) * (yy / h - 0.5)) * float(rng.uniform(3.0, 10.0))
        base = np.clip(base + grad + 3.0, 0.0, 15.0)

    # Optional faint active-IR LED specular reflection blob on glass
    if rng.random() < 0.65:
        cx = float(rng.uniform(0.15, 0.85)) * w
        cy = float(rng.uniform(0.15, 0.85)) * h
        sx = float(rng.uniform(0.12, 0.40)) * w
        sy = float(rng.uniform(0.12, 0.40)) * h
        amp = float(rng.uniform(2.0, 11.0))
        blob = amp * np.exp(-0.5 * (((xx - cx) / sx) ** 2 + ((yy - cy) / sy) ** 2))
        base = base + blob

    # Realistic IR camera dark-frame read noise
    noise = rng.normal(0.0, float(rng.uniform(0.8, 2.8)), size=(h, w)).astype(np.float32)
    out = np.clip(base + noise, 0.0, 18.0).astype(np.uint8)
    return out


def apply_active_ir_spotlight(gray_f: np.ndarray, rng: np.random.Generator, strength_range: tuple[float, float]) -> np.ndarray:
    """Apply radial active-IR frontal LED spotlight falloff (brighter near face center, darker corners)."""
    h, w = gray_f.shape[:2]
    cx = float(rng.uniform(0.35, 0.65)) * w
    cy = float(rng.uniform(0.30, 0.65)) * h
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    r2 = ((xx - cx) / (0.65 * w)) ** 2 + ((yy - cy) / (0.65 * h)) ** 2
    strength = float(rng.uniform(*strength_range))
    gain = np.clip(1.0 + strength * (0.35 - r2), 0.40, 1.35)
    return gray_f * gain


def apply_specular_hotspot(gray_f: np.ndarray, rng: np.random.Generator, max_amp: float = 55.0) -> np.ndarray:
    """Apply localized IR LED specular glare/washout hotspot (common on glossy paper, plastic masks, screens)."""
    h, w = gray_f.shape[:2]
    cx = float(rng.uniform(0.15, 0.85)) * w
    cy = float(rng.uniform(0.15, 0.85)) * h
    sx = float(rng.uniform(0.10, 0.35)) * w
    sy = float(rng.uniform(0.10, 0.35)) * h
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    amp = float(rng.uniform(15.0, max_amp))
    glare = amp * np.exp(-0.5 * (((xx - cx) / sx) ** 2 + ((yy - cy) / sy) ** 2))
    return gray_f + glare


def apply_y16_stretch_and_gamma(gray_u8: np.ndarray, rng: np.random.Generator) -> np.ndarray:
    """Simulate Y16 10-bit auto-gain contrast stretch + gamma jitter (0.55 - 1.60)."""
    f = gray_u8.astype(np.float32)
    if rng.random() < 0.45:
        # Percentile stretch mimicking 10-bit Y16 -> Y8 dynamic range mapping
        lo = float(np.percentile(f, float(rng.uniform(0.5, 4.0))))
        hi = float(np.percentile(f, float(rng.uniform(96.0, 99.5))))
        if hi - lo > 20.0:
            f = np.clip((f - lo) * (255.0 / (hi - lo)), 0.0, 255.0)
    gamma = float(rng.uniform(0.55, 1.60))
    f = ((np.clip(f, 0.0, 255.0) / 255.0) ** (1.0 / gamma)) * 255.0
    contrast = float(rng.uniform(0.80, 1.25))
    bias = float(rng.uniform(-16.0, 16.0))
    mean_v = float(f.mean())
    f = (f - mean_v) * contrast + mean_v + bias
    return np.clip(f, 0.0, 255.0).astype(np.uint8)


def augment_ir_and_crop(
    ctx_bgr: np.ndarray,
    bbox_xywh: list[float],
    dataset: str,
    species: str,
    rng: np.random.Generator,
) -> np.ndarray:
    """Apply NIR-domain-adapted augmentations and exact silent_face_crop(scale=1.2, out_size=224).

    Returns 3-channel replicated monochrome uint8 RGB image [224, 224, 3].
    """
    img = ctx_bgr
    x, y, bw, bh = [float(v) for v in bbox_xywh]
    is_replay = species in ("screen_replay", "screen_photo")
    is_real_nir = (dataset == "cbsr_nir")

    # 1. Horizontal flip (p=0.5)
    if rng.random() < 0.5:
        h, w = img.shape[:2]
        img = cv2.flip(img, 1)
        x = w - (x + bw)

    # 2. 3D perspective warp: +/-25 deg pitch (laptop lid tilt), +/-15 deg yaw/roll
    if rng.random() < 0.75:
        pitch = float(rng.uniform(-25.0, 25.0))
        yaw = float(rng.uniform(-15.0, 15.0))
        roll = float(rng.uniform(-15.0, 15.0))
        img, (x, y, bw, bh) = apply_3d_perspective_and_bbox(img, [x, y, bw, bh], pitch, yaw, roll)

    # 3. Slight bbox detector jitter (+/-5% scale, +/-4% shift)
    if rng.random() < 0.65:
        sx = float(rng.uniform(0.95, 1.05))
        sy = float(rng.uniform(0.95, 1.05))
        dx = float(rng.uniform(-0.04, 0.04)) * bw
        dy = float(rng.uniform(-0.04, 0.04)) * bh
        cx, cy = x + bw * 0.5 + dx, y + bh * 0.5 + dy
        bw, bh = max(8.0, bw * sx), max(8.0, bh * sy)
        x, y = cx - bw * 0.5, cy - bh * 0.5

    # 4. Exact production silent_face_crop(scale=1.2, out_size=224)
    crop_bgr = silent_face_crop(img, [x, y, bw, bh], scale=1.2, out_size=224)

    # 5. Convert to single-channel monochrome / pseudo-NIR
    if is_real_nir:
        gray = bgr_to_gray_u8(crop_bgr)
    else:
        gray = bgr_to_pseudo_nir_gray(crop_bgr, rng)

    # Special case: pitch-black NIR screen spoof (explicit synthetic species OR 15% of screen spoofs)
    if species == "dark_screen" or (is_replay and rng.random() < 0.15):
        gray = synthesize_dark_nir_screen(gray, rng, mode="random")
        return np.repeat(gray[:, :, None], 3, axis=2)

    # 6. Downscale-then-upscale (simulates 320x240 / 480x360 / 640x480 laptop IR cameras)
    #    Keep gentle on replay so high-frequency moire/bezel cues survive!
    if rng.random() < (0.25 if is_replay else 0.50):
        target_sz = int(rng.integers(168 if is_replay else 112, 220))
        small = cv2.resize(gray, (target_sz, target_sz), interpolation=cv2.INTER_AREA)
        gray = cv2.resize(small, (224, 224), interpolation=cv2.INTER_LINEAR)

    # 7. Species-aware active-IR illumination & reflectance physics
    f = gray.astype(np.float32)
    if species == "live":
        # Active-IR frontal LED spotlight radial falloff
        if rng.random() < (0.45 if is_real_nir else 0.60):
            f = apply_active_ir_spotlight(f, rng, strength_range=(0.15, 0.55))
    elif species in ("print", "eval_spoof"):
        # Flat reflectance / mild IR washout + occasional paper glare hotspot
        if rng.random() < 0.45:
            # Slight contrast compression mimicking flat paper NIR reflectance
            mean_v = float(f.mean())
            f = (f - mean_v) * float(rng.uniform(0.70, 1.05)) + mean_v + float(rng.uniform(-5.0, 22.0))
        if rng.random() < 0.35:
            f = apply_specular_hotspot(f, rng, max_amp=55.0)
    elif species == "mask":
        # Smooth plastic/silicone specular IR reflection
        if rng.random() < 0.45:
            f = apply_specular_hotspot(f, rng, max_amp=65.0)
        if rng.random() < 0.35:
            f = apply_active_ir_spotlight(f, rng, strength_range=(0.10, 0.40))
    elif is_replay:
        # Residual-contrast monochrome display + occasional faint glass glare
        if rng.random() < 0.35:
            f = apply_specular_hotspot(f, rng, max_amp=45.0)
    gray = np.clip(f, 0.0, 255.0).astype(np.uint8)

    # 8. Y16 10-bit contrast stretch & gamma jitter (0.55 - 1.60)
    if rng.random() < 0.80:
        gray = apply_y16_stretch_and_gamma(gray, rng)

    # 9. Random JPEG compression (quality 55-95)
    if rng.random() < 0.55:
        q = int(rng.integers(55, 96))
        ok, enc = cv2.imencode(".jpg", gray, [int(cv2.IMWRITE_JPEG_QUALITY), q])
        if ok:
            dec = cv2.imdecode(enc, cv2.IMREAD_GRAYSCALE)
            if dec is not None:
                gray = dec

    # 10. Active-IR sensor speckle (multiplicative) + additive Gaussian read noise
    if rng.random() < (0.25 if is_replay else 0.55):
        f = gray.astype(np.float32)
        if not is_replay and rng.random() < 0.45:
            # Subtle multiplicative laser/LED speckle
            speckle = rng.normal(1.0, float(rng.uniform(0.015, 0.055)), size=gray.shape).astype(np.float32)
            f = f * speckle
        sigma = float(rng.uniform(1.0, 3.0 if is_replay else 6.5))
        f = f + rng.normal(0.0, sigma, size=gray.shape).astype(np.float32)
        gray = np.clip(f, 0.0, 255.0).astype(np.uint8)

    return np.repeat(gray[:, :, None], 3, axis=2)


def gray_or_rgb_to_half_tensor(img: np.ndarray) -> torch.Tensor:
    if img.ndim == 2:
        img = np.repeat(img[:, :, None], 3, axis=2)
    arr = (img.astype(np.float32) / 255.0 - 0.5) / 0.5
    return torch.from_numpy(np.ascontiguousarray(np.transpose(arr, (2, 0, 1))))


def _assert_zero_leakage_ir(
    train_records: list[dict[str, Any]],
    lcc_forbidden_fnames: set[str],
    lcc_forbidden_subjs: set[str],
    cs_forbidden_subjs: set[str],
    cbsr_forbidden_subjs: set[str],
    cbsr_forbidden_fnames: set[str],
) -> None:
    lcc_tr = [r for r in train_records if r["dataset"] == "lcc_fasd"]
    cs_tr = [r for r in train_records if r["dataset"] == "celeba_spoof"]
    nir_tr = [r for r in train_records if r["dataset"] == "cbsr_nir"]
    assert not ({r["orig_fname"] for r in lcc_tr} & lcc_forbidden_fnames), "LEAKAGE: LCC filename overlap!"
    assert not ({r["subject_id"] for r in lcc_tr} & lcc_forbidden_subjs), "LEAKAGE: LCC subject overlap!"
    assert not ({r["subject_id"] for r in cs_tr} & cs_forbidden_subjs), "LEAKAGE: CelebA subject overlap!"
    assert not ({r["subject_id"] for r in nir_tr} & cbsr_forbidden_subjs), "LEAKAGE: CBSR-NIR subject overlap!"
    assert not ({r["orig_fname"] for r in nir_tr} & cbsr_forbidden_fnames), "LEAKAGE: CBSR-NIR filename overlap!"
    print(
        f"[security] ZERO-LEAKAGE ASSERTION PASSED "
        f"(train: cbsr_nir={len(nir_tr)}, lcc={len(lcc_tr)}, celeba={len(cs_tr)}; 0 filename & 0 subject overlaps).",
        flush=True,
    )


def prepare_ir_data(
    work_dir: Path,
    cbsr_dir: Path,
    lcc_zip: Path,
    celeba_quotas: dict[str, int],
) -> None:
    work_dir.mkdir(parents=True, exist_ok=True)
    eval_data = load_eval_manifests_and_splits()
    cbsr_splits = build_cbsr_nir_splits(cbsr_dir, seed=42)
    (work_dir / "cbsr_nir_splits.json").write_text(
        json.dumps(
            {
                "seed": cbsr_splits["seed"],
                "subject_counts": cbsr_splits["subject_counts"],
                "image_counts": cbsr_splits["image_counts"],
                "subjects_by_split": cbsr_splits["subjects_by_split"],
            },
            indent=2,
        )
    )

    detector = FaceDetectorSCRFD(
        REPO_MODELS_DIR / "scrfd_2.5g_bnkps.onnx",
        det_thresh=0.5,
        input_size=(480, 480),
        num_threads=4,
    )

    # 1. Precompute exact monochrome 224x224 eval crops (single-channel uint8 -> compact & RAM-safe!)
    eval_cache_path = work_dir / "ir_eval_crops_224.npz"
    if not eval_cache_path.exists():
        print("\n[prep] Precomputing exact monochrome silent_face_crop(scale=1.2, 224) for eval splits...", flush=True)
        payload: dict[str, Any] = {}

        # CelebA-Spoof & LCC-FASD val_m / test_m (monochrome grayscale)
        for ds_name, info in eval_data.items():
            recs = info["records"]
            crops = np.empty((len(recs), 224, 224), dtype=np.uint8)
            for i, rec in enumerate(tqdm(recs, desc=f"Eval mono crops {ds_name}")):
                img = cv2.imread(rec["abs_path"], cv2.IMREAD_COLOR)
                if img is None:
                    img = np.zeros((256, 256, 3), dtype=np.uint8)
                bbox, _ = detect_bbox_xywh(detector, img)
                patch = silent_face_crop(img, bbox, scale=1.2, out_size=224)
                crops[i] = cv2.cvtColor(patch, cv2.COLOR_BGR2GRAY)
            payload[f"{ds_name}_gray"] = crops
            payload[f"{ds_name}_labels"] = info["labels"]
            payload[f"{ds_name}_species"] = info["species"]
            payload[f"{ds_name}_val_m"] = info["val_m"]
            payload[f"{ds_name}_test_m"] = info["test_m"]

        # CBSR-NIR-Face real 850nm val & test splits
        for sp_name in ("val", "test"):
            recs = cbsr_splits["records_by_split"][sp_name]
            crops_list = []
            det_flags = []
            for rec in tqdm(recs, desc=f"Eval CBSR-NIR {sp_name}"):
                img = cv2.imread(rec["abs_path"], cv2.IMREAD_COLOR)
                if img is None:
                    continue
                bbox, detected = detect_bbox_xywh(detector, img)
                patch = silent_face_crop(img, bbox, scale=1.2, out_size=224)
                crops_list.append(cv2.cvtColor(patch, cv2.COLOR_BGR2GRAY))
                det_flags.append(detected)
            payload[f"cbsr_{sp_name}_gray"] = np.stack(crops_list, axis=0)
            payload[f"cbsr_{sp_name}_detected"] = np.array(det_flags, dtype=bool)

        # Deterministic simulated pitch-black NIR screen spoofs (strictly val from val_m, test from test_m!)
        rng_dark = np.random.default_rng(202604)
        for sp_name, mask_key in (("val", "val_m"), ("test", "test_m")):
            cs_m = payload[f"celeba_spoof_{mask_key}"] & (payload["celeba_spoof_species"] == "screen_photo")
            lc_m = payload[f"lcc_fasd_{mask_key}"] & (payload["lcc_fasd_species"] == "screen_replay")
            src_cs = payload["celeba_spoof_gray"][cs_m]
            src_lc = payload["lcc_fasd_gray"][lc_m]
            # Take up to 200 from each for balanced dark-screen evaluation
            idx_cs = rng_dark.choice(len(src_cs), size=min(200, len(src_cs)), replace=False)
            idx_lc = rng_dark.choice(len(src_lc), size=min(200, len(src_lc)), replace=False)
            dark_crops = []
            dark_modes = []
            for k, arr in enumerate(np.concatenate([src_cs[idx_cs], src_lc[idx_lc]], axis=0)):
                mode = "ghost" if (k % 2 == 0) else "glare"
                dark_crops.append(synthesize_dark_nir_screen(arr, rng_dark, mode=mode))
                dark_modes.append(f"dark_screen_{mode}")
            payload[f"dark_screen_{sp_name}_gray"] = np.stack(dark_crops, axis=0)
            payload[f"dark_screen_{sp_name}_modes"] = np.array(dark_modes, dtype=object)

        np.savez_compressed(eval_cache_path, **payload)
        print(f"[prep] Saved compact eval crops -> {eval_cache_path} ({eval_cache_path.stat().st_size / 1e6:.1f} MB)", flush=True)

    # Forbidden subjects & filenames (strict zero-leakage sets)
    lcc_forbidden_fnames = {Path(r["path"]).name for r in eval_data["lcc_fasd"]["records"]}
    lcc_forbidden_subjs = {r["subject_id"] for r in eval_data["lcc_fasd"]["records"]}
    cs_forbidden_subjs = {r["subject_id"] for r in eval_data["celeba_spoof"]["records"]}
    cbsr_forbidden_subjs = set(cbsr_splits["subjects_by_split"]["val"]) | set(cbsr_splits["subjects_by_split"]["test"])
    cbsr_forbidden_fnames = {
        r["fname"]
        for sp in ("val", "test")
        for r in cbsr_splits["records_by_split"][sp]
    }

    train_manifest_path = work_dir / "ir_train_manifest.jsonl"
    if train_manifest_path.exists():
        existing = [json.loads(l) for l in train_manifest_path.read_text().splitlines() if l.strip()]
        print(f"[prep] Reusing existing {train_manifest_path} ({len(existing)} training samples)", flush=True)
        _assert_zero_leakage_ir(
            existing, lcc_forbidden_fnames, lcc_forbidden_subjs, cs_forbidden_subjs,
            cbsr_forbidden_subjs, cbsr_forbidden_fnames,
        )
        return

    train_records: list[dict[str, Any]] = []

    # 2. Extract real 850nm NIR TRAIN subjects (CBSR-NIR-Face 60% train split) -> 384x384 context crops
    cbsr_ctx_dir = work_dir / "cbsr_train_ctx"
    cbsr_ctx_dir.mkdir(parents=True, exist_ok=True)
    cbsr_train_recs = cbsr_splits["records_by_split"]["train"]
    print(f"\n[prep] Extracting CBSR-NIR-Face TRAIN ({len(cbsr_train_recs)} real 850nm images)...", flush=True)
    cbsr_added = 0
    for rec in tqdm(cbsr_train_recs, desc="CBSR-NIR train crops"):
        assert rec["subject_id"] not in cbsr_forbidden_subjs
        img = cv2.imread(rec["abs_path"], cv2.IMREAD_COLOR)
        if img is None:
            continue
        bbox, detected = detect_bbox_xywh(detector, img)
        if not detected:
            continue
        ctx, inner_bbox = extract_context_crop(img, bbox, context_scale=2.2, out_size=384)
        out_rel = f"cbsr_train_ctx/{Path(rec['fname']).stem}.jpg"
        out_path = work_dir / out_rel
        if not out_path.exists():
            # Save single-channel grayscale JPEG quality 95 (compact & lossless for mono!)
            cv2.imwrite(str(out_path), cv2.cvtColor(ctx, cv2.COLOR_BGR2GRAY), [int(cv2.IMWRITE_JPEG_QUALITY), 95])
        train_records.append({
            "path": out_rel,
            "dataset": "cbsr_nir",
            "label": 1,
            "species": "live",
            "subject_id": rec["subject_id"],
            "orig_fname": rec["fname"],
            "bbox_xywh": [round(v, 2) for v in inner_bbox],
        })
        cbsr_added += 1
    print(f"[prep] CBSR-NIR train extracted: {cbsr_added} real 850nm live samples", flush=True)

    # Also register 350 synthetic dark-screen entries pointing to CBSR train crops (so pitch-black
    # reflections of CBSR faces are explicitly taught as spoof, preventing dataset-style shortcuts!)
    rng_ds = random.Random(42)
    cbsr_for_dark = rng_ds.sample(train_records[:cbsr_added], min(350, cbsr_added))
    for r in cbsr_for_dark:
        train_records.append({
            "path": r["path"],
            "dataset": "cbsr_nir",
            "label": 0,
            "species": "dark_screen",
            "subject_id": r["subject_id"],
            "orig_fname": r["orig_fname"],
            "bbox_xywh": r["bbox_xywh"],
        })

    # 3. Extract pure leak-free LCC-FASD TRAIN from lcc_fasd.zip -> 384x384 context crops, then delete zip!
    lcc_ctx_dir = work_dir / "lcc_train_ctx"
    lcc_ctx_dir.mkdir(parents=True, exist_ok=True)
    print(f"\n[prep] Streaming leak-free LCC-FASD TRAIN from {lcc_zip}...", flush=True)
    lcc_added = 0
    with zipfile.ZipFile(lcc_zip) as zf:
        avail = set(zf.namelist())

        def read_list(m: str) -> list[str]:
            return [l.strip().split("/")[-1] for l in zf.read(m).decode("utf-8", "replace").splitlines() if l.strip()]

        items: list[tuple[str, int, str, str]] = []
        for fn in read_list("LCC_FASD/CLIENT_TRAIN.txt"):
            subj = _get_lcc_subj(fn)
            if f"LCC_FASD/{fn}" in avail and fn not in lcc_forbidden_fnames and subj not in lcc_forbidden_subjs:
                items.append((fn, 1, "live", subj))
        for fn in read_list("LCC_FASD/IMPOSTER_TRAIN.txt"):
            subj = _get_lcc_subj(fn)
            if f"LCC_FASD/{fn}" in avail and fn not in lcc_forbidden_fnames and subj not in lcc_forbidden_subjs:
                sp = "screen_replay" if (fn.startswith("YOUTUBE_") or fn.startswith("FT720P_")) else "eval_spoof"
                items.append((fn, 0, sp, subj))

        for fn, label, sp, subj in tqdm(items, desc="LCC-FASD train crops"):
            raw = zf.read(f"LCC_FASD/{fn}")
            arr = np.frombuffer(raw, dtype=np.uint8)
            img = cv2.imdecode(arr, cv2.IMREAD_COLOR)
            if img is None:
                continue
            bbox, detected = detect_bbox_xywh(detector, img)
            if not detected:
                continue
            ctx, inner_bbox = extract_context_crop(img, bbox, context_scale=2.2, out_size=384)
            out_rel = f"lcc_train_ctx/{Path(fn).stem}.jpg"
            out_path = work_dir / out_rel
            if not out_path.exists():
                cv2.imwrite(str(out_path), ctx, [int(cv2.IMWRITE_JPEG_QUALITY), 92])
            train_records.append({
                "path": out_rel,
                "dataset": "lcc_fasd",
                "label": label,
                "species": sp,
                "subject_id": subj,
                "orig_fname": fn,
                "bbox_xywh": [round(v, 2) for v in inner_bbox],
            })
            lcc_added += 1
    print(f"[prep] LCC-FASD pure train extracted: {lcc_added} samples", flush=True)
    # Reclaim 4.9 GB in /tmp immediately!
    if lcc_zip.exists() and str(lcc_zip).startswith("/tmp/"):
        lcc_zip.unlink()
        print(f"[prep] Deleted temporary {lcc_zip} to keep /tmp lean.", flush=True)

    # 4. Stream leak-free CelebA-Spoof TRAIN via HTTP Range Zip64
    cs_ctx_dir = work_dir / "celeba_train_ctx"
    cs_ctx_dir.mkdir(parents=True, exist_ok=True)
    print(f"\n[prep] Streaming leak-free CelebA-Spoof TRAIN ({celeba_quotas}) via HTTP Range...", flush=True)
    part_size = 10737418240
    hf_urls = [
        hf_hub_url("namkuner/CelebA-Spoof-Dataset", f"data/part_{i:02d}.zip", repo_type="dataset")
        for i in range(8)
    ]
    resolved_urls = [requests.head(u, allow_redirects=True, timeout=30).url for u in hf_urls]
    p7_len = int(requests.head(resolved_urls[7], timeout=30).headers["Content-Length"])

    tls = threading.local()

    def get_sess() -> requests.Session:
        if not hasattr(tls, "s"):
            tls.s = requests.Session()
        return tls.s

    def read_global_range(start: int, length: int) -> bytes:
        out = bytearray()
        cur, rem = start, length
        s = get_sess()
        while rem > 0:
            pidx = cur // part_size
            poff = cur % part_size
            chunk = min(rem, part_size - poff)
            r = s.get(resolved_urls[pidx], headers={"Range": f"bytes={poff}-{poff + chunk - 1}"}, timeout=60)
            if r.status_code in (401, 403):
                resolved_urls[pidx] = requests.head(hf_urls[pidx], allow_redirects=True, timeout=30).url
                r = s.get(resolved_urls[pidx], headers={"Range": f"bytes={poff}-{poff + chunk - 1}"}, timeout=60)
            r.raise_for_status()
            out.extend(r.content)
            cur += chunk
            rem -= chunk
        return bytes(out)

    tail = read_global_range(7 * part_size + p7_len - 256, 256)
    loc = tail.rfind(b"PK\x06\x07")
    eocd64_off = struct.unpack("<Q", tail[loc + 8 : loc + 16])[0]
    eocd64 = read_global_range(eocd64_off, 56)
    cd_size, cd_off = struct.unpack("<QQ", eocd64[40:56])
    cd = read_global_range(cd_off, cd_size)

    entries: dict[str, tuple[int, int, int, int]] = {}
    pos = 0
    while pos < len(cd):
        if cd[pos : pos + 4] != b"PK\x01\x02":
            break
        comp_method, _, _, _, comp_sz, uncomp_sz, fn_len, ex_len, cm_len, _, _, _, lfh_off = struct.unpack(
            "<HHHIIIHHHHHII", cd[pos + 10 : pos + 46]
        )
        fn = cd[pos + 46 : pos + 46 + fn_len].decode("utf-8", errors="replace")
        ex = cd[pos + 46 + fn_len : pos + 46 + fn_len + ex_len]
        if lfh_off == 0xFFFFFFFF or comp_sz == 0xFFFFFFFF or uncomp_sz == 0xFFFFFFFF:
            ep = 0
            while ep + 4 <= len(ex):
                eid, esz = struct.unpack("<HH", ex[ep : ep + 4])
                if eid == 0x0001:
                    vals = list(struct.unpack("<" + "Q" * (esz // 8), ex[ep + 4 : ep + 4 + esz]))
                    idx = 0
                    if uncomp_sz == 0xFFFFFFFF:
                        uncomp_sz = vals[idx]; idx += 1
                    if comp_sz == 0xFFFFFFFF:
                        comp_sz = vals[idx]; idx += 1
                    if lfh_off == 0xFFFFFFFF:
                        lfh_off = vals[idx]; idx += 1
                ep += 4 + esz
        entries[fn] = (comp_method, comp_sz, uncomp_sz, lfh_off)
        pos += 46 + fn_len + ex_len + cm_len

    def fetch_entry(fn: str) -> bytes:
        comp_method, comp_sz, _, lfh_off = entries[fn]
        blob = read_global_range(lfh_off, 30 + 256 + comp_sz)
        lfh_fn_len, lfh_ex_len = struct.unpack("<HH", blob[26:30])
        payload = blob[30 + lfh_fn_len + lfh_ex_len : 30 + lfh_fn_len + lfh_ex_len + comp_sz]
        return payload if comp_method == 0 else zlib.decompress(payload, -zlib.MAX_WBITS)

    train_labels = json.loads(fetch_entry("CelebA_Spoof_/CelebA_Spoof/metas/intra_test/train_label.json"))
    test_labels = json.loads(fetch_entry("CelebA_Spoof_/CelebA_Spoof/metas/intra_test/test_label.json"))
    all_test_subjs = {f"celeba_{rp.split('/')[2]}" for rp in test_labels.keys()}
    cs_forbidden_all = cs_forbidden_subjs | all_test_subjs

    def map_species(vec: list[int]) -> tuple[int, str]:
        st, is_spoof = vec[40], vec[43]
        if is_spoof == 0 or st == 0:
            return 1, "live"
        if st in (1, 2, 3):
            return 0, "print"
        if st in (7, 8, 9):
            return 0, "screen_photo"
        if st in (4, 5, 6, 10):
            return 0, "mask"
        return 0, f"other_{st}"

    buckets: dict[str, list[tuple[str, int, str, str]]] = defaultdict(list)
    for rel_path, vec in train_labels.items():
        full_key = f"CelebA_Spoof_/CelebA_Spoof/{rel_path}"
        if full_key not in entries:
            continue
        subj = f"celeba_{rel_path.split('/')[2]}"
        if subj in cs_forbidden_all:
            continue
        label, sp = map_species(vec)
        if sp in celeba_quotas:
            buckets[sp].append((full_key, label, sp, subj))

    rng = random.Random(2026)
    selected_cs: list[tuple[str, int, str, str]] = []
    for sp, quota in celeba_quotas.items():
        pool = buckets[sp]
        rng.shuffle(pool)
        per_subj: Counter[str] = Counter()
        picked = []
        max_per_subj = 6 if sp == "live" else 4
        for item in pool:
            if per_subj[item[3]] < max_per_subj:
                picked.append(item)
                per_subj[item[3]] += 1
                if len(picked) >= quota:
                    break
        if len(picked) < quota:
            picked_set = {x[0] for x in picked}
            for item in pool:
                if item[0] not in picked_set:
                    picked.append(item)
                    if len(picked) >= quota:
                        break
        print(f"  CelebA-Spoof train {sp:14s}: picked {len(picked)} / {len(pool)} (unique subjs={len({x[3] for x in picked})})", flush=True)
        selected_cs.extend(picked)

    def dl_one(item: tuple[str, int, str, str]) -> Optional[tuple[str, int, str, str, bytes]]:
        full_key, label, sp, subj = item
        for attempt in range(3):
            try:
                return (full_key, label, sp, subj, fetch_entry(full_key))
            except Exception:
                if attempt == 2:
                    return None
                time.sleep(0.5)
        return None

    cs_added = 0
    with ThreadPoolExecutor(max_workers=24) as pool:
        futs = [pool.submit(dl_one, it) for it in selected_cs]
        for fut in tqdm(as_completed(futs), total=len(futs), desc="CelebA-Spoof train fetch+crop"):
            res = fut.result()
            if res is None:
                continue
            full_key, label, sp, subj, raw_bytes = res
            arr = np.frombuffer(raw_bytes, dtype=np.uint8)
            img = cv2.imdecode(arr, cv2.IMREAD_COLOR)
            if img is None:
                continue
            bbox, detected = detect_bbox_xywh(detector, img)
            if not detected:
                continue
            ctx, inner_bbox = extract_context_crop(img, bbox, context_scale=2.2, out_size=384)
            stem = f"{subj}_{Path(full_key).stem}"
            out_rel = f"celeba_train_ctx/{stem}.jpg"
            out_path = work_dir / out_rel
            cv2.imwrite(str(out_path), ctx, [int(cv2.IMWRITE_JPEG_QUALITY), 92])
            train_records.append({
                "path": out_rel,
                "dataset": "celeba_spoof",
                "label": label,
                "species": sp,
                "subject_id": subj,
                "orig_fname": Path(full_key).name,
                "bbox_xywh": [round(v, 2) for v in inner_bbox],
            })
            cs_added += 1

    _assert_zero_leakage_ir(
        train_records, lcc_forbidden_fnames, lcc_forbidden_subjs, cs_forbidden_all,
        cbsr_forbidden_subjs, cbsr_forbidden_fnames,
    )
    with open(train_manifest_path, "w") as f:
        for r in train_records:
            f.write(json.dumps(r) + "\n")
    print(f"[prep] Saved {len(train_records)} leak-free IR train records (CBSR={cbsr_added}+350dark, LCC={lcc_added}, CelebA={cs_added})", flush=True)
    print("[prep] Breakdown:", Counter((r["dataset"], r["species"]) for r in train_records), flush=True)


class IrPadTrainDataset(Dataset):
    def __init__(self, work_dir: Path, records: list[dict[str, Any]]):
        self.work_dir = work_dir
        self.records = records

    def __len__(self) -> int:
        return len(self.records)

    def __getitem__(self, idx: int) -> tuple[torch.Tensor, int, float]:
        rec = self.records[idx]
        img_path = self.work_dir / rec["path"]
        ctx = cv2.imread(str(img_path), cv2.IMREAD_COLOR)
        if ctx is None:
            ctx = np.zeros((384, 384, 3), dtype=np.uint8)
        rng = np.random.default_rng()
        rgb_mono = augment_ir_and_crop(ctx, rec["bbox_xywh"], rec["dataset"], rec["species"], rng)
        tensor = gray_or_rgb_to_half_tensor(rgb_mono)
        # Miru convention: 0 = live, 1 = spoof
        target_cls = 0 if rec["label"] == 1 else 1
        if rec["species"] == "screen_replay":
            sample_w = 1.7
        elif rec["dataset"] == "cbsr_nir" and rec["label"] == 1:
            sample_w = 1.4
        elif rec["species"] in ("screen_photo", "print", "mask"):
            sample_w = 1.2
        else:
            sample_w = 1.0
        return tensor, target_cls, sample_w


class EvalGrayDataset(Dataset):
    def __init__(self, gray_arr: np.ndarray):
        self.gray_arr = gray_arr

    def __len__(self) -> int:
        return len(self.gray_arr)

    def __getitem__(self, idx: int) -> torch.Tensor:
        return gray_or_rgb_to_half_tensor(self.gray_arr[idx])


class ConvNeXtIrPad(nn.Module):
    def __init__(self, drop_rate: float = 0.2):
        super().__init__()
        self.model = timm.create_model(
            "convnext_tiny.fb_in22k_ft_in1k",
            pretrained=True,
            num_classes=2,
            drop_rate=drop_rate,
        )

    def forward(self, pixel_values: torch.Tensor) -> torch.Tensor:
        return self.model(pixel_values)


@torch.no_grad()
def predict_logits_torch_gray(model: nn.Module, gray_arr: np.ndarray, device: torch.device, batch_size: int = 128) -> np.ndarray:
    model.eval()
    dl = DataLoader(EvalGrayDataset(gray_arr), batch_size=batch_size, shuffle=False, num_workers=4, pin_memory=True)
    outs = []
    for x in dl:
        x = x.to(device, non_blocking=True)
        with torch.amp.autocast("cuda", dtype=torch.bfloat16, enabled=(device.type == "cuda")):
            logits = model(x)
        outs.append(logits.float().cpu().numpy())
    return np.vstack(outs)


def predict_logits_ort_gray(onnx_path: Path, gray_arr: np.ndarray, batch_size: int = 64) -> np.ndarray:
    """RAM-safe streaming ORT inference on single-channel uint8 monochrome crops."""
    runner = OrtModelRunner(onnx_path, intra_threads=0, allow_spinning=True)
    outs = []
    n = len(gray_arr)
    for i in range(0, n, batch_size):
        chunk = gray_arr[i : i + batch_size]
        arr = (chunk.astype(np.float32) / 255.0 - 0.5) / 0.5
        # Replicate monochrome channel to [B, 3, 224, 224]
        blob = np.ascontiguousarray(np.repeat(arr[:, None, :, :], 3, axis=1), dtype=np.float32)
        outs.append(runner.run(blob))
    return np.vstack(outs)


def calibrate_ir_val_threshold(
    val_scores_cs: np.ndarray,
    val_labels_cs: np.ndarray,
    val_species_cs: np.ndarray,
    val_scores_lc: np.ndarray,
    val_labels_lc: np.ndarray,
    val_species_lc: np.ndarray,
    val_scores_cbsr: np.ndarray,
    val_scores_dark: np.ndarray,
    max_apcer: float = 0.060,
) -> tuple[float, dict[str, Any]]:
    """Calibrate ONE shared logit threshold strictly on validation splits."""
    all_s = np.concatenate([val_scores_cs, val_scores_lc, val_scores_cbsr, val_scores_dark])
    lo, hi = float(np.percentile(all_s, 0.2)), float(np.percentile(all_s, 99.8))
    ths = np.unique(
        np.concatenate([np.linspace(lo, hi, 700), np.quantile(all_s, np.linspace(0.005, 0.995, 300))])
    )

    best_th = float(np.median(all_s))
    best_obj = 1e9
    found = False

    def eval_at(th: float) -> tuple[dict[str, Any], dict[str, Any], float, float]:
        m_cs = iso_metrics(val_scores_cs, val_labels_cs, val_species_cs, th)
        m_lc = iso_metrics(val_scores_lc, val_labels_lc, val_species_lc, th)
        bp_cbsr = float(np.mean(val_scores_cbsr < th))
        ap_dark = float(np.mean(val_scores_dark >= th))
        return m_cs, m_lc, bp_cbsr, ap_dark

    for th in ths:
        m_cs, m_lc, bp_cbsr, ap_dark = eval_at(float(th))
        worst_ap = max(m_cs["apcer_max"], m_lc["apcer_max"], ap_dark)
        if worst_ap <= max_apcer:
            # Strongly prioritize low real-850nm CBSR BPCER + low monochrome BPCER
            obj = 1.6 * bp_cbsr + 0.7 * max(m_cs["bpcer"], m_lc["bpcer"]) + 0.3 * 0.5 * (m_cs["bpcer"] + m_lc["bpcer"])
            if not found or obj < best_obj:
                found = True
                best_obj = obj
                best_th = float(th)

    if not found:
        for th in ths:
            m_cs, m_lc, bp_cbsr, ap_dark = eval_at(float(th))
            worst_ap = max(m_cs["apcer_max"], m_lc["apcer_max"], ap_dark)
            obj = 1.6 * bp_cbsr + 0.7 * max(m_cs["bpcer"], m_lc["bpcer"]) + max(0.0, worst_ap - max_apcer) * 8.0
            if obj < best_obj:
                best_obj = obj
                best_th = float(th)

    m_cs, m_lc, bp_cbsr, ap_dark = eval_at(best_th)
    return best_th, {
        "threshold": round(best_th, 5),
        "cbsr_nir_val_bpcer": round(bp_cbsr, 5),
        "cbsr_nir_val_logit_median": round(float(np.median(val_scores_cbsr)), 4),
        "cbsr_nir_val_logit_p05": round(float(np.percentile(val_scores_cbsr, 5)), 4),
        "dark_screen_val_apcer": round(ap_dark, 5),
        "celeba_spoof_mono_val": m_cs,
        "lcc_fasd_mono_val": m_lc,
    }


def build_ir_balanced_sampler(records: list[dict[str, Any]], samples_per_epoch: int) -> WeightedRandomSampler:
    """50% live (22% real CBSR-NIR + 14% CelebA mono + 14% LCC mono) + 50% spoof."""
    group_targets = {
        ("cbsr_nir", "live"): 0.22,
        ("celeba_spoof", "live"): 0.14,
        ("lcc_fasd", "live"): 0.14,
        ("celeba_spoof", "print"): 0.10,
        ("celeba_spoof", "mask"): 0.08,
        ("celeba_spoof", "screen_photo"): 0.10,
        ("lcc_fasd", "eval_spoof"): 0.07,
        ("lcc_fasd", "screen_replay"): 0.13,
        ("cbsr_nir", "dark_screen"): 0.02,
    }
    counts = Counter((r["dataset"], r["species"]) for r in records)
    weights = []
    for r in records:
        key = (r["dataset"], r["species"])
        tgt = group_targets.get(key, 0.01)
        weights.append(tgt / max(counts[key], 1))
    return WeightedRandomSampler(weights=torch.DoubleTensor(weights), num_samples=samples_per_epoch, replacement=True)


def train_ir_model(
    work_dir: Path,
    epochs: int,
    batch_size: int,
    lr: float,
    samples_per_epoch: int,
    seed: int = 42,
) -> Path:
    seed_everything(seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    run_dir = work_dir / "runs" / "convnext_tiny_ir"
    run_dir.mkdir(parents=True, exist_ok=True)

    train_records = [json.loads(l) for l in (work_dir / "ir_train_manifest.jsonl").read_text().splitlines() if l.strip()]
    eval_npz = np.load(work_dir / "ir_eval_crops_224.npz", allow_pickle=True)

    val_cs_g = eval_npz["celeba_spoof_gray"][eval_npz["celeba_spoof_val_m"]]
    val_cs_y = eval_npz["celeba_spoof_labels"][eval_npz["celeba_spoof_val_m"]]
    val_cs_s = eval_npz["celeba_spoof_species"][eval_npz["celeba_spoof_val_m"]]
    val_lc_g = eval_npz["lcc_fasd_gray"][eval_npz["lcc_fasd_val_m"]]
    val_lc_y = eval_npz["lcc_fasd_labels"][eval_npz["lcc_fasd_val_m"]]
    val_lc_s = eval_npz["lcc_fasd_species"][eval_npz["lcc_fasd_val_m"]]
    val_cbsr_g = eval_npz["cbsr_val_gray"]
    val_dark_g = eval_npz["dark_screen_val_gray"]

    model = ConvNeXtIrPad(drop_rate=0.2).to(device)
    n_params = sum(p.numel() for p in model.parameters()) / 1e6
    print(f"\n=== Training ConvNeXt-Tiny IR PAD ({n_params:.1f}M params, MIT) | lr={lr} | epochs={epochs} | device={device} ===", flush=True)

    ds = IrPadTrainDataset(work_dir, train_records)
    sampler = build_ir_balanced_sampler(train_records, samples_per_epoch=samples_per_epoch)
    dl = DataLoader(ds, batch_size=batch_size, sampler=sampler, num_workers=8, pin_memory=True, persistent_workers=True, drop_last=True)

    optimizer = torch.optim.AdamW(model.parameters(), lr=lr, weight_decay=0.05)
    total_steps = epochs * len(dl)
    warmup_steps = max(len(dl) // 2, 1)

    def lr_lambda(step: int) -> float:
        if step < warmup_steps:
            return float(step + 1) / float(warmup_steps)
        prog = float(step - warmup_steps) / float(max(1, total_steps - warmup_steps))
        return 0.05 + 0.95 * 0.5 * (1.0 + math.cos(math.pi * prog))

    scheduler = torch.optim.lr_scheduler.LambdaLR(optimizer, lr_lambda)

    best_obj = 1e9
    best_ckpt = run_dir / "best.pt"
    history = []

    for epoch in range(1, epochs + 1):
        t0 = time.time()
        model.train()
        loss_sum = 0.0
        steps = 0
        for x, y, sw in tqdm(dl, desc=f"IR-ConvNeXt E{epoch}/{epochs}", leave=False):
            x = x.to(device, non_blocking=True)
            y = y.to(device, non_blocking=True)
            sw = sw.to(device, non_blocking=True, dtype=torch.float32)
            optimizer.zero_grad(set_to_none=True)
            with torch.amp.autocast("cuda", dtype=torch.bfloat16, enabled=(device.type == "cuda")):
                logits = model(x)
                loss = focal_smooth_ce_loss(logits, y, sw, label_smoothing=0.05, gamma=1.5)
            loss.backward()
            torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
            optimizer.step()
            scheduler.step()
            loss_sum += float(loss.item())
            steps += 1

        # Strictly evaluate ONLY on validation splits (zero test touch!)
        s_cs = to_logit(softmax_np(predict_logits_torch_gray(model, val_cs_g, device), axis=1)[:, 0])
        s_lc = to_logit(softmax_np(predict_logits_torch_gray(model, val_lc_g, device), axis=1)[:, 0])
        s_cbsr = to_logit(softmax_np(predict_logits_torch_gray(model, val_cbsr_g, device), axis=1)[:, 0])
        s_dark = to_logit(softmax_np(predict_logits_torch_gray(model, val_dark_g, device), axis=1)[:, 0])

        th, val_res = calibrate_ir_val_threshold(
            s_cs, val_cs_y, val_cs_s, s_lc, val_lc_y, val_lc_s, s_cbsr, s_dark, max_apcer=0.060
        )
        cs = val_res["celeba_spoof_mono_val"]
        lc = val_res["lcc_fasd_mono_val"]
        bp_cbsr = val_res["cbsr_nir_val_bpcer"]
        ap_dark = val_res["dark_screen_val_apcer"]
        worst_ap = max(cs["apcer_max"], lc["apcer_max"], ap_dark)
        sel_obj = (
            1.6 * bp_cbsr
            + 0.7 * max(cs["bpcer"], lc["bpcer"])
            + 0.3 * 0.5 * (cs["bpcer"] + lc["bpcer"])
            + max(0.0, worst_ap - 0.060) * 8.0
        )
        dt = time.time() - t0
        print(
            f"  [E{epoch}/{epochs} {dt:.0f}s] loss={loss_sum/max(steps,1):.4f} | th={th:+.3f} | "
            f"CBSR-NIR val BP={bp_cbsr*100:4.2f}% (med={val_res['cbsr_nir_val_logit_median']:+.2f}) | "
            f"DarkScr AP={ap_dark*100:4.2f}% | "
            f"CelebA AP={cs['apcer_max']*100:4.2f}% BP={cs['bpcer']*100:4.2f}% {cs['apcer_by_species']} | "
            f"LCC AP={lc['apcer_max']*100:4.2f}% BP={lc['bpcer']*100:4.2f}% {lc['apcer_by_species']}",
            flush=True,
        )
        history.append({"epoch": epoch, "loss": round(loss_sum / max(steps, 1), 5), "sel_obj": round(sel_obj, 5), **val_res})
        if sel_obj < best_obj:
            best_obj = sel_obj
            torch.save(
                {
                    "backbone": "convnext_tiny.fb_in22k_ft_in1k",
                    "epoch": epoch,
                    "state_dict": model.state_dict(),
                    "val_threshold": th,
                    "val_metrics": val_res,
                },
                best_ckpt,
            )
            print(f"    -> New best IR checkpoint saved ({best_ckpt.name}, obj={sel_obj:.4f})", flush=True)

    (run_dir / "train_history.json").write_text(json.dumps(history, indent=2))
    return best_ckpt


def export_fp32_onnx(work_dir: Path) -> Path:
    run_dir = work_dir / "runs" / "convnext_tiny_ir"
    ckpt = torch.load(run_dir / "best.pt", map_location="cpu", weights_only=False)
    model = ConvNeXtIrPad(drop_rate=0.2)
    model.load_state_dict(ckpt["state_dict"], strict=True)
    model.eval()

    fp32_path = run_dir / "model_fp32.onnx"
    dummy = torch.randn(1, 3, 224, 224)
    print(f"\n[export] Exporting ConvNeXt-Tiny IR -> {fp32_path} (opset 18, dynamic batch)...", flush=True)
    try:
        ep = torch.onnx.export(
            model,
            (dummy,),
            input_names=["pixel_values"],
            output_names=["logits"],
            dynamic_shapes={"pixel_values": {0: torch.export.Dim("batch", min=1, max=64)}},
            opset_version=18,
            dynamo=True,
        )
        ep.save(str(fp32_path))
    except Exception as e:
        print(f"  dynamo export failed ({e}), falling back to legacy opset 18...", flush=True)
        torch.onnx.export(
            model,
            dummy,
            str(fp32_path),
            input_names=["pixel_values"],
            output_names=["logits"],
            dynamic_axes={"pixel_values": {0: "batch"}, "logits": {0: "batch"}},
            opset_version=18,
            dynamo=False,
        )
    _assert_single_file_onnx(fp32_path)

    # Verify ORT vs PyTorch atol <= 1e-3 (batch=1 and batch=4)
    sess = ort.InferenceSession(str(fp32_path), providers=["CPUExecutionProvider"])
    in_name = sess.get_inputs()[0].name
    for bs in (1, 4):
        test_x = torch.randn(bs, 3, 224, 224)
        with torch.no_grad():
            ref = model(test_x).numpy()
        got = sess.run(None, {in_name: test_x.numpy()})[0]
        diff = float(np.max(np.abs(ref - got)))
        print(f"  Verify FP32 ONNX (batch={bs}): max abs diff = {diff:.2e}", flush=True)
        if diff > 1e-3:
            raise RuntimeError(f"FP32 ONNX mismatch ({diff} > 1e-3)")
    return fp32_path


def quantize_and_eval_test(
    work_dir: Path,
    final_onnx_path: Path,
    max_val_apcer: float = 0.060,
) -> dict[str, Any]:
    """Quantize FP32 -> INT8 (MatMul+Gemm QUInt8), calibrate ONLY on val, eval ONCE on held-out test."""
    run_dir = work_dir / "runs" / "convnext_tiny_ir"
    fp32_path = run_dir / "model_fp32.onnx"
    int8_path = run_dir / "model_int8.onnx"

    print(f"\n[quantize] Dynamic INT8 quantizing (MatMul+Gemm QUInt8) -> {int8_path}...", flush=True)
    quantize_dynamic(
        str(fp32_path),
        str(int8_path),
        weight_type=QuantType.QUInt8,
        op_types_to_quantize=["MatMul", "Gemm"],
    )
    _assert_single_file_onnx(int8_path)

    final_onnx_path.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(int8_path, final_onnx_path)
    _assert_single_file_onnx(final_onnx_path)
    print(f"[quantize] Copied final INT8 IR PAD model -> {final_onnx_path}", flush=True)

    eval_npz = np.load(work_dir / "ir_eval_crops_224.npz", allow_pickle=True)

    # Validation splits ONLY for threshold calibration
    val_cs_g = eval_npz["celeba_spoof_gray"][eval_npz["celeba_spoof_val_m"]]
    val_cs_y = eval_npz["celeba_spoof_labels"][eval_npz["celeba_spoof_val_m"]]
    val_cs_s = eval_npz["celeba_spoof_species"][eval_npz["celeba_spoof_val_m"]]
    val_lc_g = eval_npz["lcc_fasd_gray"][eval_npz["lcc_fasd_val_m"]]
    val_lc_y = eval_npz["lcc_fasd_labels"][eval_npz["lcc_fasd_val_m"]]
    val_lc_s = eval_npz["lcc_fasd_species"][eval_npz["lcc_fasd_val_m"]]
    val_cbsr_g = eval_npz["cbsr_val_gray"]
    val_dark_g = eval_npz["dark_screen_val_gray"]

    # Check FP32 vs INT8 parity on val
    def score_gray(mpath: Path, g: np.ndarray) -> np.ndarray:
        lg = predict_logits_ort_gray(mpath, g, batch_size=64)
        return to_logit(softmax_np(lg, axis=1)[:, 0])

    s_val_cs_fp32 = score_gray(fp32_path, val_cs_g)
    s_val_cs_int8 = score_gray(final_onnx_path, val_cs_g)
    s_val_lc_int8 = score_gray(final_onnx_path, val_lc_g)
    s_val_cbsr_int8 = score_gray(final_onnx_path, val_cbsr_g)
    s_val_dark_int8 = score_gray(final_onnx_path, val_dark_g)

    q_mae = float(np.mean(np.abs(s_val_cs_fp32 - s_val_cs_int8)))
    print(f"[eval] FP32 vs INT8 logit MAE on val_cs = {q_mae:.4f}", flush=True)

    ir_th, val_res = calibrate_ir_val_threshold(
        s_val_cs_int8, val_cs_y, val_cs_s,
        s_val_lc_int8, val_lc_y, val_lc_s,
        s_val_cbsr_int8, s_val_dark_int8,
        max_apcer=max_val_apcer,
    )

    # SINGLE HELD-OUT TEST EVALUATION (locked ir_th calibrated ONLY on val!)
    test_cs_g = eval_npz["celeba_spoof_gray"][eval_npz["celeba_spoof_test_m"]]
    test_cs_y = eval_npz["celeba_spoof_labels"][eval_npz["celeba_spoof_test_m"]]
    test_cs_s = eval_npz["celeba_spoof_species"][eval_npz["celeba_spoof_test_m"]]
    test_lc_g = eval_npz["lcc_fasd_gray"][eval_npz["lcc_fasd_test_m"]]
    test_lc_y = eval_npz["lcc_fasd_labels"][eval_npz["lcc_fasd_test_m"]]
    test_lc_s = eval_npz["lcc_fasd_species"][eval_npz["lcc_fasd_test_m"]]
    test_cbsr_g = eval_npz["cbsr_test_gray"]
    test_cbsr_det = eval_npz["cbsr_test_detected"]
    test_dark_g = eval_npz["dark_screen_test_gray"]
    test_dark_modes = eval_npz["dark_screen_test_modes"]

    s_test_cs = score_gray(final_onnx_path, test_cs_g)
    s_test_lc = score_gray(final_onnx_path, test_lc_g)
    s_test_cbsr = score_gray(final_onnx_path, test_cbsr_g)
    s_test_dark = score_gray(final_onnx_path, test_dark_g)

    test_cs_m = iso_metrics(s_test_cs, test_cs_y, test_cs_s, ir_th)
    test_lc_m = iso_metrics(s_test_lc, test_lc_y, test_lc_s, ir_th)
    test_cbsr_det_s = s_test_cbsr[test_cbsr_det] if np.any(test_cbsr_det) else s_test_cbsr
    dark_apcer_by_mode = {}
    for md in sorted({str(x) for x in test_dark_modes}):
        m = test_dark_modes == md
        dark_apcer_by_mode[md] = round(float(np.mean(s_test_dark[m] >= ir_th)), 5)

    # Desktop CPU latency benchmark (intra_threads=4, allow_spinning=False, exact Miru config)
    runner = OrtModelRunner(final_onnx_path, intra_threads=4, allow_spinning=False)
    dummy_np = np.random.randn(1, 3, 224, 224).astype(np.float32)
    lat = benchmark_latency_ms(runner.run, dummy_np, warmup=15, iters=80)

    size_bytes = final_onnx_path.stat().st_size
    size_mib = round(size_bytes / (1024 * 1024), 2)
    sha256 = sha256_file(final_onnx_path)

    test_summary = {
        "model": {
            "name": "convnext_tiny_ir_liveness",
            "path": str(final_onnx_path),
            "backbone": "convnext_tiny.fb_in22k_ft_in1k",
            "license": "MIT",
            "quantization": "int8_dynamic_matmul_gemm",
            "scale": 1.2,
            "input_size": [224, 224],
            "channel_order": "RGB",
            "norm": "half",
            "live_index": 0,
            "spoof_index": 1,
            "size_bytes": size_bytes,
            "size_mib": size_mib,
            "sha256": sha256,
            "fp32_vs_int8_val_logit_mae": round(q_mae, 5),
            "ort_cpu_4t_p50_ms": round(lat["p50_ms"], 2),
            "ort_cpu_4t_p95_ms": round(lat["p95_ms"], 2),
            "ort_cpu_4t_mean_ms": round(lat["mean_ms"], 2),
            "ir_threshold_logit": round(ir_th, 5),
            "score_space": "logit",
        },
        "validation_calibration": val_res,
        "heldout_test": {
            "cbsr_nir_real_850nm": {
                "n_images": int(len(s_test_cbsr)),
                "n_detected": int(np.sum(test_cbsr_det)),
                "bpcer_all": round(float(np.mean(s_test_cbsr < ir_th)), 5),
                "bpcer_detected": round(float(np.mean(test_cbsr_det_s < ir_th)), 5),
                "logit_median": round(float(np.median(test_cbsr_det_s)), 4),
                "logit_p05": round(float(np.percentile(test_cbsr_det_s, 5)), 4),
                "logit_p01": round(float(np.percentile(test_cbsr_det_s, 1)), 4),
                "logit_min": round(float(np.min(test_cbsr_det_s)), 4),
            },
            "celeba_spoof_mono_test_m": test_cs_m,
            "lcc_fasd_mono_test_m": test_lc_m,
            "simulated_dark_nir_screen": {
                "n_images": int(len(s_test_dark)),
                "apcer_overall": round(float(np.mean(s_test_dark >= ir_th)), 5),
                "apcer_by_mode": dark_apcer_by_mode,
                "logit_median": round(float(np.median(s_test_dark)), 4),
                "logit_p95": round(float(np.percentile(s_test_dark, 95)), 4),
                "logit_max": round(float(np.max(s_test_dark)), 4),
            },
        },
    }

    print(
        f"\n=== HELD-OUT IR PAD EVALUATION: {final_onnx_path.name} ===\n"
        f"  Size: {size_mib} MiB ({size_bytes} bytes) | SHA-256: {sha256}\n"
        f"  CPU (4t, allow_spinning=False): p50={lat['p50_ms']:.2f} ms, p95={lat['p95_ms']:.2f} ms\n"
        f"  Val-calibrated ir_threshold (logit): {ir_th:+.5f}\n"
        f"  Held-out CBSR-NIR (real 850nm live): BPCER={test_summary['heldout_test']['cbsr_nir_real_850nm']['bpcer_detected']*100:.2f}% "
        f"(logit med={test_summary['heldout_test']['cbsr_nir_real_850nm']['logit_median']:+.3f}, p05={test_summary['heldout_test']['cbsr_nir_real_850nm']['logit_p05']:+.3f})\n"
        f"  Held-out Dark NIR Screen (sim)     : APCER={test_summary['heldout_test']['simulated_dark_nir_screen']['apcer_overall']*100:.2f}% "
        f"({dark_apcer_by_mode}, max logit={test_summary['heldout_test']['simulated_dark_nir_screen']['logit_max']:+.3f})\n"
        f"  Held-out CelebA-Spoof mono test_m  : APCER_max={test_cs_m['apcer_max']*100:.2f}% BPCER={test_cs_m['bpcer']*100:.2f}% AUC={test_cs_m['auc']:.4f} | {test_cs_m['apcer_by_species']}\n"
        f"  Held-out LCC-FASD mono test_m      : APCER_max={test_lc_m['apcer_max']*100:.2f}% BPCER={test_lc_m['bpcer']*100:.2f}% AUC={test_lc_m['auc']:.4f} | {test_lc_m['apcer_by_species']}",
        flush=True,
    )
    (run_dir / "ir_pad_eval.json").write_text(json.dumps(test_summary, indent=2))
    return test_summary


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--work-dir", type=Path, default=Path("/tmp/miru_ir_pad_train"))
    parser.add_argument("--cbsr-dir", type=Path, default=Path("/tmp/miru_ir_pad_train/cbsr_nir"))
    parser.add_argument("--lcc-zip", type=Path, default=Path("/tmp/miru_ir_pad_train/lcc_fasd.zip"))
    parser.add_argument("--final-onnx", type=Path, default=REPO_MODELS_DIR / "convnext_tiny_ir_liveness.onnx")
    parser.add_argument("--prepare-data", action="store_true")
    parser.add_argument("--train", action="store_true")
    parser.add_argument("--export-fp32", action="store_true")
    parser.add_argument("--quantize-and-eval", action="store_true")
    parser.add_argument("--epochs", type=int, default=8)
    parser.add_argument("--batch-size", type=int, default=64)
    parser.add_argument("--lr", type=float, default=1.0e-4)
    parser.add_argument("--samples-per-epoch", type=int, default=18000)
    parser.add_argument("--max-val-apcer", type=float, default=0.060)
    args = parser.parse_args()

    if args.prepare_data:
        prepare_ir_data(
            work_dir=args.work_dir,
            cbsr_dir=args.cbsr_dir,
            lcc_zip=args.lcc_zip,
            celeba_quotas={"live": 4500, "print": 2500, "screen_photo": 3000, "mask": 2000},
        )
    if args.train:
        train_ir_model(
            work_dir=args.work_dir,
            epochs=args.epochs,
            batch_size=args.batch_size,
            lr=args.lr,
            samples_per_epoch=args.samples_per_epoch,
        )
    if args.export_fp32:
        export_fp32_onnx(work_dir=args.work_dir)
    if args.quantize_and_eval:
        quantize_and_eval_test(
            work_dir=args.work_dir,
            final_onnx_path=args.final_onnx,
            max_val_apcer=args.max_val_apcer,
        )


if __name__ == "__main__":
    main()
