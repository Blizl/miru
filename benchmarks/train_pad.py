"""Fine-tune, export, quantize, and evaluate Apache-2.0 / MIT RGB PAD models on GPU.

Strictly enforces:
  1. Zero test-split leakage (hard assertions against celeba_spoof & lcc_fasd val_m/test_m).
  2. Exact train/inference crop parity via common_vision.silent_face_crop(scale=1.2, out_size=224),
     RGB channel order, norm="half" ((x/255 - 0.5) / 0.5), live_index=0, spoof_index=1.
  3. Webcam realism augmentations (+/-25 deg pitch perspective, +/-15 deg yaw/roll, JPEG 55-95,
     140-350px downscale/upscale, gamma 0.55-1.5, mild sensor noise) without adding moire to live
     or blurring away moire on screen_replay/screen_photo.
  4. Single-file FP32 ONNX (opset 18, dynamic batch, ORT vs PyTorch atol <= 1e-3) + dynamic INT8
     quantization (QUInt8), verified on val_m before a single held-out evaluation on test_m.

Usage:
  python train_pad.py --prepare-data --work-dir /tmp/miru_pad_train
  python train_pad.py --train --backbone molkaatb --work-dir /tmp/miru_pad_train --epochs 7
  python train_pad.py --train --backbone dinov2_small --work-dir /tmp/miru_pad_train --epochs 8
  python train_pad.py --train --backbone convnext_tiny --work-dir /tmp/miru_pad_train --epochs 8
  python train_pad.py --export --backbone molkaatb --work-dir /tmp/miru_pad_train
  python train_pad.py --eval-test --onnx /tmp/miru_pad_train/runs/molkaatb/model_int8.onnx --work-dir /tmp/miru_pad_train
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import random
import struct
import sys
import threading
import time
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
from transformers import AutoModel, AutoModelForImageClassification

import types
import importlib.util

BENCH_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(BENCH_DIR))

# Allow GPU training venvs (without openvino/insightface) to still import exact
# `silent_face_crop`, `OrtModelRunner`, `softmax_np`, and `benchmark_latency_ms`
# directly from `common_vision.py` (single source of truth, zero duplication).
_missing_roots = {r for r in ("openvino", "insightface") if r not in sys.modules and importlib.util.find_spec(r) is None}
for _opt_mod in ("openvino", "insightface", "insightface.model_zoo", "insightface.model_zoo.scrfd"):
    if _opt_mod.split(".")[0] in _missing_roots and _opt_mod not in sys.modules:
        _m = types.ModuleType(_opt_mod)
        if _opt_mod.endswith(".scrfd"):
            _m.SCRFD = object  # type: ignore[attr-defined]
        sys.modules[_opt_mod] = _m

from common_vision import (  # noqa: E402
    DATASETS_DIR,
    MODELS_DIR,
    FaceDetectorSCRFD,
    OrtModelRunner,
    benchmark_latency_ms,
    silent_face_crop,
    softmax_np,
)


def seed_everything(seed: int = 42) -> None:
    random.seed(seed)
    np.random.seed(seed)
    torch.manual_seed(seed)
    torch.cuda.manual_seed_all(seed)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def to_logit(p: np.ndarray) -> np.ndarray:
    p_clip = np.clip(p, 1e-6, 1.0 - 1e-6)
    return np.log(p_clip / (1.0 - p_clip))


def load_eval_manifests_and_splits() -> dict[str, dict[str, Any]]:
    """Reproduce bench_pad.py's EXACT val_m and test_m masks (bit-for-bit identical)."""
    out: dict[str, dict[str, Any]] = {}
    for ds_name in ("celeba_spoof", "lcc_fasd"):
        ds_dir = DATASETS_DIR / ds_name
        records = [json.loads(l) for l in (ds_dir / "manifest.jsonl").read_text().splitlines() if l.strip()]
        for r in records:
            r["abs_path"] = str(ds_dir / r["path"])
        splits = np.array([r["split"] for r in records], dtype=object)
        labels = np.array([1 if r["label"] == "live" else 0 for r in records], dtype=np.int32)
        species = np.array([r["species"] for r in records], dtype=object)
        if ds_name == "celeba_spoof":
            te_idx = np.where(splits == "test")[0]
            subjs = sorted({records[i]["subject_id"] for i in te_idx})
            rng = np.random.default_rng(42)
            perm = rng.permutation(len(subjs))
            val_subjs = {subjs[j] for j in perm[: int(0.4 * len(subjs))]}
            te_set = set(te_idx.tolist())
            val_m = np.array([i in te_set and records[i]["subject_id"] in val_subjs for i in range(len(records))])
            test_m = np.array([i in te_set and records[i]["subject_id"] not in val_subjs for i in range(len(records))])
        else:
            val_m = splits == "val"
            test_m = splits == "test"
        out[ds_name] = {
            "records": records,
            "splits": splits,
            "labels": labels,
            "species": species,
            "val_m": val_m,
            "test_m": test_m,
        }
    return out


def extract_context_crop(
    image_bgr: np.ndarray,
    bbox_xywh: list[float],
    context_scale: float = 2.2,
    out_size: int = 384,
) -> tuple[np.ndarray, list[float]]:
    """Extract a wide context crop around the face and compute the exact inner bbox_xywh inside it.

    Guarantees that running `silent_face_crop(ctx_bgr, inner_bbox, scale=1.2, out_size=224)` covers
    the exact same region as running `silent_face_crop(image_bgr, bbox_xywh, scale=1.2, out_size=224)`,
    while providing real surrounding pixels for +/-25 deg perspective warps.
    """
    src_h, src_w = image_bgr.shape[:2]
    x, y, bw, bh = [float(v) for v in bbox_xywh]
    bw = max(bw, 1.0)
    bh = max(bh, 1.0)
    eff_scale = min((src_h - 1) / bh, min((src_w - 1) / bw, context_scale))
    new_w = bw * eff_scale
    new_h = bh * eff_scale
    cx = bw / 2.0 + x
    cy = bh / 2.0 + y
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
    ph, pw = patch.shape[:2]
    if pw < 4 or ph < 4:
        ctx = cv2.resize(image_bgr, (out_size, out_size))
        sx = out_size / max(src_w, 1)
        sy = out_size / max(src_h, 1)
        return ctx, [x * sx, y * sy, bw * sx, bh * sy]
    ctx = cv2.resize(patch, (out_size, out_size), interpolation=cv2.INTER_AREA if pw > out_size else cv2.INTER_LINEAR)
    sx = out_size / float(pw)
    sy = out_size / float(ph)
    inner_bbox = [(x - ix1) * sx, (y - iy1) * sy, bw * sx, bh * sy]
    return ctx, inner_bbox


def detect_bbox_xywh(detector: FaceDetectorSCRFD, img_bgr: np.ndarray) -> tuple[list[float], bool]:
    h, w = img_bgr.shape[:2]
    det = detector.detect_primary(img_bgr)
    if det is not None:
        b, _ = det
        x1, y1, x2, y2 = [float(v) for v in b[:4]]
        return [max(0.0, x1), max(0.0, y1), max(4.0, x2 - x1), max(4.0, y2 - y1)], True
    return [w * 0.2, h * 0.15, w * 0.6, h * 0.65], False


def _get_lcc_subj(fname: str) -> str:
    for tok in fname.split("_"):
        if tok.startswith("id") and tok[2:].isdigit():
            return tok
    return fname.rsplit(".", 1)[0]


def prepare_data(work_dir: Path, celeba_quotas: dict[str, int]) -> None:
    work_dir.mkdir(parents=True, exist_ok=True)
    eval_data = load_eval_manifests_and_splits()
    detector = FaceDetectorSCRFD(MODELS_DIR / "scrfd_2.5g_bnkps.onnx", det_thresh=0.5, input_size=(640, 640), num_threads=4)

    # 1. Cache SCRFD bboxes + pre-cropped 224x224 BGR uint8 patches for val_m and test_m
    eval_cache_path = work_dir / "eval_crops_224.npz"
    if not eval_cache_path.exists():
        print("\n[prep] Precomputing exact silent_face_crop(scale=1.2, 224) for val_m and test_m...", flush=True)
        npz_payload: dict[str, Any] = {}
        for ds_name, info in eval_data.items():
            recs = info["records"]
            crops = np.empty((len(recs), 224, 224, 3), dtype=np.uint8)
            for i, rec in enumerate(tqdm(recs, desc=f"Eval crops {ds_name}")):
                img = cv2.imread(rec["abs_path"], cv2.IMREAD_COLOR)
                if img is None:
                    img = np.zeros((256, 256, 3), dtype=np.uint8)
                bbox, _ = detect_bbox_xywh(detector, img)
                patch = silent_face_crop(img, bbox, scale=1.2, out_size=224)
                crops[i] = cv2.cvtColor(patch, cv2.COLOR_BGR2RGB)
            npz_payload[f"{ds_name}_rgb"] = crops
            npz_payload[f"{ds_name}_labels"] = info["labels"]
            npz_payload[f"{ds_name}_species"] = info["species"]
            npz_payload[f"{ds_name}_val_m"] = info["val_m"]
            npz_payload[f"{ds_name}_test_m"] = info["test_m"]
        np.savez(eval_cache_path, **npz_payload)
        print(f"[prep] Saved exact eval crops -> {eval_cache_path} ({eval_cache_path.stat().st_size / 1e6:.1f} MB)")

    # Collect strictly forbidden subjects & filenames from BOTH val and test manifests
    lcc_forbidden_fnames = {Path(r["path"]).name for r in eval_data["lcc_fasd"]["records"]}
    lcc_forbidden_subjs = {r["subject_id"] for r in eval_data["lcc_fasd"]["records"]}
    cs_forbidden_subjs = {r["subject_id"] for r in eval_data["celeba_spoof"]["records"]}

    train_manifest_path = work_dir / "train_manifest.jsonl"
    if train_manifest_path.exists():
        existing = [json.loads(l) for l in train_manifest_path.read_text().splitlines() if l.strip()]
        print(f"[prep] Reusing existing {train_manifest_path} ({len(existing)} training samples)")
        _assert_zero_leakage(existing, lcc_forbidden_fnames, lcc_forbidden_subjs, cs_forbidden_subjs)
        return

    train_records: list[dict[str, Any]] = []

    # 2. Extract pure leak-free LCC-FASD TRAIN directly from lcc_fasd.zip -> 384x384 context crops
    lcc_ctx_dir = work_dir / "lcc_train_ctx"
    lcc_ctx_dir.mkdir(parents=True, exist_ok=True)
    lcc_zip = DATASETS_DIR / "lcc_fasd.zip"
    print(f"\n[prep] Streaming leak-free LCC-FASD TRAIN from {lcc_zip}...", flush=True)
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
                cv2.imwrite(str(out_path), ctx, [int(cv2.IMWRITE_JPEG_QUALITY), 95])
            train_records.append({
                "path": out_rel,
                "dataset": "lcc_fasd",
                "label": label,
                "species": sp,
                "subject_id": subj,
                "orig_fname": fn,
                "bbox_xywh": [round(v, 2) for v in inner_bbox],
            })
    print(f"[prep] LCC-FASD pure train extracted: {len(train_records)} samples")

    # 3. Stream leak-free CelebA-Spoof TRAIN via HTTP Range Zip64 (strictly excluding manifest subjects)
    cs_ctx_dir = work_dir / "celeba_train_ctx"
    cs_ctx_dir.mkdir(parents=True, exist_ok=True)
    print(f"\n[prep] Streaming leak-free CelebA-Spoof TRAIN ({celeba_quotas}) via HTTP Range...", flush=True)
    part_size = 10737418240
    hf_urls = [hf_hub_url("namkuner/CelebA-Spoof-Dataset", f"data/part_{i:02d}.zip", repo_type="dataset") for i in range(8)]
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
    # Also forbid EVERY subject from test_label.json (defense in depth!)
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
        # Cap per-subject to maximize identity diversity across CelebA-Spoof train!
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
        print(f"  CelebA-Spoof train {sp:14s}: picked {len(picked)} / {len(pool)} (unique subjects={len({x[3] for x in picked})})")
        selected_cs.extend(picked)

    # Fetch bytes in parallel threads, then detect SCRFD bboxes on main thread
    raw_dir = work_dir / "_cs_raw_tmp"
    raw_dir.mkdir(parents=True, exist_ok=True)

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
            cv2.imwrite(str(out_path), ctx, [int(cv2.IMWRITE_JPEG_QUALITY), 95])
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

    _assert_zero_leakage(train_records, lcc_forbidden_fnames, lcc_forbidden_subjs, cs_forbidden_all)
    with open(train_manifest_path, "w") as f:
        for r in train_records:
            f.write(json.dumps(r) + "\n")
    print(f"[prep] Saved {len(train_records)} leak-free train samples (LCC={len(train_records)-cs_added}, CelebA={cs_added})")
    print("[prep] Breakdown:", Counter((r["dataset"], r["species"]) for r in train_records))


def _assert_zero_leakage(
    train_records: list[dict[str, Any]],
    lcc_forbidden_fnames: set[str],
    lcc_forbidden_subjs: set[str],
    cs_forbidden_subjs: set[str],
) -> None:
    lcc_tr = [r for r in train_records if r["dataset"] == "lcc_fasd"]
    cs_tr = [r for r in train_records if r["dataset"] == "celeba_spoof"]
    assert not ({r["orig_fname"] for r in lcc_tr} & lcc_forbidden_fnames), "LEAKAGE: LCC filename overlap!"
    assert not ({r["subject_id"] for r in lcc_tr} & lcc_forbidden_subjs), "LEAKAGE: LCC subject overlap!"
    assert not ({r["subject_id"] for r in cs_tr} & cs_forbidden_subjs), "LEAKAGE: CelebA subject overlap!"
    print("[security] ZERO-LEAKAGE ASSERTION PASSED (0 filename overlaps, 0 subject overlaps).")


# ---------------------------------------------------------------------------
# Webcam Realism Augmentations (Rule 2 & Rule 3)
# ---------------------------------------------------------------------------

def apply_3d_perspective_and_bbox(
    img_bgr: np.ndarray,
    bbox_xywh: list[float],
    pitch_deg: float,
    yaw_deg: float,
    roll_deg: float,
) -> tuple[np.ndarray, list[float]]:
    """Apply a realistic 3D camera-tilt perspective homography around face center and transform bbox."""
    h, w = img_bgr.shape[:2]
    x, y, bw, bh = bbox_xywh
    cx = x + bw * 0.5
    cy = y + bh * 0.5
    f = float(max(h, w)) * 1.45

    rx = math.radians(pitch_deg)
    ry = math.radians(yaw_deg)
    rz = math.radians(roll_deg)

    Rx = np.array([[1, 0, 0], [0, math.cos(rx), -math.sin(rx)], [0, math.sin(rx), math.cos(rx)]], dtype=np.float64)
    Ry = np.array([[math.cos(ry), 0, math.sin(ry)], [0, 1, 0], [-math.sin(ry), 0, math.cos(ry)]], dtype=np.float64)
    Rz = np.array([[math.cos(rz), -math.sin(rz), 0], [math.sin(rz), math.cos(rz), 0], [0, 0, 1]], dtype=np.float64)
    R = Rz @ Ry @ Rx

    K = np.array([[f, 0, cx], [0, f, cy], [0, 0, 1]], dtype=np.float64)
    K_inv = np.linalg.inv(K)
    H = K @ R @ K_inv
    H /= H[2, 2]

    warped = cv2.warpPerspective(img_bgr, H, (w, h), flags=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REFLECT_101)
    corners = np.array([[[x, y], [x + bw, y], [x + bw, y + bh], [x, y + bh]]], dtype=np.float32)
    wc = cv2.perspectiveTransform(corners, H.astype(np.float32))[0]
    nx1 = float(np.clip(wc[:, 0].min(), 0.0, w - 4.0))
    ny1 = float(np.clip(wc[:, 1].min(), 0.0, h - 4.0))
    nx2 = float(np.clip(wc[:, 0].max(), nx1 + 4.0, w - 1.0))
    ny2 = float(np.clip(wc[:, 1].max(), ny1 + 4.0, h - 1.0))
    return warped, [nx1, ny1, nx2 - nx1, ny2 - ny1]


def apply_backlit_veiling_glare(
    crop_bgr: np.ndarray,
    rng: np.random.Generator,
) -> np.ndarray:
    """Simulate overhead/rear backlighting optical veiling glare on live webcam crops.

    Models the exact physical signature measured on backlit laptop webcams
    (lifted black floor p10 ~30-55, compressed contrast, smooth directional
    top/corner lens bloom) without introducing moire, subpixel grids, or bezels.
    """
    h, w = crop_bgr.shape[:2]
    f = crop_bgr.astype(np.float32)

    # Optional slight shadow-face attenuation before lens veil hits the sensor
    if rng.random() < 0.50:
        g_shadow = float(rng.uniform(0.75, 0.95))
        f = 255.0 * np.power(np.clip(f / 255.0, 0.0, 1.0), 1.0 / g_shadow)

    # 1. Global veiling glare: raises black floor and compresses contrast
    alpha = float(rng.uniform(0.10, 0.28))
    veil_luma = float(rng.uniform(175.0, 240.0))
    veil_tint = rng.uniform(0.95, 1.05, size=(1, 1, 3)).astype(np.float32)
    f = (1.0 - alpha) * f + alpha * (veil_luma * veil_tint)

    # 2. Smooth low-frequency overhead / rear-corner optical bloom
    if rng.random() < 0.75:
        yy, xx = np.meshgrid(
            np.linspace(0.0, 1.0, h, dtype=np.float32),
            np.linspace(0.0, 1.0, w, dtype=np.float32),
            indexing="ij",
        )
        cx = float(rng.uniform(0.0, 1.0))
        cy = float(rng.uniform(-0.15, 0.20))
        sigma = float(rng.uniform(0.45, 0.85))
        bloom = np.exp(-(((xx - cx) ** 2 + (yy - cy) ** 2) / (2.0 * sigma * sigma)))
        strength = float(rng.uniform(18.0, 55.0))
        f = f + (bloom[..., None] * strength * veil_tint)

    return np.clip(f, 0.0, 255.0).astype(np.uint8)


def apply_sidelight_split(
    crop_bgr: np.ndarray,
    rng: np.random.Generator,
) -> np.ndarray:
    """Simulate harsh directional window side-lighting (half-sun / half-shadow) on live crops.

    Models the 1.8x-3.0x left/right facial illumination split measured next to a
    bright morning window (e.g. shadow eye luma ~60 vs sunlit eye luma ~140),
    without adding moire, subpixel patterns, or screen bezels.
    """
    h, w = crop_bgr.shape[:2]
    f = crop_bgr.astype(np.float32)

    yy, xx = np.meshgrid(
        np.linspace(-0.5, 0.5, h, dtype=np.float32),
        np.linspace(-0.5, 0.5, w, dtype=np.float32),
        indexing="ij",
    )
    angle = math.radians(float(rng.uniform(-25.0, 25.0)))
    proj = xx * math.cos(angle) + yy * math.sin(angle)
    if rng.random() < 0.5:
        proj = -proj

    # Smooth S-curve across the face so one half is in shadow and the other is sunlit
    center = float(rng.uniform(-0.12, 0.12))
    sharpness = float(rng.uniform(5.0, 10.0))
    t = 1.0 / (1.0 + np.exp(-sharpness * (proj - center)))

    g_dark = float(rng.uniform(0.40, 0.70))
    g_bright = float(rng.uniform(1.25, 1.85))
    gain_map = g_dark + (g_bright - g_dark) * t

    # Slight warm sunlight tint on the bright side (BGR channel order)
    warm_tint = np.array(
        [float(rng.uniform(0.95, 1.02)), float(rng.uniform(0.98, 1.03)), float(rng.uniform(1.00, 1.06))],
        dtype=np.float32,
    )
    f = f * gain_map[..., None] * (1.0 + (warm_tint - 1.0) * t[..., None])

    # Optional mild sunlit highlight lift on the bright half
    if rng.random() < 0.50:
        lift = float(rng.uniform(10.0, 30.0))
        f = f + ((t * t)[..., None] * lift * warm_tint)

    return np.clip(f, 0.0, 255.0).astype(np.uint8)


def augment_webcam_and_crop(
    ctx_bgr: np.ndarray,
    bbox_xywh: list[float],
    species: str,
    rng: np.random.Generator,
    backlit_aug: bool = False,
    backlit_prob: float = 0.25,
    sidelight_aug: bool = False,
    sidelight_prob: float = 0.25,
) -> np.ndarray:
    """Apply webcam realism augmentations, then exact silent_face_crop(scale=1.2, out_size=224)."""
    img = ctx_bgr
    x, y, bw, bh = [float(v) for v in bbox_xywh]
    is_replay = species in ("screen_replay", "screen_photo")

    # 1. Horizontal flip (p=0.5)
    if rng.random() < 0.5:
        h, w = img.shape[:2]
        img = cv2.flip(img, 1)
        x = w - (x + bw)

    # 2. Perspective/affine warp: +/-25 deg pitch (laptop lid tilt), +/-15 deg yaw/roll
    if rng.random() < 0.75:
        pitch = float(rng.uniform(-25.0, 25.0))
        yaw = float(rng.uniform(-15.0, 15.0))
        roll = float(rng.uniform(-15.0, 15.0))
        img, (x, y, bw, bh) = apply_3d_perspective_and_bbox(img, [x, y, bw, bh], pitch, yaw, roll)

    # 3. Slight bbox detector jitter (+/-4% shift/scale to match SCRFD frame-to-frame jitter)
    if rng.random() < 0.65:
        sx = float(rng.uniform(0.95, 1.05))
        sy = float(rng.uniform(0.95, 1.05))
        dx = float(rng.uniform(-0.04, 0.04)) * bw
        dy = float(rng.uniform(-0.04, 0.04)) * bh
        cx, cy = x + bw * 0.5 + dx, y + bh * 0.5 + dy
        bw, bh = max(8.0, bw * sx), max(8.0, bh * sy)
        x, y = cx - bw * 0.5, cy - bh * 0.5

    # 4. Exact production silent_face_crop(scale=1.2, out_size=224)
    crop = silent_face_crop(img, [x, y, bw, bh], scale=1.2, out_size=224)

    # 5. Downscale-then-upscale simulating 140px-350px webcam face widths
    #    Keep gentle on replay so high-frequency moire is NOT destroyed!
    if rng.random() < (0.25 if is_replay else 0.50):
        target_sz = int(rng.integers(168 if is_replay else 128, 220))
        small = cv2.resize(crop, (target_sz, target_sz), interpolation=cv2.INTER_AREA)
        crop = cv2.resize(small, (224, 224), interpolation=cv2.INTER_LINEAR)

    # Decide symmetric harsh-lighting mode before Step 6 so we don't stack harsh
    # dark gamma/contrast on top of glare/side-light (applied identically to live & spoof).
    lit_mode = "none"
    if backlit_aug and sidelight_aug:
        u_lit = float(rng.random())
        both_prob = min(0.03, 0.25 * min(backlit_prob, sidelight_prob))
        if u_lit < backlit_prob:
            lit_mode = "backlit"
        elif u_lit < backlit_prob + sidelight_prob:
            lit_mode = "sidelight"
        elif u_lit < backlit_prob + sidelight_prob + both_prob:
            lit_mode = "both"
    elif backlit_aug and rng.random() < backlit_prob:
        lit_mode = "backlit"
    elif sidelight_aug and rng.random() < sidelight_prob:
        lit_mode = "sidelight"

    # 6. Gamma / exposure / white-balance jitter (milder when harsh lighting fires
    #    so dim frames aren't double-crushed into washed-out mud)
    if rng.random() < 0.80:
        if lit_mode != "none":
            gamma = float(rng.uniform(0.85, 1.20))
            contrast = float(rng.uniform(0.92, 1.08))
            bias = float(rng.uniform(-5.0, 5.0))
        else:
            gamma = float(rng.uniform(0.55, 1.50))
            contrast = float(rng.uniform(0.85, 1.15))
            bias = float(rng.uniform(-10.0, 10.0))
        inv_gamma = 1.0 / gamma
        lut = np.clip(((np.arange(256, dtype=np.float32) / 255.0) ** inv_gamma) * 255.0, 0, 255).astype(np.uint8)
        crop = cv2.LUT(crop, lut)
        # Subtle white-balance / contrast jitter
        f_img = crop.astype(np.float32)
        gains = rng.uniform(0.90, 1.10, size=(1, 1, 3)).astype(np.float32)
        mean_val = f_img.mean(axis=(0, 1), keepdims=True)
        f_img = (f_img - mean_val) * contrast + mean_val
        f_img = f_img * gains + bias
        crop = np.clip(f_img, 0.0, 255.0).astype(np.uint8)

    # 6b/6c. Symmetric backlit optical veiling glare and/or morning window side-light
    if lit_mode in ("backlit", "both"):
        crop = apply_backlit_veiling_glare(crop, rng)
    if lit_mode in ("sidelight", "both"):
        crop = apply_sidelight_split(crop, rng)

    # 7. Random JPEG recompression (quality 55-95, mimicking 720p/1080p MJPG webcams)
    if rng.random() < 0.65:
        q = int(rng.integers(55, 96))
        ok, enc = cv2.imencode(".jpg", crop, [int(cv2.IMWRITE_JPEG_QUALITY), q])
        if ok:
            dec = cv2.imdecode(enc, cv2.IMREAD_COLOR)
            if dec is not None:
                crop = dec

    # 8. Mild camera sensor read noise (lighter on replay to preserve moire)
    if rng.random() < (0.20 if is_replay else 0.35):
        sigma = float(rng.uniform(1.0, 3.0 if is_replay else 5.5))
        noise = rng.normal(0.0, sigma, size=crop.shape).astype(np.float32)
        crop = np.clip(crop.astype(np.float32) + noise, 0.0, 255.0).astype(np.uint8)

    return cv2.cvtColor(crop, cv2.COLOR_BGR2RGB)


def rgb_uint8_to_half_tensor(rgb: np.ndarray) -> torch.Tensor:
    """Exact norm='half': (x / 255.0 - 0.5) / 0.5 in NCHW float32."""
    arr = (rgb.astype(np.float32) / 255.0 - 0.5) / 0.5
    return torch.from_numpy(np.ascontiguousarray(np.transpose(arr, (2, 0, 1))))


class PadTrainDataset(Dataset):
    def __init__(
        self,
        work_dir: Path,
        records: list[dict[str, Any]],
        seed: int = 42,
        backlit_aug: bool = False,
        backlit_prob: float = 0.25,
        sidelight_aug: bool = False,
        sidelight_prob: float = 0.25,
        lcc_live_weight: float = 1.3,
        replay_weight: float = 2.0,
        screen_photo_weight: float = 1.3,
    ):
        self.work_dir = work_dir
        self.records = records
        self.seed = seed
        self.backlit_aug = backlit_aug
        self.backlit_prob = backlit_prob
        self.sidelight_aug = sidelight_aug
        self.sidelight_prob = sidelight_prob
        self.lcc_live_weight = lcc_live_weight
        self.replay_weight = replay_weight
        self.screen_photo_weight = screen_photo_weight

    def __len__(self) -> int:
        return len(self.records)

    def __getitem__(self, idx: int) -> tuple[torch.Tensor, int, float]:
        rec = self.records[idx]
        img_path = self.work_dir / rec["path"]
        ctx = cv2.imread(str(img_path), cv2.IMREAD_COLOR)
        if ctx is None:
            ctx = np.zeros((384, 384, 3), dtype=np.uint8)
        rng = np.random.default_rng()
        rgb = augment_webcam_and_crop(
            ctx,
            rec["bbox_xywh"],
            rec["species"],
            rng,
            backlit_aug=self.backlit_aug,
            backlit_prob=self.backlit_prob,
            sidelight_aug=self.sidelight_aug,
            sidelight_prob=self.sidelight_prob,
        )
        tensor = rgb_uint8_to_half_tensor(rgb)
        # Class index convention matching Miru Rust daemon: 0 = live, 1 = spoof!
        target_cls = 0 if rec["label"] == 1 else 1
        if rec["species"] == "screen_replay":
            sample_w = self.replay_weight
        elif rec["species"] == "screen_photo":
            sample_w = self.screen_photo_weight
        elif rec["dataset"] == "lcc_fasd" and rec["label"] == 1:
            sample_w = self.lcc_live_weight
        else:
            sample_w = 1.0
        return tensor, target_cls, sample_w


class EvalRgbDataset(Dataset):
    def __init__(self, rgb_arr: np.ndarray):
        self.rgb_arr = rgb_arr

    def __len__(self) -> int:
        return len(self.rgb_arr)

    def __getitem__(self, idx: int) -> torch.Tensor:
        return rgb_uint8_to_half_tensor(self.rgb_arr[idx])


# ---------------------------------------------------------------------------
# Backbones (all Apache-2.0 / MIT, single 2-logit [live, spoof] head)
# ---------------------------------------------------------------------------

class HFClassifierWrapper(nn.Module):
    def __init__(self, hf_model: nn.Module):
        super().__init__()
        self.model = hf_model

    def forward(self, pixel_values: torch.Tensor) -> torch.Tensor:
        return self.model(pixel_values=pixel_values).logits


class Dinov2PadClassifier(nn.Module):
    def __init__(self, repo_id: str = "facebook/dinov2-small", dropout: float = 0.15, freeze_early_blocks: int = 0):
        super().__init__()
        self.backbone = AutoModel.from_pretrained(repo_id)
        if freeze_early_blocks > 0:
            if hasattr(self.backbone, "embeddings"):
                for p in self.backbone.embeddings.parameters():
                    p.requires_grad = False
            layers = getattr(getattr(self.backbone, "encoder", None), "layer", None)
            if layers is not None:
                for blk in list(layers)[:freeze_early_blocks]:
                    for p in blk.parameters():
                        p.requires_grad = False
        hidden = self.backbone.config.hidden_size
        self.drop = nn.Dropout(dropout)
        # Combine CLS + mean patch token for strong local texture (moire/print) + global pose cues
        self.head = nn.Linear(hidden * 2, 2)

    def forward(self, pixel_values: torch.Tensor) -> torch.Tensor:
        out = self.backbone(pixel_values=pixel_values).last_hidden_state
        cls_tok = out[:, 0]
        patch_mean = out[:, 1:].mean(dim=1)
        feat = torch.cat([cls_tok, patch_mean], dim=-1)
        return self.head(self.drop(feat))


class TimmPadClassifier(nn.Module):
    def __init__(self, model_name: str, drop_rate: float = 0.2):
        super().__init__()
        self.model = timm.create_model(model_name, pretrained=True, num_classes=2, drop_rate=drop_rate)

    def forward(self, pixel_values: torch.Tensor) -> torch.Tensor:
        return self.model(pixel_values)


def build_backbone(
    backbone: str,
    dropout_override: Optional[float] = None,
    freeze_early_blocks: int = 0,
) -> tuple[nn.Module, float]:
    """Return (model outputting [B, 2] with index 0=live, 1=spoof, default_lr)."""
    if backbone == "molkaatb":
        m = AutoModelForImageClassification.from_pretrained("Molkaatb/Liveness_Vit", subfolder="checkpoint-1268")
        # Verified earlier: id2label={0: 'real', 1: 'spoof'} -> live_index == 0!
        return HFClassifierWrapper(m), 2.5e-5
    if backbone == "vit_base":
        m = AutoModelForImageClassification.from_pretrained(
            "google/vit-base-patch16-224",
            num_labels=2,
            ignore_mismatched_sizes=True,
        )
        return HFClassifierWrapper(m), 3.0e-5
    if backbone == "dinov2_small":
        dr = dropout_override if dropout_override is not None else 0.15
        return Dinov2PadClassifier("facebook/dinov2-small", dropout=dr, freeze_early_blocks=freeze_early_blocks), 3.5e-5
    if backbone == "convnext_tiny":
        dr = dropout_override if dropout_override is not None else 0.2
        return TimmPadClassifier("convnext_tiny.fb_in22k_ft_in1k", drop_rate=dr), 1.0e-4
    if backbone == "eva02_tiny":
        dr = dropout_override if dropout_override is not None else 0.15
        return TimmPadClassifier("eva02_tiny_patch14_224.mim_in22k_ft_in22k_in1k", drop_rate=dr), 5.0e-5
    raise ValueError(f"Unknown backbone: {backbone}")


def focal_smooth_ce_loss(
    logits: torch.Tensor,
    targets: torch.Tensor,
    sample_weights: torch.Tensor,
    label_smoothing: float = 0.05,
    gamma: float = 1.5,
) -> torch.Tensor:
    ce = F.cross_entropy(logits, targets, reduction="none", label_smoothing=label_smoothing)
    pt = torch.softmax(logits, dim=-1).gather(1, targets.unsqueeze(1)).squeeze(1).clamp(1e-6, 1.0)
    focal = ((1.0 - pt) ** gamma) * ce
    return (focal * sample_weights).mean()


def iso_metrics(live_scores: np.ndarray, labels: np.ndarray, species: np.ndarray, threshold: float) -> dict[str, Any]:
    pred_live = live_scores >= threshold
    live_mask = labels == 1
    bpcer = float(np.mean(~pred_live[live_mask])) if np.any(live_mask) else 0.0
    apcer_by_sp: dict[str, float] = {}
    for sp in sorted({str(s) for s in species[labels == 0]}):
        m = (labels == 0) & (species == sp)
        if np.any(m):
            apcer_by_sp[sp] = round(float(np.mean(pred_live[m])), 5)
    apcer_max = max(apcer_by_sp.values()) if apcer_by_sp else 0.0
    auc = float(roc_auc_score(labels, live_scores)) if len(np.unique(labels)) == 2 else 0.5
    return {
        "threshold": round(float(threshold), 5),
        "apcer_by_species": apcer_by_sp,
        "apcer_max": round(apcer_max, 5),
        "bpcer": round(bpcer, 5),
        "acer": round(0.5 * (apcer_max + bpcer), 5),
        "auc": round(auc, 5),
    }


def calibrate_joint_val_threshold(
    val_scores_by_ds: dict[str, np.ndarray],
    val_labels_by_ds: dict[str, np.ndarray],
    val_species_by_ds: dict[str, np.ndarray],
    max_apcer: float = 0.065,
) -> tuple[float, dict[str, dict[str, Any]]]:
    """Calibrate ONE shared threshold strictly on val_m targeting max APCER <= max_apcer across ALL 5 species."""
    all_s = np.concatenate(list(val_scores_by_ds.values()))
    lo, hi = float(np.percentile(all_s, 0.2)), float(np.percentile(all_s, 99.8))
    ths = np.unique(np.concatenate([np.linspace(lo, hi, 600), np.quantile(all_s, np.linspace(0.005, 0.995, 250))]))

    best_th = float(np.median(all_s))
    best_obj = 1e9
    found = False
    for th in ths:
        m_cs = iso_metrics(val_scores_by_ds["celeba_spoof"], val_labels_by_ds["celeba_spoof"], val_species_by_ds["celeba_spoof"], float(th))
        m_lc = iso_metrics(val_scores_by_ds["lcc_fasd"], val_labels_by_ds["lcc_fasd"], val_species_by_ds["lcc_fasd"], float(th))
        worst_ap = max(m_cs["apcer_max"], m_lc["apcer_max"])
        worst_bp = max(m_cs["bpcer"], m_lc["bpcer"])
        mean_bp = 0.5 * (m_cs["bpcer"] + m_lc["bpcer"])
        if worst_ap <= max_apcer:
            obj = worst_bp + 0.3 * mean_bp
            if not found or obj < best_obj:
                found = True
                best_obj = obj
                best_th = float(th)
    if not found:
        for th in ths:
            m_cs = iso_metrics(val_scores_by_ds["celeba_spoof"], val_labels_by_ds["celeba_spoof"], val_species_by_ds["celeba_spoof"], float(th))
            m_lc = iso_metrics(val_scores_by_ds["lcc_fasd"], val_labels_by_ds["lcc_fasd"], val_species_by_ds["lcc_fasd"], float(th))
            worst_ap = max(m_cs["apcer_max"], m_lc["apcer_max"])
            worst_bp = max(m_cs["bpcer"], m_lc["bpcer"])
            obj = worst_bp + max(0.0, worst_ap - max_apcer) * 6.0
            if obj < best_obj:
                best_obj = obj
                best_th = float(th)

    metrics = {
        dn: iso_metrics(val_scores_by_ds[dn], val_labels_by_ds[dn], val_species_by_ds[dn], best_th)
        for dn in ("celeba_spoof", "lcc_fasd")
    }
    return best_th, metrics


@torch.no_grad()
def predict_logits_torch(model: nn.Module, rgb_arr: np.ndarray, device: torch.device, batch_size: int = 128) -> np.ndarray:
    model.eval()
    dl = DataLoader(EvalRgbDataset(rgb_arr), batch_size=batch_size, shuffle=False, num_workers=4, pin_memory=True)
    outs = []
    for x in dl:
        x = x.to(device, non_blocking=True)
        with torch.amp.autocast("cuda", dtype=torch.bfloat16, enabled=(device.type == "cuda")):
            logits = model(x)
        outs.append(logits.float().cpu().numpy())
    return np.vstack(outs)


def predict_logits_ort(onnx_path: Path, rgb_arr: np.ndarray, batch_size: int = 64) -> np.ndarray:
    runner = OrtModelRunner(onnx_path, intra_threads=0, allow_spinning=True)
    outs = []
    n = len(rgb_arr)
    for i in range(0, n, batch_size):
        chunk = rgb_arr[i : i + batch_size]
        arr = (chunk.astype(np.float32) / 255.0 - 0.5) / 0.5
        blob = np.ascontiguousarray(np.transpose(arr, (0, 3, 1, 2)))
        outs.append(runner.run(blob))
    return np.vstack(outs)


def build_balanced_sampler(records: list[dict[str, Any]], samples_per_epoch: int) -> WeightedRandomSampler:
    """50% live (25% CelebA live, 25% LCC live) + 50% spoof (screen_replay 2x upweighted)."""
    group_targets = {
        ("celeba_spoof", "live"): 0.25,
        ("lcc_fasd", "live"): 0.25,
        ("celeba_spoof", "print"): 0.08,
        ("celeba_spoof", "screen_photo"): 0.11,
        ("celeba_spoof", "mask"): 0.06,
        ("lcc_fasd", "eval_spoof"): 0.07,
        ("lcc_fasd", "screen_replay"): 0.18,
    }
    counts = Counter((r["dataset"], r["species"]) for r in records)
    weights = []
    for r in records:
        key = (r["dataset"], r["species"])
        tgt = group_targets.get(key, 0.02)
        weights.append(tgt / max(counts[key], 1))
    return WeightedRandomSampler(weights=torch.DoubleTensor(weights), num_samples=samples_per_epoch, replacement=True)


def train_backbone(
    backbone: str,
    work_dir: Path,
    epochs: int,
    batch_size: int,
    lr_override: Optional[float],
    samples_per_epoch: int,
    seed: int = 42,
    backlit_aug: bool = False,
    backlit_prob: float = 0.25,
    sidelight_aug: bool = False,
    sidelight_prob: float = 0.25,
    lcc_live_weight: float = 1.3,
    replay_weight: float = 2.0,
    screen_photo_weight: float = 1.3,
    dropout_override: Optional[float] = None,
    freeze_early_blocks: int = 0,
    weight_decay: float = 0.05,
) -> Path:
    seed_everything(seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    run_dir = work_dir / "runs" / backbone
    run_dir.mkdir(parents=True, exist_ok=True)

    train_records = [json.loads(l) for l in (work_dir / "train_manifest.jsonl").read_text().splitlines() if l.strip()]
    eval_npz = np.load(work_dir / "eval_crops_224.npz", allow_pickle=True)

    val_rgb = {dn: eval_npz[f"{dn}_rgb"][eval_npz[f"{dn}_val_m"]] for dn in ("celeba_spoof", "lcc_fasd")}
    val_labels = {dn: eval_npz[f"{dn}_labels"][eval_npz[f"{dn}_val_m"]] for dn in ("celeba_spoof", "lcc_fasd")}
    val_species = {dn: eval_npz[f"{dn}_species"][eval_npz[f"{dn}_val_m"]] for dn in ("celeba_spoof", "lcc_fasd")}

    model, default_lr = build_backbone(backbone, dropout_override=dropout_override, freeze_early_blocks=freeze_early_blocks)
    lr = lr_override if lr_override is not None else default_lr
    model.to(device)
    n_params = sum(p.numel() for p in model.parameters()) / 1e6
    n_trainable = sum(p.numel() for p in model.parameters() if p.requires_grad) / 1e6
    print(
        f"\n=== Training {backbone} ({n_params:.1f}M params, {n_trainable:.1f}M trainable) | lr={lr} wd={weight_decay} | epochs={epochs} | "
        f"backlit_aug={backlit_aug} (p={backlit_prob:.2f}) | sidelight_aug={sidelight_aug} (p={sidelight_prob:.2f}) | "
        f"lcc_live_w={lcc_live_weight:.2f} replay_w={replay_weight:.2f} sp_w={screen_photo_weight:.2f} freeze={freeze_early_blocks} | device={device} ===",
        flush=True,
    )

    ds = PadTrainDataset(
        work_dir,
        train_records,
        seed=seed,
        backlit_aug=backlit_aug,
        backlit_prob=backlit_prob,
        sidelight_aug=sidelight_aug,
        sidelight_prob=sidelight_prob,
        lcc_live_weight=lcc_live_weight,
        replay_weight=replay_weight,
        screen_photo_weight=screen_photo_weight,
    )
    sampler = build_balanced_sampler(train_records, samples_per_epoch=samples_per_epoch)
    dl = DataLoader(ds, batch_size=batch_size, sampler=sampler, num_workers=8, pin_memory=True, persistent_workers=True, drop_last=True)

    optimizer = torch.optim.AdamW([p for p in model.parameters() if p.requires_grad], lr=lr, weight_decay=weight_decay)
    total_steps = epochs * len(dl)
    warmup_steps = max(len(dl) // 2, 1)

    def lr_lambda(step: int) -> float:
        if step < warmup_steps:
            return float(step + 1) / float(warmup_steps)
        prog = float(step - warmup_steps) / float(max(1, total_steps - warmup_steps))
        return 0.05 + 0.95 * 0.5 * (1.0 + math.cos(math.pi * prog))

    scheduler = torch.optim.lr_scheduler.LambdaLR(optimizer, lr_lambda)

    best_score = 1e9
    best_ckpt = run_dir / "best.pt"
    history = []

    for epoch in range(1, epochs + 1):
        t0 = time.time()
        model.train()
        loss_sum = 0.0
        steps = 0
        for x, y, sw in tqdm(dl, desc=f"{backbone} E{epoch}/{epochs}", leave=False):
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

        # Strictly evaluate ONLY on val_m (zero test_m touch!)
        val_scores: dict[str, np.ndarray] = {}
        for dn in ("celeba_spoof", "lcc_fasd"):
            lg = predict_logits_torch(model, val_rgb[dn], device)
            probs = softmax_np(lg, axis=1)
            val_scores[dn] = to_logit(probs[:, 0])

        th, val_m_res = calibrate_joint_val_threshold(val_scores, val_labels, val_species, max_apcer=0.060)
        cs = val_m_res["celeba_spoof"]
        lc = val_m_res["lcc_fasd"]
        worst_ap = max(cs["apcer_max"], lc["apcer_max"])
        worst_bp = max(cs["bpcer"], lc["bpcer"])
        mean_bp = 0.5 * (cs["bpcer"] + lc["bpcer"])
        # Selection objective: prioritize hitting <6% val APCER + lowest worst/mean BPCER
        sel_obj = worst_bp + 0.3 * mean_bp + max(0.0, worst_ap - 0.060) * 6.0

        dt = time.time() - t0
        print(
            f"  [E{epoch}/{epochs} {dt:.0f}s] loss={loss_sum/max(steps,1):.4f} | th={th:+.3f} | "
            f"val CelebA: AP={cs['apcer_max']*100:4.2f}% BP={cs['bpcer']*100:4.2f}% AUC={cs['auc']:.4f} {cs['apcer_by_species']} | "
            f"val LCC: AP={lc['apcer_max']*100:4.2f}% BP={lc['bpcer']*100:4.2f}% AUC={lc['auc']:.4f} {lc['apcer_by_species']}",
            flush=True,
        )
        rec_ep = {
            "epoch": epoch,
            "loss": round(loss_sum / max(steps, 1), 5),
            "val_threshold": round(th, 5),
            "val_celeba": cs,
            "val_lcc": lc,
            "sel_obj": round(sel_obj, 5),
        }
        history.append(rec_ep)
        if sel_obj < best_score:
            best_score = sel_obj
            torch.save(
                {
                    "backbone": backbone,
                    "epoch": epoch,
                    "state_dict": model.state_dict(),
                    "val_threshold": th,
                    "val_metrics": val_m_res,
                },
                best_ckpt,
            )
            print(f"    -> New best checkpoint saved ({best_ckpt.name}, obj={sel_obj:.4f})", flush=True)

    (run_dir / "train_history.json").write_text(json.dumps(history, indent=2))
    return best_ckpt


def _assert_single_file_onnx(onnx_path: Path) -> None:
    sidecar = Path(f"{onnx_path}.data")
    if sidecar.exists():
        m = onnx.load(str(onnx_path), load_external_data=True)
        onnx.save_model(m, str(onnx_path), save_as_external_data=False)
        sidecar.unlink(missing_ok=True)
    if Path(f"{onnx_path}.data").exists():
        raise RuntimeError(f"External .data sidecar still present for {onnx_path}")


def export_and_quantize(backbone: str, work_dir: Path) -> dict[str, Any]:
    run_dir = work_dir / "runs" / backbone
    ckpt = torch.load(run_dir / "best.pt", map_location="cpu", weights_only=False)
    model, _ = build_backbone(backbone)
    model.load_state_dict(ckpt["state_dict"], strict=True)
    model.eval()

    fp32_path = run_dir / "model_fp32.onnx"
    int8_path = run_dir / "model_int8.onnx"
    dummy = torch.randn(1, 3, 224, 224)

    print(f"\n[export] Exporting {backbone} -> {fp32_path} (opset 18, dynamic batch)...", flush=True)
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
        print(f"  Verify FP32 ONNX (batch={bs}): max abs diff = {diff:.2e}")
        if diff > 1e-3:
            raise RuntimeError(f"FP32 ONNX mismatch ({diff} > 1e-3)")

    print(f"[export] Dynamic INT8 quantizing -> {int8_path}...", flush=True)
    if backbone == "convnext_tiny":
        # Quantize 1x1 MatMul/Gemm layers (>95% of params) while keeping 7x7 depthwise Conv in fast AVX2 FP32.
        quantize_dynamic(
            str(fp32_path),
            str(int8_path),
            weight_type=QuantType.QUInt8,
            op_types_to_quantize=["MatMul", "Gemm"],
        )
    else:
        quantize_dynamic(str(fp32_path), str(int8_path), weight_type=QuantType.QUInt8)
    _assert_single_file_onnx(int8_path)

    # Verify val_m parity (FP32 vs INT8) and CPU latency (intra_threads=4, allow_spinning=False)
    eval_npz = np.load(work_dir / "eval_crops_224.npz", allow_pickle=True)
    val_rgb = {dn: eval_npz[f"{dn}_rgb"][eval_npz[f"{dn}_val_m"]] for dn in ("celeba_spoof", "lcc_fasd")}
    val_labels = {dn: eval_npz[f"{dn}_labels"][eval_npz[f"{dn}_val_m"]] for dn in ("celeba_spoof", "lcc_fasd")}
    val_species = {dn: eval_npz[f"{dn}_species"][eval_npz[f"{dn}_val_m"]] for dn in ("celeba_spoof", "lcc_fasd")}

    summary: dict[str, Any] = {"backbone": backbone, "best_epoch": int(ckpt["epoch"])}
    dummy_np = np.random.randn(1, 3, 224, 224).astype(np.float32)
    for tag, mpath in (("fp32", fp32_path), ("int8", int8_path)):
        scores = {}
        for dn in ("celeba_spoof", "lcc_fasd"):
            lg = predict_logits_ort(mpath, val_rgb[dn])
            scores[dn] = to_logit(softmax_np(lg, axis=1)[:, 0])
        th, val_res = calibrate_joint_val_threshold(scores, val_labels, val_species, max_apcer=0.060)
        runner = OrtModelRunner(mpath, intra_threads=4, allow_spinning=False)
        lat = benchmark_latency_ms(runner.run, dummy_np, warmup=10, iters=50)
        sz_mb = round(mpath.stat().st_size / (1024 * 1024), 2)
        summary[tag] = {
            "path": str(mpath),
            "size_mb": sz_mb,
            "sha256": sha256_file(mpath),
            "ort_cpu_4t_p50_ms": round(lat["p50_ms"], 2),
            "ort_cpu_4t_p95_ms": round(lat["p95_ms"], 2),
            "val_threshold": round(th, 5),
            "val_metrics": val_res,
        }
        cs, lc = val_res["celeba_spoof"], val_res["lcc_fasd"]
        print(
            f"  [{backbone} {tag.upper()}] {sz_mb:5.1f} MB | CPU p50={lat['p50_ms']:5.2f}ms (p95={lat['p95_ms']:5.2f}ms) | "
            f"val th={th:+.3f} | CelebA AP={cs['apcer_max']*100:.2f}% BP={cs['bpcer']*100:.2f}% AUC={cs['auc']:.4f} | "
            f"LCC AP={lc['apcer_max']*100:.2f}% BP={lc['bpcer']*100:.2f}% AUC={lc['auc']:.4f}",
            flush=True,
        )

    (run_dir / "export_summary.json").write_text(json.dumps(summary, indent=2))
    return summary


def eval_heldout_test(onnx_path: Path, work_dir: Path, max_val_apcer: float = 0.060) -> dict[str, Any]:
    """Calibrate threshold ONLY on val_m, then evaluate ONCE on strictly held-out test_m."""
    eval_npz = np.load(work_dir / "eval_crops_224.npz", allow_pickle=True)
    val_scores, val_labels, val_species = {}, {}, {}
    test_scores, test_labels, test_species = {}, {}, {}
    for dn in ("celeba_spoof", "lcc_fasd"):
        vm, tm = eval_npz[f"{dn}_val_m"], eval_npz[f"{dn}_test_m"]
        lg_v = predict_logits_ort(onnx_path, eval_npz[f"{dn}_rgb"][vm])
        lg_t = predict_logits_ort(onnx_path, eval_npz[f"{dn}_rgb"][tm])
        val_scores[dn] = to_logit(softmax_np(lg_v, axis=1)[:, 0])
        test_scores[dn] = to_logit(softmax_np(lg_t, axis=1)[:, 0])
        val_labels[dn] = eval_npz[f"{dn}_labels"][vm]
        test_labels[dn] = eval_npz[f"{dn}_labels"][tm]
        val_species[dn] = eval_npz[f"{dn}_species"][vm]
        test_species[dn] = eval_npz[f"{dn}_species"][tm]

    th, val_res = calibrate_joint_val_threshold(val_scores, val_labels, val_species, max_apcer=max_val_apcer)
    test_res = {
        dn: iso_metrics(test_scores[dn], test_labels[dn], test_species[dn], th)
        for dn in ("celeba_spoof", "lcc_fasd")
    }
    runner = OrtModelRunner(onnx_path, intra_threads=4, allow_spinning=False)
    lat = benchmark_latency_ms(runner.run, np.random.randn(1, 3, 224, 224).astype(np.float32), warmup=10, iters=60)
    out = {
        "onnx_path": str(onnx_path),
        "size_mb": round(onnx_path.stat().st_size / (1024 * 1024), 2),
        "sha256": sha256_file(onnx_path),
        "ort_cpu_4t_p50_ms": round(lat["p50_ms"], 2),
        "ort_cpu_4t_p95_ms": round(lat["p95_ms"], 2),
        "val_calibrated_threshold": round(th, 5),
        "val_metrics": val_res,
        "test_metrics": test_res,
    }
    print(f"\n=== HELD-OUT test_m EVALUATION: {onnx_path.name} ({out['size_mb']} MB, CPU p50={out['ort_cpu_4t_p50_ms']}ms) ===")
    print(f"  val_m-calibrated threshold = {th:+.5f} (target val APCER <= {max_val_apcer*100:.1f}%)")
    for dn in ("celeba_spoof", "lcc_fasd"):
        m = test_res[dn]
        print(
            f"  test_m {dn:14s}: APCER_max={m['apcer_max']*100:5.2f}% BPCER={m['bpcer']*100:5.2f}% "
            f"ACER={m['acer']*100:5.2f}% AUC={m['auc']:.4f} | {m['apcer_by_species']}"
        )
    return out


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--work-dir", type=Path, default=Path("/tmp/miru_pad_train"))
    parser.add_argument("--prepare-data", action="store_true")
    parser.add_argument("--train", action="store_true")
    parser.add_argument("--export", action="store_true")
    parser.add_argument("--eval-test", action="store_true")
    parser.add_argument("--backbone", type=str, default="molkaatb", choices=["molkaatb", "dinov2_small", "convnext_tiny", "vit_base", "eva02_tiny"])
    parser.add_argument("--epochs", type=int, default=7)
    parser.add_argument("--batch-size", type=int, default=64)
    parser.add_argument("--lr", type=float, default=None)
    parser.add_argument("--samples-per-epoch", type=int, default=16000)
    parser.add_argument("--onnx", type=Path, default=None)
    parser.add_argument("--max-val-apcer", type=float, default=0.060)
    parser.add_argument(
        "--backlit-aug",
        action="store_true",
        help="Apply symmetric optical veiling-glare / backlit bloom augmentation during training",
    )
    parser.add_argument(
        "--backlit-prob",
        type=float,
        default=0.20,
        help="Probability of applying backlit veiling-glare augmentation (default: 0.20)",
    )
    parser.add_argument(
        "--sidelight-aug",
        action="store_true",
        help="Apply symmetric directional window side-lighting (half-sun / half-shadow) augmentation",
    )
    parser.add_argument(
        "--sidelight-prob",
        type=float,
        default=0.20,
        help="Probability of applying directional side-lighting augmentation (default: 0.20)",
    )
    parser.add_argument(
        "--lcc-live-weight",
        type=float,
        default=1.3,
        help="Loss sample weight for LCC-FASD live frames (default: 1.3)",
    )
    parser.add_argument(
        "--replay-weight",
        type=float,
        default=2.0,
        help="Loss sample weight for screen_replay spoof frames (default: 2.0)",
    )
    parser.add_argument(
        "--screen-photo-weight",
        type=float,
        default=1.3,
        help="Loss sample weight for CelebA screen_photo spoof frames (default: 1.3)",
    )
    parser.add_argument(
        "--dropout",
        type=float,
        default=None,
        help="Override head dropout rate (default: backbone default)",
    )
    parser.add_argument(
        "--freeze-early-blocks",
        type=int,
        default=0,
        help="Freeze embeddings + first N ViT blocks on dinov2_small to prevent small-dataset subject overfitting (default: 0)",
    )
    parser.add_argument(
        "--weight-decay",
        type=float,
        default=0.05,
        help="AdamW weight decay (default: 0.05)",
    )
    args = parser.parse_args()

    if args.prepare_data:
        prepare_data(
            args.work_dir,
            celeba_quotas={"live": 4500, "print": 2500, "screen_photo": 3000, "mask": 2000},
        )
    if args.train:
        train_backbone(
            backbone=args.backbone,
            work_dir=args.work_dir,
            epochs=args.epochs,
            batch_size=args.batch_size,
            lr_override=args.lr,
            samples_per_epoch=args.samples_per_epoch,
            backlit_aug=args.backlit_aug,
            backlit_prob=args.backlit_prob,
            sidelight_aug=args.sidelight_aug,
            sidelight_prob=args.sidelight_prob,
            lcc_live_weight=args.lcc_live_weight,
            replay_weight=args.replay_weight,
            screen_photo_weight=args.screen_photo_weight,
            dropout_override=args.dropout,
            freeze_early_blocks=args.freeze_early_blocks,
            weight_decay=args.weight_decay,
        )
    if args.export:
        export_and_quantize(args.backbone, args.work_dir)
    if args.eval_test:
        target = args.onnx or (args.work_dir / "runs" / args.backbone / "model_int8.onnx")
        eval_heldout_test(target, args.work_dir, max_val_apcer=args.max_val_apcer)


if __name__ == "__main__":
    main()
