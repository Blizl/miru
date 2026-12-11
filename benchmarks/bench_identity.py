"""Benchmark 1: Identity Accuracy & FAR <= 1/50,000 Calibration.

Evaluates:
  - w600k_mbf.onnx (Glance 0.4.0 baseline)
  - w600k_r50.onnx (InsightFace buffalo_l)
  - glint360k_r100.onnx (InsightFace antelopev2)
  - adaface_ir50_webface4m.onnx (AdaFace IR50 WebFace4M)
  - adaface_ir101_webface12m.onnx (AdaFace IR101 WebFace12M)

Protocols:
  1. Channel order & normalization sanity check via 10-fold .bin evaluation
     (lfw.bin, agedb_30.bin, cfp_fp.bin), verifying LFW >= 99.3%.
  2. Large-scale subject-disjoint E2E evaluation (SCRFD -> 5-pt align -> embed)
     on identity-labeled LFW, AgeDB, and CFP-FP:
       - 50/50 strictly subject-disjoint Calibration vs Held-Out Test splits
       - N_imp = 500,000 cal + 500,000 test (1,000,000 total per dataset)
       - Calibrates tau on Calibration split for 95% Clopper-Pearson upper bound
         FAR <= 2.0e-5 (1/50,000), evaluates Held-Out FAR, CP95 upper bound, FRR,
         and TAR @ FAR={1e-3, 1e-4, 2e-5}.
       - Evaluates K=5 multi-capture enrollment: L2-normalized centroid matching vs
         raw max-of-K vs Sidak-adjusted max-of-K (FAR_1 <= 4.0e-6).
  3. Per-frame inference latency (p50, p95 ms) on ORT CPU and OpenVINO devices.

Outputs:
  benchmarks/results/identity_results.json
  benchmarks/results/identity_results.md
"""

from __future__ import annotations

import argparse
import json
import pickle
from collections import defaultdict
from pathlib import Path
from typing import Any, Sequence

import cv2
import numpy as np
import openvino as ov
from sklearn.model_selection import KFold
from tqdm import tqdm

from common_vision import (
    BENCH_DIR,
    DATASETS_DIR,
    MODELS_DIR,
    RESULTS_DIR,
    FaceDetectorSCRFD,
    OpenVinoModelRunner,
    OrtModelRunner,
    align_face_112,
    benchmark_latency_ms,
    clopper_pearson_upper,
    l2_normalize,
    preprocess_face_112,
    run_batched_ov,
)

TARGET_FAR = 2.0e-5  # 1 in 50,000
UNIFIED_CENTROID_TAU = 0.42

RECOGNIZER_SPECS = [
    {
        "name": "w600k_mbf",
        "file": "w600k_mbf.onnx",
        "role": "baseline_glance",
        "channel_order": "RGB",
        "norm": "arcface",
    },
    {
        "name": "w600k_r50",
        "file": "w600k_r50.onnx",
        "role": "candidate",
        "channel_order": "RGB",
        "norm": "arcface",
    },
    {
        "name": "glint360k_r100",
        "file": "glint360k_r100.onnx",
        "role": "candidate",
        "channel_order": "RGB",
        "norm": "arcface",
    },
    {
        "name": "adaface_ir50_webface4m",
        "file": "adaface_ir50_webface4m.onnx",
        "role": "candidate",
        "channel_order": "RGB",
        "norm": "adaface",
    },
]

EXTRA_LATENCY_RECOGNIZERS = [
    {
        "name": "adaface_ir101_webface12m",
        "file": "adaface_ir101_webface12m.onnx",
    },
]


def load_bin_pack(bin_path: Path) -> tuple[list[np.ndarray], np.ndarray]:
    with open(bin_path, "rb") as f:
        bins, issame_list = pickle.load(f, encoding="bytes")
    imgs = []
    for raw in bins:
        arr = np.frombuffer(raw, dtype=np.uint8)
        img_bgr = cv2.imdecode(arr, cv2.IMREAD_COLOR)
        if img_bgr.shape[:2] != (112, 112):
            img_bgr = cv2.resize(img_bgr, (112, 112))
        imgs.append(img_bgr)
    return imgs, np.asarray(issame_list, dtype=bool)


def _embed_images_ov(model_path: Path, imgs_bgr: Sequence[np.ndarray], channel_order: str, norm: str) -> np.ndarray:
    blobs = np.concatenate(
        [preprocess_face_112(im, channel_order=channel_order, norm=norm) for im in imgs_bgr],
        axis=0,
    )
    return l2_normalize(run_batched_ov(model_path, blobs, batch_size=64))


def eval_10fold_bin(
    model_path: Path,
    imgs_bgr: list[np.ndarray],
    issame: np.ndarray,
    channel_order: str,
    norm: str,
) -> float:
    embs_avg = _embed_images_ov(model_path, imgs_bgr, channel_order=channel_order, norm=norm)

    e1 = embs_avg[0::2]
    e2 = embs_avg[1::2]
    sims = np.sum(e1 * e2, axis=1)

    kf = KFold(n_splits=10, shuffle=False)
    accs = []
    thresholds = np.linspace(-0.2, 0.9, 1101)
    for train_idx, test_idx in kf.split(sims):
        s_tr = sims[train_idx]
        y_tr = issame[train_idx]
        best_acc = -1.0
        best_th = 0.0
        for th in thresholds:
            acc = float(np.mean((s_tr >= th) == y_tr))
            if acc > best_acc:
                best_acc = acc
                best_th = float(th)
        s_te = sims[test_idx]
        y_te = issame[test_idx]
        accs.append(float(np.mean((s_te >= best_th) == y_te)))
    return float(np.mean(accs))


def verify_preprocessing_sanity() -> dict[str, dict[str, float]]:
    print("=== Stage 1: 10-fold .bin Preprocessing Sanity Verification ===", flush=True)
    cache_dir = RESULTS_DIR / "cache"
    cache_dir.mkdir(parents=True, exist_ok=True)
    bins = None
    sanity_results: dict[str, dict[str, float]] = {}
    for spec in RECOGNIZER_SPECS:
        name = spec["name"]
        sc_path = cache_dir / f"sanity_{name}.json"
        old_rec = json.loads(sc_path.read_text()) if sc_path.exists() else None
        if old_rec is not None and "agedb_probe_rgb_acc" in old_rec and "cfp_probe_rgb_acc" in old_rec:
            spec["channel_order"] = old_rec["verified_channel_order"]
            sanity_results[name] = old_rec
            print(
                f"  [cached] {name}: channel={old_rec['verified_channel_order']} | "
                f"LFW={old_rec['lfw_10fold_acc']:.4f}, AgeDB-30={old_rec['agedb30_10fold_acc']:.4f}, CFP-FP={old_rec['cfp_fp_10fold_acc']:.4f}",
                flush=True,
            )
            continue

        if bins is None:
            bins = {
                "lfw_10fold": load_bin_pack(DATASETS_DIR / "eval_bins" / "lfw.bin"),
                "agedb30_10fold": load_bin_pack(DATASETS_DIR / "eval_bins" / "agedb_30.bin"),
                "cfp_fp_10fold": load_bin_pack(DATASETS_DIR / "eval_bins" / "cfp_fp.bin"),
            }
        mpath = MODELS_DIR / spec["file"]

        def _probe_acc(bin_key: str, n_pairs: int, ch: str) -> float:
            imgs, y = bins[bin_key]
            sub_imgs = imgs[: 2 * n_pairs]
            sub_y = y[:n_pairs]
            embs = _embed_images_ov(mpath, sub_imgs, channel_order=ch, norm=spec["norm"])
            sims = np.sum(embs[0::2] * embs[1::2], axis=1)
            ths = np.linspace(0.0, 0.7, 71)
            return float(np.max(np.mean((sims[:, None] >= ths[None, :]) == sub_y[:, None], axis=0)))

        # Disambiguate channel order empirically on AgeDB-30 & CFP-FP (1,000 pairs each)
        age_rgb = _probe_acc("agedb30_10fold", 1000, "RGB")
        age_bgr = _probe_acc("agedb30_10fold", 1000, "BGR")
        cfp_rgb = _probe_acc("cfp_fp_10fold", 1000, "RGB")
        cfp_bgr = _probe_acc("cfp_fp_10fold", 1000, "BGR")
        comb_rgb = age_rgb + cfp_rgb
        comb_bgr = age_bgr + cfp_bgr
        if abs(comb_rgb - comb_bgr) < 1e-9:
            full_age_rgb = eval_10fold_bin(mpath, *bins["agedb30_10fold"], channel_order="RGB", norm=spec["norm"])
            full_age_bgr = eval_10fold_bin(mpath, *bins["agedb30_10fold"], channel_order="BGR", norm=spec["norm"])
            full_cfp_rgb = eval_10fold_bin(mpath, *bins["cfp_fp_10fold"], channel_order="RGB", norm=spec["norm"])
            full_cfp_bgr = eval_10fold_bin(mpath, *bins["cfp_fp_10fold"], channel_order="BGR", norm=spec["norm"])
            chosen = "RGB" if (full_age_rgb + full_cfp_rgb) >= (full_age_bgr + full_cfp_bgr) else "BGR"
        else:
            chosen = "RGB" if comb_rgb > comb_bgr else "BGR"
        spec["channel_order"] = chosen

        if old_rec is not None and old_rec.get("verified_channel_order") == chosen and "lfw_10fold_acc" in old_rec:
            lfw_acc = float(old_rec["lfw_10fold_acc"])
            agedb_acc = float(old_rec["agedb30_10fold_acc"])
            cfp_acc = float(old_rec["cfp_fp_10fold_acc"])
        else:
            lfw_acc = eval_10fold_bin(mpath, *bins["lfw_10fold"], channel_order=chosen, norm=spec["norm"])
            agedb_acc = eval_10fold_bin(mpath, *bins["agedb30_10fold"], channel_order=chosen, norm=spec["norm"])
            cfp_acc = eval_10fold_bin(mpath, *bins["cfp_fp_10fold"], channel_order=chosen, norm=spec["norm"])

        rec = {
            "verified_channel_order": chosen,
            "agedb_probe_rgb_acc": round(age_rgb, 5),
            "agedb_probe_bgr_acc": round(age_bgr, 5),
            "cfp_probe_rgb_acc": round(cfp_rgb, 5),
            "cfp_probe_bgr_acc": round(cfp_bgr, 5),
            "lfw_10fold_acc": round(lfw_acc, 5),
            "agedb30_10fold_acc": round(agedb_acc, 5),
            "cfp_fp_10fold_acc": round(cfp_acc, 5),
        }
        sc_path.write_text(json.dumps(rec, indent=2))
        sanity_results[name] = rec
        print(
            f"  {name}: channel={chosen} (AgeDB1k RGB={age_rgb:.4f}/BGR={age_bgr:.4f}, CFP1k RGB={cfp_rgb:.4f}/BGR={cfp_bgr:.4f}) | "
            f"LFW={lfw_acc:.4f}, AgeDB-30={agedb_acc:.4f}, CFP-FP={cfp_acc:.4f}",
            flush=True,
        )
        if name != "w600k_mbf" and lfw_acc < 0.993:
            raise RuntimeError(f"Sanity check failed for {name}: LFW 10-fold {lfw_acc:.4f} < 0.993")
    return sanity_results


def extract_or_load_dataset_embeddings(
    dataset_name: str,
    detector: FaceDetectorSCRFD,
    runners: dict[str, OrtModelRunner],
    specs: list[dict[str, str]],
) -> dict[str, Any]:
    cache_dir = RESULTS_DIR / "cache"
    cache_dir.mkdir(parents=True, exist_ok=True)
    ds_dir = DATASETS_DIR / dataset_name
    manifest = [json.loads(line) for line in (ds_dir / "manifest.jsonl").read_text().splitlines() if line.strip()]

    align_cache = cache_dir / f"{dataset_name}_aligned.npz"
    if align_cache.exists():
        data = np.load(align_cache, allow_pickle=True)
        valid_indices = data["valid_indices"]
        aligned_crops = data["aligned_crops"]
        subject_ids = data["subject_ids"]
        poses = data["poses"]
        ages = data["ages"]
    else:
        print(f"Running SCRFD + 5-pt alignment on {dataset_name} ({len(manifest)} images)...")
        crops = []
        valid_idx = []
        subjs = []
        pose_list = []
        age_list = []
        missed = 0
        for idx, rec in enumerate(tqdm(manifest, desc=f"Align {dataset_name}")):
            img_bgr = cv2.imread(str(ds_dir / rec["path"]), cv2.IMREAD_COLOR)
            if img_bgr is None:
                missed += 1
                continue
            det = detector.detect_primary(img_bgr)
            if det is None:
                missed += 1
                continue
            _, kps5 = det
            crop = align_face_112(img_bgr, kps5)
            if crop is None:
                missed += 1
                continue
            crops.append(crop)
            valid_idx.append(idx)
            subjs.append(rec["subject_id"])
            pose_list.append(rec.get("pose", "unknown"))
            age_list.append(rec.get("age") if rec.get("age") is not None else -1)
        print(f"  {dataset_name}: aligned {len(crops)}/{len(manifest)} (missed {missed})")
        valid_indices = np.array(valid_idx, dtype=np.int32)
        aligned_crops = np.stack(crops, axis=0)
        subject_ids = np.array(subjs, dtype=object)
        poses = np.array(pose_list, dtype=object)
        ages = np.array(age_list, dtype=np.int32)
        np.savez_compressed(
            align_cache,
            valid_indices=valid_indices,
            aligned_crops=aligned_crops,
            subject_ids=subject_ids,
            poses=poses,
            ages=ages,
        )

    emb_by_model: dict[str, np.ndarray] = {}
    for spec in specs:
        mname = spec["name"]
        emb_file = cache_dir / f"{dataset_name}_{mname}_embs.npy"
        if emb_file.exists():
            emb_by_model[mname] = np.load(emb_file)
            continue
        print(f"  Embedding {dataset_name} with {mname} ({len(aligned_crops)} crops via OpenVINO batch)...")
        arr = _embed_images_ov(MODELS_DIR / spec["file"], list(aligned_crops), channel_order=spec["channel_order"], norm=spec["norm"])
        np.save(emb_file, arr)
        emb_by_model[mname] = arr

    return {
        "subject_ids": subject_ids,
        "poses": poses,
        "ages": ages,
        "embeddings": emb_by_model,
    }


def _build_split_pairs(
    subject_ids: np.ndarray,
    poses: np.ndarray,
    ages: np.ndarray,
    dataset_name: str,
    n_imp_per_split: int = 500_000,
    seed: int = 42,
) -> dict[str, dict[str, np.ndarray]]:
    """50/50 strictly subject-disjoint split into calibration & test with deterministic pairs."""
    rng = np.random.default_rng(seed)
    subj_to_idx: dict[str, list[int]] = defaultdict(list)
    for i, s in enumerate(subject_ids):
        subj_to_idx[str(s)].append(i)

    unique_subjs = sorted(subj_to_idx.keys())
    perm = rng.permutation(len(unique_subjs))
    half = len(unique_subjs) // 2
    cal_subjs = [unique_subjs[i] for i in perm[:half]]
    test_subjs = [unique_subjs[i] for i in perm[half:]]

    out: dict[str, dict[str, np.ndarray]] = {}
    for split_name, subjs in [("cal", cal_subjs), ("test", test_subjs)]:
        indices = np.array([idx for s in subjs for idx in subj_to_idx[s]], dtype=np.int32)
        # Map local subject integer IDs for vectorized pair filtering
        local_subj = np.zeros(len(indices), dtype=np.int32)
        pos = 0
        gen_a, gen_b = [], []
        for s_i, s in enumerate(subjs):
            idxs = subj_to_idx[s]
            n_s = len(idxs)
            local_subj[pos : pos + n_s] = s_i
            pos += n_s
            for a_i in range(n_s):
                for b_i in range(a_i + 1, n_s):
                    ia, ib = idxs[a_i], idxs[b_i]
                    if dataset_name == "cfp":
                        # Include only frontal-profile pairs for CFP-FP primary protocol,
                        # or filter AgeDB-30 >= 30 yr gap if enough pairs exist
                        if poses[ia] == poses[ib]:
                            continue
                    elif dataset_name == "agedb":
                        if ages[ia] >= 0 and ages[ib] >= 0 and abs(int(ages[ia]) - int(ages[ib])) < 30:
                            continue
                    gen_a.append(ia)
                    gen_b.append(ib)

        # Fallback if AgeDB >=30 filter is strict on subset: still keep >=20 or all genuine if small
        if dataset_name == "agedb" and len(gen_a) < 500:
            gen_a, gen_b = [], []
            for s in subjs:
                idxs = subj_to_idx[s]
                for a_i in range(len(idxs)):
                    for b_i in range(a_i + 1, len(idxs)):
                        gen_a.append(idxs[a_i])
                        gen_b.append(idxs[b_i])

        # Sample N_imp cross-ID pairs uniformly without replacement approximation (deduplicating)
        m = len(indices)
        imp_a_parts, imp_b_parts = [], []
        collected = 0
        seen: set[int] = set()
        while collected < n_imp_per_split:
            need = int((n_imp_per_split - collected) * 1.15) + 1024
            r1 = rng.integers(0, m, size=need, dtype=np.int32)
            r2 = rng.integers(0, m, size=need, dtype=np.int32)
            mask = local_subj[r1] != local_subj[r2]
            r1, r2 = r1[mask], r2[mask]
            lo = np.minimum(r1, r2)
            hi = np.maximum(r1, r2)
            keys = lo.astype(np.int64) * m + hi.astype(np.int64)
            # Filter unique keys within batch and against seen
            _, uniq_idx = np.unique(keys, return_index=True)
            for k_idx in uniq_idx:
                kv = int(keys[k_idx])
                if kv not in seen:
                    seen.add(kv)
                    imp_a_parts.append(int(indices[lo[k_idx]]))
                    imp_b_parts.append(int(indices[hi[k_idx]]))
                    collected += 1
                    if collected >= n_imp_per_split:
                        break

        out[split_name] = {
            "subjs": np.array(subjs, dtype=object),
            "gen_a": np.array(gen_a, dtype=np.int32),
            "gen_b": np.array(gen_b, dtype=np.int32),
            "imp_a": np.array(imp_a_parts, dtype=np.int32),
            "imp_b": np.array(imp_b_parts, dtype=np.int32),
        }
    return out


def _pair_cosines(embs: np.ndarray, idx_a: np.ndarray, idx_b: np.ndarray, chunk: int = 200_000) -> np.ndarray:
    sims = np.empty(len(idx_a), dtype=np.float32)
    for start in range(0, len(idx_a), chunk):
        end = min(start + chunk, len(idx_a))
        sims[start:end] = np.sum(embs[idx_a[start:end]] * embs[idx_b[start:end]], axis=1)
    return sims


def calibrate_tau_clopper_pearson(imp_sims_cal: np.ndarray, target_far: float = TARGET_FAR) -> tuple[float, int, float]:
    """Pick minimum tau such that 95% Clopper-Pearson upper bound on cal FAR <= target_far."""
    n = len(imp_sims_cal)
    # Find max k such that clopper_pearson_upper(k, n) <= target_far
    k_max = -1
    for k in range(0, 50):
        if clopper_pearson_upper(k, n, alpha=0.05) <= target_far:
            k_max = k
        else:
            break
    if k_max < 0:
        # N too small for target_far at 95% CP; fallback to max imposter + epsilon
        tau = float(np.max(imp_sims_cal)) + 1e-4
        return tau, 0, clopper_pearson_upper(0, n, alpha=0.05)

    # Sort descending: k_max-th largest imposter (0-indexed) gives k_max false accepts strictly above,
    # so threshold strictly above sorted_desc[k_max] yields <= k_max false accepts.
    desc = np.sort(imp_sims_cal)[::-1]
    tau = float(desc[k_max]) + 1e-5
    k_obs = int(np.sum(imp_sims_cal >= tau))
    cp95 = clopper_pearson_upper(k_obs, n, alpha=0.05)
    return tau, k_obs, cp95


def eval_multi_template_k5(
    embs: np.ndarray,
    subject_ids: np.ndarray,
    cal_subjs: list[str],
    test_subjs: list[str],
    n_imp_per_split: int = 500_000,
    unified_tau: float = UNIFIED_CENTROID_TAU,
    seed: int = 123,
) -> dict[str, Any]:
    """Simulate K=5 multi-capture enrollment: centroid vs Sidak max-of-K (without replacement)."""
    rng = np.random.default_rng(seed)
    subj_to_idx: dict[str, list[int]] = defaultdict(list)
    for i, s in enumerate(subject_ids):
        subj_to_idx[str(s)].append(i)

    def build_split(subjs: list[str]) -> tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray, int, int]:
        enroll_mats = []  # (N_enrolled, 5, D)
        centroids = []    # (N_enrolled, D)
        gen_probes = []   # list of (enrolled_idx, probe_emb_idx)
        enrolled_subj_map = []
        for s in subjs:
            idxs = subj_to_idx[s]
            if len(idxs) < 6:
                continue
            perm = rng.permutation(idxs)
            enr = perm[:5]
            probes = perm[5:]
            e_vecs = embs[enr]
            cent = l2_normalize(np.mean(e_vecs, axis=0, keepdims=True))[0]
            e_idx = len(centroids)
            enroll_mats.append(e_vecs)
            centroids.append(cent)
            enrolled_subj_map.append(s)
            for p in probes:
                gen_probes.append((e_idx, int(p)))

        if len(centroids) < 2:
            empty_f = np.empty(0, dtype=np.float32)
            return empty_f, empty_f, empty_f, empty_f, empty_f, 0, 0

        enroll_arr = np.stack(enroll_mats, axis=0)  # (E, 5, D)
        cent_arr = np.stack(centroids, axis=0)      # (E, D)

        # Genuine scores
        g_e = np.array([x[0] for x in gen_probes], dtype=np.int32)
        g_p = np.array([x[1] for x in gen_probes], dtype=np.int32)
        gen_cent_sims = np.sum(cent_arr[g_e] * embs[g_p], axis=1)
        gen_maxk_sims = np.max(np.sum(enroll_arr[g_e] * embs[g_p][:, None, :], axis=2), axis=1)

        # Imposter probes: sample unique (enrolled_subject, probe_idx) pairs WITHOUT replacement
        other_pool = [(s, idx) for s in subjs for idx in subj_to_idx[s]]
        pool_subjs = np.array([x[0] for x in other_pool], dtype=object)
        pool_idxs = np.array([x[1] for x in other_pool], dtype=np.int32)
        enrolled_subj_arr = np.array(enrolled_subj_map, dtype=object)

        p_len = len(pool_idxs)
        max_unique = sum(p_len - len(subj_to_idx[s]) for s in enrolled_subj_map)
        target_n = min(n_imp_per_split, max_unique)

        seen: set[int] = set()
        ei_parts: list[int] = []
        pi_parts: list[int] = []
        collected = 0
        while collected < target_n:
            need = int((target_n - collected) * 1.15) + 1024
            ei = rng.integers(0, len(cent_arr), size=need, dtype=np.int32)
            pi = rng.integers(0, p_len, size=need, dtype=np.int32)
            mask = enrolled_subj_arr[ei] != pool_subjs[pi]
            ei, pi = ei[mask], pi[mask]
            keys = ei.astype(np.int64) * p_len + pi.astype(np.int64)
            _, uniq_idx = np.unique(keys, return_index=True)
            for k_idx in uniq_idx:
                kv = int(keys[k_idx])
                if kv not in seen:
                    seen.add(kv)
                    ei_parts.append(int(ei[k_idx]))
                    pi_parts.append(int(pool_idxs[pi[k_idx]]))
                    collected += 1
                    if collected >= target_n:
                        break

        ei_arr = np.array(ei_parts, dtype=np.int32)
        pi_arr = np.array(pi_parts, dtype=np.int32)
        imp_cent = np.empty(target_n, dtype=np.float32)
        imp_maxk = np.empty(target_n, dtype=np.float32)
        imp_all_k = np.empty((target_n, 5), dtype=np.float32)
        for st in range(0, target_n, 100_000):
            en = min(st + 100_000, target_n)
            imp_cent[st:en] = np.sum(cent_arr[ei_arr[st:en]] * embs[pi_arr[st:en]], axis=1)
            k_sims = np.sum(enroll_arr[ei_arr[st:en]] * embs[pi_arr[st:en]][:, None, :], axis=2)
            imp_all_k[st:en] = k_sims
            imp_maxk[st:en] = np.max(k_sims, axis=1)

        return gen_cent_sims, gen_maxk_sims, imp_cent, imp_maxk, imp_all_k.ravel(), len(centroids), max_unique

    g_c_cal, g_m_cal, i_c_cal, i_m_cal, i_all_cal, n_enr_cal, maxu_cal = build_split(cal_subjs)
    g_c_te, g_m_te, i_c_te, i_m_te, _, n_enr_te, maxu_te = build_split(test_subjs)
    if len(i_c_cal) == 0 or len(i_c_te) == 0:
        return {"available": False}

    # 1. Centroid calibrated on cal split to FAR <= 2e-5
    tau_cent, _, _ = calibrate_tau_clopper_pearson(i_c_cal, TARGET_FAR)
    k_c_te = int(np.sum(i_c_te >= tau_cent))
    far_c_te = k_c_te / len(i_c_te)
    cp95_c_te = clopper_pearson_upper(k_c_te, len(i_c_te), alpha=0.05)
    frr_c_te = float(np.mean(g_c_te < tau_cent)) if len(g_c_te) > 0 else None

    # 2. Unified centroid evaluation at locked production threshold (e.g. tau = 0.42)
    k_u_cal = int(np.sum(i_c_cal >= unified_tau))
    cp95_u_cal = clopper_pearson_upper(k_u_cal, len(i_c_cal), alpha=0.05)
    k_u_te = int(np.sum(i_c_te >= unified_tau))
    far_u_te = k_u_te / len(i_c_te)
    cp95_u_te = clopper_pearson_upper(k_u_te, len(i_c_te), alpha=0.05)
    frr_u_te = float(np.mean(g_c_te < unified_tau)) if len(g_c_te) > 0 else None

    # 3. Sidak-adjusted max-of-K: calibrate per-template threshold at FAR_1 <= 1 - (1 - TARGET_FAR)^(1/5) (~4.0e-6)
    sidak_far_1 = 1.0 - (1.0 - TARGET_FAR) ** (1.0 / 5.0)
    tau_maxk_sidak, _, _ = calibrate_tau_clopper_pearson(i_all_cal, sidak_far_1)
    k_m_te = int(np.sum(i_m_te >= tau_maxk_sidak))
    far_m_te = k_m_te / len(i_m_te)
    cp95_m_te = clopper_pearson_upper(k_m_te, len(i_m_te), alpha=0.05)
    frr_m_te = float(np.mean(g_m_te < tau_maxk_sidak)) if len(g_m_te) > 0 else None

    return {
        "available": True,
        "enrolled_subjects_cal": int(n_enr_cal),
        "enrolled_subjects_test": int(n_enr_te),
        "max_unique_imp_cal": int(maxu_cal),
        "max_unique_imp_test": int(maxu_te),
        "n_imp_cal": int(len(i_c_cal)),
        "n_imp_test": int(len(i_c_te)),
        "n_gen_test": int(len(g_c_te)),
        "sidak_per_template_far_target": sidak_far_1,
        "centroid": {
            "tau": round(tau_cent, 5),
            "heldout_far": far_c_te,
            "heldout_far_cp95_upper": cp95_c_te,
            "heldout_fa_count": k_c_te,
            "heldout_frr": round(frr_c_te, 5) if frr_c_te is not None else None,
        },
        "centroid_unified": {
            "tau": unified_tau,
            "cal_fa_count": k_u_cal,
            "cal_far_cp95_upper": cp95_u_cal,
            "heldout_far": far_u_te,
            "heldout_far_cp95_upper": cp95_u_te,
            "heldout_fa_count": k_u_te,
            "heldout_frr": round(frr_u_te, 5) if frr_u_te is not None else None,
        },
        "max_k_sidak": {
            "tau": round(tau_maxk_sidak, 5),
            "heldout_far": far_m_te,
            "heldout_far_cp95_upper": cp95_m_te,
            "heldout_fa_count": k_m_te,
            "heldout_frr": round(frr_m_te, 5) if frr_m_te is not None else None,
        },
    }


def evaluate_large_scale_identity(
    detector: FaceDetectorSCRFD,
    runners: dict[str, OrtModelRunner],
    n_imp_per_split: int = 500_000,
) -> dict[str, Any]:
    print("=== Stage 2: Large-Scale Subject-Disjoint Identity Calibration ===")
    datasets_out: dict[str, Any] = {}
    for ds_name in ["lfw", "agedb", "cfp"]:
        print(f"\n--- Dataset: {ds_name.upper()} ---")
        emb_data = extract_or_load_dataset_embeddings(ds_name, detector, runners, RECOGNIZER_SPECS)
        splits = _build_split_pairs(
            emb_data["subject_ids"],
            emb_data["poses"],
            emb_data["ages"],
            ds_name,
            n_imp_per_split=n_imp_per_split,
            seed=42,
        )
        cal, test = splits["cal"], splits["test"]
        print(
            f"  Splits: cal(subjs={len(cal['subjs'])}, gen={len(cal['gen_a'])}, imp={len(cal['imp_a'])}), "
            f"test(subjs={len(test['subjs'])}, gen={len(test['gen_a'])}, imp={len(test['imp_a'])})"
        )

        ds_res: dict[str, Any] = {
            "cal_subjects": int(len(cal["subjs"])),
            "test_subjects": int(len(test["subjs"])),
            "cal_genuine_pairs": int(len(cal["gen_a"])),
            "test_genuine_pairs": int(len(test["gen_a"])),
            "cal_imposter_pairs": int(len(cal["imp_a"])),
            "test_imposter_pairs": int(len(test["imp_a"])),
            "models": {},
        }

        for spec in RECOGNIZER_SPECS:
            mname = spec["name"]
            embs = emb_data["embeddings"][mname]
            gen_cal = _pair_cosines(embs, cal["gen_a"], cal["gen_b"])
            imp_cal = _pair_cosines(embs, cal["imp_a"], cal["imp_b"])
            gen_test = _pair_cosines(embs, test["gen_a"], test["gen_b"])
            imp_test = _pair_cosines(embs, test["imp_a"], test["imp_b"])

            # Single-template calibration at FAR <= 2e-5 (CP95 upper <= 2e-5)
            tau_1, k_cal, cp95_cal = calibrate_tau_clopper_pearson(imp_cal, TARGET_FAR)
            k_test = int(np.sum(imp_test >= tau_1))
            far_test = k_test / len(imp_test)
            cp95_test = clopper_pearson_upper(k_test, len(imp_test), alpha=0.05)
            frr_test = float(np.mean(gen_test < tau_1))

            # TAR @ FAR = {1e-3, 1e-4, 2e-5}
            tar_at_far: dict[str, float] = {}
            sorted_imp_test = np.sort(imp_test)[::-1]
            for f_target, label in [(1e-3, "1e-3"), (1e-4, "1e-4"), (2e-5, "2e-5")]:
                idx = max(0, int(np.floor(f_target * len(sorted_imp_test))) - 1)
                th = float(sorted_imp_test[idx]) + 1e-6
                tar_at_far[label] = round(float(np.mean(gen_test >= th)), 5)

            # K=5 multi-template enrollment evaluation (and check naive max-of-K inflation at tau_1!)
            k5_res = eval_multi_template_k5(
                embs,
                emb_data["subject_ids"],
                list(cal["subjs"]),
                list(test["subjs"]),
                n_imp_per_split=n_imp_per_split,
                unified_tau=UNIFIED_CENTROID_TAU,
                seed=123,
            )
            # Also report Glance 0.36 threshold FAR/FRR for w600k_mbf baseline comparison
            baseline_036 = None
            if mname == "w600k_mbf":
                k036 = int(np.sum(imp_test >= 0.36))
                baseline_036 = {
                    "threshold": 0.36,
                    "heldout_far": k036 / len(imp_test),
                    "heldout_fa_count": k036,
                    "heldout_frr": round(float(np.mean(gen_test < 0.36)), 5),
                }

            ds_res["models"][mname] = {
                "single_template": {
                    "calibrated_tau": round(tau_1, 5),
                    "cal_fa_count": k_cal,
                    "cal_far_cp95_upper": cp95_cal,
                    "heldout_fa_count": k_test,
                    "heldout_far": far_test,
                    "heldout_far_cp95_upper": cp95_test,
                    "heldout_frr": round(frr_test, 5),
                    "tar_at_far": tar_at_far,
                },
                "k5_enrollment": k5_res,
                "glance_036_reference": baseline_036,
            }
            cent_info = k5_res.get("centroid", {})
            print(
                f"  {mname:24s} | tau_1={tau_1:.4f} heldout_FAR={far_test:.2e} (CP95<={cp95_test:.2e}) "
                f"FRR={frr_test*100:.2f}% | TAR@2e-5={tar_at_far['2e-5']*100:.2f}% | "
                f"K5_cent_tau={cent_info.get('tau')} K5_FRR={cent_info.get('heldout_frr')}"
            )
        datasets_out[ds_name] = ds_res
    return datasets_out


def benchmark_latencies(runners: dict[str, OrtModelRunner]) -> dict[str, Any]:
    print("\n=== Stage 3: Per-Frame Inference Latency Benchmark ===")
    core = ov.Core()
    ov_devices = list(core.available_devices)
    print(f"  OpenVINO available devices: {ov_devices}")

    dummy_det = np.random.randint(0, 255, (1, 3, 640, 640), dtype=np.uint8).astype(np.float32)
    dummy_rec = np.random.randn(1, 3, 112, 112).astype(np.float32)

    lat: dict[str, Any] = {"openvino_devices": ov_devices, "detectors": {}, "recognizers": {}}

    for det_name, sz in [
        ("scrfd_2.5g_bnkps.onnx@640", (640, 640)),
        ("scrfd_2.5g_bnkps.onnx@480", (480, 480)),
        ("scrfd_2.5g_bnkps.onnx@320", (320, 320)),
        ("scrfd_10g_bnkps.onnx@640", (640, 640)),
    ]:
        fname = det_name.split("@")[0]
        p = MODELS_DIR / fname
        d_inp = np.random.randint(0, 255, (1, 3, sz[0], sz[1]), dtype=np.uint8).astype(np.float32)
        ort_det = OrtModelRunner(p, intra_threads=0)
        det_res = {"ort_cpu": benchmark_latency_ms(ort_det.run, d_inp, warmup=10, iters=50)}
        for dev in ov_devices:
            ov_det = OpenVinoModelRunner(p, device=dev, static_shape=(1, 3, sz[0], sz[1]))
            det_res[f"ov_{dev.lower()}"] = benchmark_latency_ms(ov_det.run, d_inp, warmup=10, iters=50)
        lat["detectors"][det_name] = det_res
        print(f"  Detector {det_name}: ORT CPU p50={det_res['ort_cpu']['p50_ms']:.2f}ms | OV CPU p50={det_res['ov_cpu']['p50_ms']:.2f}ms")

    for spec in RECOGNIZER_SPECS + EXTRA_LATENCY_RECOGNIZERS:
        mname = spec["name"]
        p = MODELS_DIR / spec["file"]
        ort_r = runners.get(mname) or OrtModelRunner(p, intra_threads=0)
        rec_res = {"ort_cpu": benchmark_latency_ms(ort_r.run, dummy_rec, warmup=15, iters=80)}
        for dev in ov_devices:
            ov_r = OpenVinoModelRunner(p, device=dev, static_shape=(1, 3, 112, 112))
            rec_res[f"ov_{dev.lower()}"] = benchmark_latency_ms(ov_r.run, dummy_rec, warmup=15, iters=80)
        lat["recognizers"][mname] = rec_res
        print(
            f"  Recognizer {mname:24s}: ORT CPU p50={rec_res['ort_cpu']['p50_ms']:.2f}ms p95={rec_res['ort_cpu']['p95_ms']:.2f}ms | "
            f"OV CPU p50={rec_res['ov_cpu']['p50_ms']:.2f}ms p95={rec_res['ov_cpu']['p95_ms']:.2f}ms",
            flush=True,
        )
    return lat


def compute_unified_summary(datasets_out: dict[str, Any], unified_tau: float = UNIFIED_CENTROID_TAU) -> dict[str, Any]:
    """Summarize K=5 centroid evaluation at the unified cosine threshold across all datasets."""
    ds_map = {"lfw": "lfw", "agedb": "agedb30", "cfp": "cfp_fp"}
    summary: dict[str, Any] = {"cosine_threshold": unified_tau, "models": {}}
    for spec in RECOGNIZER_SPECS:
        m = spec["name"]
        by_ds: dict[str, Any] = {}
        cp95s = []
        frrs = []
        for ds_key, out_key in ds_map.items():
            k5 = datasets_out[ds_key]["models"][m]["k5_enrollment"]
            cu = k5["centroid_unified"]
            by_ds[out_key] = {
                "n_imp_test": k5["n_imp_test"],
                "n_gen_test": k5["n_gen_test"],
                "heldout_fa_count": cu["heldout_fa_count"],
                "heldout_far": cu["heldout_far"],
                "heldout_far_cp95_upper": cu["heldout_far_cp95_upper"],
                "heldout_frr": cu["heldout_frr"],
            }
            cp95s.append(cu["heldout_far_cp95_upper"])
            if cu["heldout_frr"] is not None:
                frrs.append(cu["heldout_frr"])
        summary["models"][m] = {
            "max_far_cp95_upper": max(cp95s) if cp95s else None,
            "mean_frr": round(float(np.mean(frrs)), 5) if frrs else None,
            "passes_cp95_target": bool(cp95s and max(cp95s) <= TARGET_FAR),
            "by_dataset": by_ds,
        }
    return summary


def write_markdown_report(results: dict[str, Any], out_md: Path) -> None:
    lines = [
        "# Identity Verification & `FAR <= 1/50,000` Calibration Report",
        "",
        "## 1. Preprocessing & 10-Fold Literature Sanity Check",
        "",
        "| Model | Verified Channel | Norm | AgeDB-1k (RGB/BGR) | CFP-1k (RGB/BGR) | LFW 10-Fold | AgeDB-30 10-Fold | CFP-FP 10-Fold |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for spec in RECOGNIZER_SPECS:
        m = spec["name"]
        s = results["sanity_10fold"][m]
        lines.append(
            f"| `{m}` | {s['verified_channel_order']} | `{spec['norm']}` | "
            f"{s['agedb_probe_rgb_acc']*100:.2f}% / {s['agedb_probe_bgr_acc']*100:.2f}% | "
            f"{s['cfp_probe_rgb_acc']*100:.2f}% / {s['cfp_probe_bgr_acc']*100:.2f}% | "
            f"{s['lfw_10fold_acc']*100:.2f}% | {s['agedb30_10fold_acc']*100:.2f}% | {s['cfp_fp_10fold_acc']*100:.2f}% |"
        )

    lines += [
        "",
        "## 2. Subject-Disjoint Large-Scale `FAR <= 2.0e-5` (1/50,000) Evaluation",
        "",
        "Calibration split (`N_imp = 500,000`) selects minimum `tau` with 95% Clopper-Pearson upper bound `<= 2.0e-5`; evaluated on strictly subject-disjoint Held-Out Test split (`N_imp = 500,000`).",
        "",
    ]
    for ds_name, ds in results["datasets"].items():
        lines += [
            f"### Dataset: `{ds_name.upper()}` (Test subjects: {ds['test_subjects']}, Genuine: {ds['test_genuine_pairs']}, Imposter: {ds['test_imposter_pairs']})",
            "",
            "| Model | Single `tau` | Held-Out FAR (CP95 upper) | Held-Out FRR | TAR@2e-5 | K=5 Centroid `tau` | K=5 Centroid FAR (CP95) | K=5 Centroid FRR | K=5 Sidak `tau` | K=5 Sidak FAR (CP95) | K=5 Sidak FRR |",
            "|---|---|---|---|---|---|---|---|---|---|---|",
        ]
        for spec in RECOGNIZER_SPECS:
            m = spec["name"]
            md = ds["models"][m]
            st = md["single_template"]
            k5 = md["k5_enrollment"]
            c5 = k5.get("centroid", {}) if k5.get("available") else {}
            m5 = k5.get("max_k_sidak", {}) if k5.get("available") else {}
            k5_tau = f"{c5['tau']:.4f}" if c5 else "N/A"
            k5_far = f"{c5['heldout_far']:.2e} ({c5['heldout_far_cp95_upper']:.2e})" if c5 else "N/A"
            k5_frr = f"{c5['heldout_frr']*100:.2f}%" if c5 and c5.get("heldout_frr") is not None else "N/A"
            m5_tau = f"{m5['tau']:.4f}" if m5 else "N/A"
            m5_far = f"{m5['heldout_far']:.2e} ({m5['heldout_far_cp95_upper']:.2e})" if m5 else "N/A"
            m5_frr = f"{m5['heldout_frr']*100:.2f}%" if m5 and m5.get("heldout_frr") is not None else "N/A"
            lines.append(
                f"| `{m}` | {st['calibrated_tau']:.4f} | {st['heldout_far']:.2e} ({st['heldout_far_cp95_upper']:.2e}) | "
                f"{st['heldout_frr']*100:.2f}% | {st['tar_at_far']['2e-5']*100:.2f}% | "
                f"{k5_tau} | {k5_far} | {k5_frr} | {m5_tau} | {m5_far} | {m5_frr} |"
            )
        lines.append("")

    ue = results.get("unified_centroid_evaluation", {})
    if ue:
        utau = ue["cosine_threshold"]
        lines += [
            f"### Unified K=5 Centroid Evaluation (`cosine_threshold = {utau}`)",
            "",
            "| Model | Max CP95 Upper | Mean FRR | Passes `<= 2.0e-5` | LFW FAR (CP95) / FRR | AgeDB-30 FAR (CP95) / FRR | CFP-FP FAR (CP95) / FRR |",
            "|---|---|---|---|---|---|---|",
        ]
        for spec in RECOGNIZER_SPECS:
            m = spec["name"]
            um = ue["models"][m]
            b = um["by_dataset"]
            def _fmt(d: dict[str, Any]) -> str:
                return f"{d['heldout_far']:.2e} ({d['heldout_far_cp95_upper']:.2e}) / {d['heldout_frr']*100:.2f}%"
            lines.append(
                f"| `{m}` | {um['max_far_cp95_upper']:.2e} | {um['mean_frr']*100:.2f}% | "
                f"{'YES' if um['passes_cp95_target'] else 'NO'} | "
                f"{_fmt(b['lfw'])} | {_fmt(b['agedb30'])} | {_fmt(b['cfp_fp'])} |"
            )
        lines.append("")

    lines += [
        "## 3. Inference Latency (`Intel Core Ultra X7 358H`)",
        "",
        f"OpenVINO exposed devices on host: `{results['latency']['openvino_devices']}` (iGPU/NPU system Level Zero & OpenCL ICDs absent).",
        "",
        "| Component / Model | ORT CPU p50 (ms) | ORT CPU p95 (ms) | OpenVINO CPU p50 (ms) | OpenVINO CPU p95 (ms) |",
        "|---|---|---|---|---|",
    ]
    for det_name, dr in results["latency"]["detectors"].items():
        lines.append(
            f"| Detector `{det_name}` | {dr['ort_cpu']['p50_ms']:.2f} | {dr['ort_cpu']['p95_ms']:.2f} | "
            f"{dr['ov_cpu']['p50_ms']:.2f} | {dr['ov_cpu']['p95_ms']:.2f} |"
        )
    for spec in RECOGNIZER_SPECS + EXTRA_LATENCY_RECOGNIZERS:
        m = spec["name"]
        rr = results["latency"]["recognizers"][m]
        lines.append(
            f"| Recognizer `{m}` | {rr['ort_cpu']['p50_ms']:.2f} | {rr['ort_cpu']['p95_ms']:.2f} | "
            f"{rr['ov_cpu']['p50_ms']:.2f} | {rr['ov_cpu']['p95_ms']:.2f} |"
        )

    out_md.write_text("\n".join(lines) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--n-imp", type=int, default=500_000)
    args = parser.parse_args()

    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    detector = FaceDetectorSCRFD(MODELS_DIR / "scrfd_2.5g_bnkps.onnx", det_thresh=0.45, input_size=(640, 640))
    runners = {spec["name"]: OrtModelRunner(MODELS_DIR / spec["file"], intra_threads=0) for spec in RECOGNIZER_SPECS}

    sanity = verify_preprocessing_sanity()
    datasets_out = evaluate_large_scale_identity(detector, runners, n_imp_per_split=args.n_imp)
    unified_eval = compute_unified_summary(datasets_out, UNIFIED_CENTROID_TAU)
    latency = benchmark_latencies(runners)

    payload = {
        "target_far": TARGET_FAR,
        "detector": "scrfd_2.5g_bnkps.onnx",
        "sanity_10fold": sanity,
        "datasets": datasets_out,
        "unified_centroid_evaluation": unified_eval,
        "latency": latency,
    }
    out_json = RESULTS_DIR / "identity_results.json"
    out_md = RESULTS_DIR / "identity_results.md"
    out_json.write_text(json.dumps(payload, indent=2))
    write_markdown_report(payload, out_md)
    print(f"\nSaved:\n  {out_json}\n  {out_md}")


if __name__ == "__main__":
    main()
