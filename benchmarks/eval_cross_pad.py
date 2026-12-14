"""Zero-leakage, low-RAM streaming 3-way PAD evaluation across 4 datasets.

Compares at locked val_m thresholds (ZERO test/cross threshold tuning):
  A. Release v0.1.2 / v0.1.3 baseline:
     0.25*MiniFASNetV2 + 0.25*MiniFASNetV1SE + 0.35*ViT-Base + 0.15*MobileViTv2 @ 3.50
  B. Feature branch feat/class3-pad-tpm2:
     0.06*MiniFASNetV2 + 0.08*MiniFASNetV1SE + 0.08*ViT-Base + 0.78*Molkaatb-old-INT8 @ 1.52
  C. New GPU-fine-tuned INT8 candidates (standalone + lightweight val_m-only fusions):
     - molkaatb_ft_int8 (84 MB)
     - dinov2_small_ft_int8 (25 MB)
     - convnext_tiny_ft_int8 (33 MB)

Datasets:
  1. celeba_spoof test_m (unseen subjects, N=1,139)
  2. lcc_fasd test_m (unseen subjects, N=3,766)
  3. CASIA-FASD test color (100% unseen cross-dataset, N=2,408)
  4. NUAA test (100% unseen cross-dataset, deterministic stride across all test clips)

Memory discipline:
  Streams in chunks of 128 images (~150 MB peak chunk buffers) and caches each dataset
  independently on disk, so peak process RSS stays well under ~2 GB.
"""

from __future__ import annotations

import argparse
import gc
import importlib.util
import json
import re
import sys
import tarfile
import types
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any, Iterator

import cv2
import numpy as np
from sklearn.metrics import roc_auc_score
from tqdm import tqdm

BENCH_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(BENCH_DIR))
_bench_venv_sp = BENCH_DIR / ".venv/lib/python3.12/site-packages"
if _bench_venv_sp.is_dir() and str(_bench_venv_sp) not in sys.path:
    sys.path.append(str(_bench_venv_sp))

try:
    import torch  # noqa: F401  # preload CUDA libs for onnxruntime-gpu
except Exception:
    pass
import onnxruntime as ort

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
    RESULTS_DIR,
    FaceDetectorSCRFD,
    OrtModelRunner,
    benchmark_latency_ms,
    silent_face_crop,
    softmax_np,
)


def to_logit(p: np.ndarray) -> np.ndarray:
    p_clip = np.clip(p, 1e-6, 1.0 - 1e-6)
    return np.log(p_clip / (1.0 - p_clip)).astype(np.float32)


def preprocess_minifasnet(image_bgr: np.ndarray, bbox_xywh: list[float], scale: float) -> np.ndarray:
    patch = silent_face_crop(image_bgr, bbox_xywh, scale=scale, out_size=80)
    return np.ascontiguousarray(np.transpose(patch.astype(np.float32), (2, 0, 1)), dtype=np.float32)


def preprocess_vit(
    image_bgr: np.ndarray,
    bbox_xywh: list[float],
    size: int,
    scale: float,
    mean: tuple[float, float, float],
    std: tuple[float, float, float],
) -> np.ndarray:
    patch = silent_face_crop(image_bgr, bbox_xywh, scale=scale, out_size=size)
    patch = cv2.cvtColor(patch, cv2.COLOR_BGR2RGB)
    arr = patch.astype(np.float32) / 255.0
    m = np.array(mean, dtype=np.float32).reshape(1, 1, 3)
    s = np.array(std, dtype=np.float32).reshape(1, 1, 3)
    arr = (arr - m) / s
    return np.ascontiguousarray(np.transpose(arr, (2, 0, 1)), dtype=np.float32)


def detect_bbox(detector: FaceDetectorSCRFD, img_bgr: np.ndarray) -> tuple[list[float], bool]:
    h, w = img_bgr.shape[:2]
    det = detector.detect_primary(img_bgr)
    if det is not None:
        b, _ = det
        x1, y1, x2, y2 = [float(v) for v in b[:4]]
        return [max(0.0, x1), max(0.0, y1), max(4.0, x2 - x1), max(4.0, y2 - y1)], True
    return [w * 0.2, h * 0.15, w * 0.6, h * 0.65], False


def iso_metrics(scores: np.ndarray, labels: np.ndarray, species: np.ndarray, threshold: float) -> dict[str, Any]:
    pred_live = scores >= threshold
    live_mask = labels == 1
    bpcer = float(np.mean(~pred_live[live_mask])) if np.any(live_mask) else 0.0
    apcer_by_species: dict[str, float] = {}
    for sp in sorted(set(str(s) for s in species[labels == 0])):
        sp_mask = (labels == 0) & (species == sp)
        if np.any(sp_mask):
            apcer_by_species[sp] = round(float(np.mean(pred_live[sp_mask])), 5)
    apcer_max = max(apcer_by_species.values()) if apcer_by_species else 0.0
    acer = 0.5 * (apcer_max + bpcer)
    auc = float(roc_auc_score(labels, scores)) if len(np.unique(labels)) == 2 else 0.5

    qs = np.unique(np.quantile(scores, np.linspace(0.005, 0.995, 400)))
    bpcer_at_5ap = 1.0
    for th in qs:
        pl = scores >= th
        aps = [float(np.mean(pl[(labels == 0) & (species == sp)])) for sp in apcer_by_species]
        if max(aps) <= 0.05:
            bp = float(np.mean(~pl[live_mask]))
            if bp < bpcer_at_5ap:
                bpcer_at_5ap = bp

    return {
        "threshold": round(float(threshold), 5),
        "apcer_by_species": apcer_by_species,
        "apcer_max": round(apcer_max, 5),
        "bpcer": round(bpcer, 5),
        "acer": round(acer, 5),
        "auc": round(auc, 5),
        "bpcer_at_5pct_apcer": round(bpcer_at_5ap, 5),
    }


def calibrate_joint_val_threshold(
    val_cs_s: np.ndarray,
    val_cs_l: np.ndarray,
    val_cs_sp: np.ndarray,
    val_lc_s: np.ndarray,
    val_lc_l: np.ndarray,
    val_lc_sp: np.ndarray,
    target_max_apcer: float = 0.060,
) -> float:
    both = np.concatenate([val_cs_s, val_lc_s])
    lo, hi = float(np.percentile(both, 0.5)), float(np.percentile(both, 99.5))
    ths = np.unique(np.concatenate([np.linspace(lo, hi, 600), np.quantile(both, np.linspace(0.01, 0.99, 250))]))
    best_th = float(np.median(both))
    best_obj = 99.0
    found = False
    for th in ths:
        m_cs = iso_metrics(val_cs_s, val_cs_l, val_cs_sp, float(th))
        m_lc = iso_metrics(val_lc_s, val_lc_l, val_lc_sp, float(th))
        worst_ap = max(m_cs["apcer_max"], m_lc["apcer_max"])
        if worst_ap <= target_max_apcer:
            found = True
            obj = 0.6 * max(m_cs["bpcer"], m_lc["bpcer"]) + 0.4 * 0.5 * (m_cs["bpcer"] + m_lc["bpcer"])
            if obj < best_obj:
                best_obj = obj
                best_th = float(th)
    if found:
        return best_th
    best_obj = 99.0
    for th in ths:
        m_cs = iso_metrics(val_cs_s, val_cs_l, val_cs_sp, float(th))
        m_lc = iso_metrics(val_lc_s, val_lc_l, val_lc_sp, float(th))
        worst_ap = max(m_cs["apcer_max"], m_lc["apcer_max"])
        worst_bp = max(m_cs["bpcer"], m_lc["bpcer"])
        obj = worst_bp + max(0.0, worst_ap - target_max_apcer) * 10.0
        if obj < best_obj:
            best_obj = obj
            best_th = float(th)
    return best_th


def make_session(onnx_path: Path, use_cuda: bool) -> tuple[ort.InferenceSession, str]:
    so = ort.SessionOptions()
    so.log_severity_level = 3
    if use_cuda and "CUDAExecutionProvider" in ort.get_available_providers():
        sess = ort.InferenceSession(str(onnx_path), sess_options=so, providers=["CUDAExecutionProvider", "CPUExecutionProvider"])
    else:
        so.intra_op_num_threads = 6
        so.inter_op_num_threads = 1
        so.add_session_config_entry("session.intra_op.allow_spinning", "0")
        sess = ort.InferenceSession(str(onnx_path), sess_options=so, providers=["CPUExecutionProvider"])
    return sess, sess.get_inputs()[0].name


def run_chunk(sess: ort.InferenceSession, inp_name: str, blobs: np.ndarray, live_idx: int, bs: int = 32) -> np.ndarray:
    chunks = []
    for j in range(0, len(blobs), bs):
        out = sess.run(None, {inp_name: blobs[j : j + bs]})[0]
        chunks.append(out)
    logits = np.vstack(chunks)
    return softmax_np(logits, axis=1)[:, live_idx].astype(np.float32)


def score_stream(
    ds_name: str,
    total_n: int,
    image_iter: Iterator[tuple[np.ndarray, int, str]],
    detector: FaceDetectorSCRFD,
    sessions: dict[str, tuple[ort.InferenceSession, str, str, int]],
    chunk_size: int = 128,
) -> dict[str, Any]:
    """Stream images in small chunks (~150 MB peak RAM) across SCRFD + all models."""
    labels_all: list[int] = []
    species_all: list[str] = []
    score_lists: dict[str, list[np.ndarray]] = {mk: [] for mk in sessions}
    detected = 0

    buf_imgs: list[np.ndarray] = []

    def flush_chunk() -> None:
        nonlocal detected
        m = len(buf_imgs)
        if m == 0:
            return
        b_v2 = np.empty((m, 3, 80, 80), dtype=np.float32)
        b_v1 = np.empty((m, 3, 80, 80), dtype=np.float32)
        b_mvit = np.empty((m, 3, 256, 256), dtype=np.float32)
        b_vit = np.empty((m, 3, 224, 224), dtype=np.float32)
        for i, img in enumerate(buf_imgs):
            bbox, ok = detect_bbox(detector, img)
            if ok:
                detected += 1
            b_v2[i] = preprocess_minifasnet(img, bbox, scale=2.7)
            b_v1[i] = preprocess_minifasnet(img, bbox, scale=4.0)
            b_mvit[i] = preprocess_vit(img, bbox, size=256, scale=1.2, mean=(0.485, 0.456, 0.406), std=(0.229, 0.224, 0.225))
            b_vit[i] = preprocess_vit(img, bbox, size=224, scale=1.2, mean=(0.5, 0.5, 0.5), std=(0.5, 0.5, 0.5))
        buf_imgs.clear()
        blob_map = {"v2": b_v2, "v1": b_v1, "mvit": b_mvit, "vit224": b_vit}
        for mk, (sess, inp_name, bkind, live_idx) in sessions.items():
            score_lists[mk].append(run_chunk(sess, inp_name, blob_map[bkind], live_idx, bs=32))
        del b_v2, b_v1, b_mvit, b_vit, blob_map

    for img, lbl, sp in tqdm(image_iter, total=total_n, desc=f"Eval {ds_name}"):
        buf_imgs.append(img)
        labels_all.append(lbl)
        species_all.append(sp)
        if len(buf_imgs) >= chunk_size:
            flush_chunk()
    flush_chunk()
    gc.collect()

    out: dict[str, Any] = {
        "labels": np.array(labels_all, dtype=np.int32),
        "species": np.array(species_all, dtype=object),
        "det_rate": np.array(detected / max(len(labels_all), 1)),
    }
    for mk, lst in score_lists.items():
        out[mk] = np.concatenate(lst)
    return out


def load_in_domain_meta() -> dict[str, dict[str, Any]]:
    out = {}
    for ds_name in ["celeba_spoof", "lcc_fasd"]:
        ds_dir = DATASETS_DIR / ds_name
        recs = [json.loads(l) for l in (ds_dir / "manifest.jsonl").read_text().splitlines() if l.strip()]
        for r in recs:
            r["abs_path"] = str(ds_dir / r["path"])
        splits = np.array([r["split"] for r in recs], dtype=object)
        labels = np.array([1 if r["label"] == "live" else 0 for r in recs], dtype=np.int32)
        species = np.array([r["species"] for r in recs], dtype=object)
        if ds_name == "celeba_spoof":
            te_idx = np.where(splits == "test")[0]
            subjs = sorted({recs[i]["subject_id"] for i in te_idx})
            rng = np.random.default_rng(42)
            perm = rng.permutation(len(subjs))
            val_subjs = {subjs[j] for j in perm[: int(0.4 * len(subjs))]}
            val_m = np.array([i in set(te_idx) and recs[i]["subject_id"] in val_subjs for i in range(len(recs))])
            test_m = np.array([i in set(te_idx) and recs[i]["subject_id"] not in val_subjs for i in range(len(recs))])
        else:
            val_m = splits == "val"
            test_m = splits == "test"
        out[ds_name] = {"records": recs, "labels": labels, "species": species, "val_m": val_m, "test_m": test_m}
    return out


def find_tarball(hf_cache: Path, filename: str) -> Path:
    matches = sorted(hf_cache.rglob(filename))
    if not matches:
        raise FileNotFoundError(f"Could not find {filename} under {hf_cache}")
    return matches[0]


def iter_in_domain(info: dict[str, Any], keep_idxs: np.ndarray) -> Iterator[tuple[np.ndarray, int, str]]:
    recs = info["records"]
    for idx in keep_idxs:
        r = recs[int(idx)]
        im = cv2.imread(r["abs_path"], cv2.IMREAD_COLOR)
        if im is None:
            im = np.zeros((256, 256, 3), dtype=np.uint8)
        yield im, int(info["labels"][idx]), str(info["species"][idx])


def iter_casia_test(casia_tar: Path) -> tuple[int, Iterator[tuple[np.ndarray, int, str]]]:
    with tarfile.open(casia_tar, "r:gz") as tf:
        names = sorted(
            m.name for m in tf.getmembers()
            if m.isfile() and "/test_img/" in m.name and "/color/" in m.name and m.name.endswith(".jpg")
        )

    def _gen() -> Iterator[tuple[np.ndarray, int, str]]:
        with tarfile.open(casia_tar, "r:gz") as tf:
            by_name = {m.name: m for m in tf.getmembers() if m.isfile()}
            for name in names:
                base = name.split("/")[-1]
                mm = re.match(r"^\d+_([^.]+)\.avi_\d+_(real|fake)\.jpg$", base)
                if not mm:
                    continue
                vid, rf = mm.group(1), mm.group(2)
                if rf == "real":
                    label, sp = 1, "live"
                elif vid in ("3", "4", "HR_2"):
                    label, sp = 0, "warped_print"
                elif vid in ("5", "6", "HR_3"):
                    label, sp = 0, "cut_print"
                elif vid in ("7", "8", "HR_4"):
                    label, sp = 0, "video_replay"
                else:
                    label, sp = 0, "spoof"
                raw = tf.extractfile(by_name[name]).read()
                img = cv2.imdecode(np.frombuffer(raw, np.uint8), cv2.IMREAD_COLOR)
                if img is not None:
                    yield img, label, sp

    return len(names), _gen()


def iter_nuaa_test(nuaa_tar: Path, stride: int = 3) -> tuple[int, Iterator[tuple[np.ndarray, int, str]]]:
    with tarfile.open(nuaa_tar, "r:gz") as tf:
        by_name = {m.name: m for m in tf.getmembers() if m.isfile()}

        def read_list(txt_key: str) -> list[str]:
            raw = tf.extractfile(by_name[txt_key]).read().decode("utf-8", errors="ignore")
            out = []
            for line in raw.splitlines():
                line = line.strip()
                idx = line.find("raw/")
                if idx >= 0:
                    rel = "./" + line[idx:]
                    if rel in by_name:
                        out.append(rel)
            return out

        clients = read_list("./raw/client_test_raw.txt")[::stride]
        imposters = read_list("./raw/imposter_test_raw.txt")[::stride]
    plan = [(r, 1, "live") for r in clients] + [(r, 0, "print") for r in imposters]

    def _gen() -> Iterator[tuple[np.ndarray, int, str]]:
        with tarfile.open(nuaa_tar, "r:gz") as tf:
            by_name = {m.name: m for m in tf.getmembers() if m.isfile()}
            for rel, label, sp in plan:
                raw = tf.extractfile(by_name[rel]).read()
                img = cv2.imdecode(np.frombuffer(raw, np.uint8), cv2.IMREAD_COLOR)
                if img is not None:
                    yield img, label, sp

    return len(plan), _gen()


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--cand-dir", type=Path, default=RESULTS_DIR / "pad_candidates")
    ap.add_argument("--cache-dir", type=Path, default=Path("/tmp/miru_pad_train/eval_caches"))
    ap.add_argument("--hf-cross-cache", type=Path, default=Path("/tmp/hf_cross_cache"))
    ap.add_argument("--nuaa-stride", type=int, default=3)
    ap.add_argument("--chunk-size", type=int, default=128)
    ap.add_argument("--out-json", type=Path, default=RESULTS_DIR / "cross_eval_report.json")
    ap.add_argument("--refresh-cache", action="store_true")
    args = ap.parse_args()

    args.cache_dir.mkdir(parents=True, exist_ok=True)

    model_specs: dict[str, tuple[Path, str, int, bool]] = {
        "v2": (MODELS_DIR / "2.7_80x80_MiniFASNetV2.onnx", "v2", 1, True),
        "v1": (MODELS_DIR / "4_0_0_80x80_MiniFASNetV1SE.onnx", "v1", 1, True),
        "vit_base": (MODELS_DIR / "vit_liveness.onnx", "vit224", 0, True),
        "mobilevitv2": (MODELS_DIR / "mobilevitv2_liveness.onnx", "mvit", 0, True),
        "molkaatb_old": (MODELS_DIR / "molkaatb_liveness.onnx", "vit224", 0, False),
        "molkaatb_ft": (args.cand_dir / "molkaatb_ft_int8.onnx", "vit224", 0, False),
        "dinov2_small_ft": (args.cand_dir / "dinov2_small_liveness.onnx", "vit224", 0, False),
        "convnext_tiny_ft": (args.cand_dir / "convnext_tiny_liveness.onnx", "vit224", 0, False),
    }

    ds_caches: dict[str, dict[str, Any]] = {}
    needed = []
    for ds_key in ["celeba_spoof", "lcc_fasd", "casia_fasd", f"nuaa_s{args.nuaa_stride}"]:
        cp = args.cache_dir / f"{ds_key}.npz"
        if cp.exists() and not args.refresh_cache:
            print(f"[cache hit] {cp}", flush=True)
            ds_caches[ds_key] = dict(np.load(cp, allow_pickle=True))
        else:
            needed.append(ds_key)

    if needed:
        detector = FaceDetectorSCRFD(MODELS_DIR / "scrfd_2.5g_bnkps.onnx", det_thresh=0.5, input_size=(640, 640), num_threads=4)
        sessions: dict[str, tuple[ort.InferenceSession, str, str, int]] = {}
        for mk, (mpath, bkind, live_idx, use_cuda) in model_specs.items():
            if mpath.is_file():
                sess, inp = make_session(mpath, use_cuda=use_cuda)
                sessions[mk] = (sess, inp, bkind, live_idx)
                print(f"[loaded] {mk:18s} ({'CUDA' if use_cuda else 'CPU '}): {mpath.name}", flush=True)

        in_dom = load_in_domain_meta()
        for ds_name in ["celeba_spoof", "lcc_fasd"]:
            if ds_name in needed:
                info = in_dom[ds_name]
                keep = info["val_m"] | info["test_m"]
                keep_idxs = np.where(keep)[0]
                res = score_stream(ds_name, len(keep_idxs), iter_in_domain(info, keep_idxs), detector, sessions, args.chunk_size)
                res["is_val"] = info["val_m"][keep]
                res["is_test"] = info["test_m"][keep]
                cp = args.cache_dir / f"{ds_name}.npz"
                np.savez_compressed(cp, **res)
                ds_caches[ds_name] = res
                print(f"[saved] {cp}", flush=True)

        if "casia_fasd" in needed:
            casia_tar = find_tarball(args.hf_cross_cache, "casiafasd.tar.gz")
            n_c, gen_c = iter_casia_test(casia_tar)
            res = score_stream("casia_fasd", n_c, gen_c, detector, sessions, args.chunk_size)
            cp = args.cache_dir / "casia_fasd.npz"
            np.savez_compressed(cp, **res)
            ds_caches["casia_fasd"] = res
            print(f"[saved] {cp}", flush=True)

        nuaa_key = f"nuaa_s{args.nuaa_stride}"
        if nuaa_key in needed:
            nuaa_tar = find_tarball(args.hf_cross_cache, "nuaaaa.tar.gz")
            n_n, gen_n = iter_nuaa_test(nuaa_tar, stride=args.nuaa_stride)
            res = score_stream(nuaa_key, n_n, gen_n, detector, sessions, args.chunk_size)
            cp = args.cache_dir / f"{nuaa_key}.npz"
            np.savez_compressed(cp, **res)
            ds_caches[nuaa_key] = res
            print(f"[saved] {cp}", flush=True)

        del sessions, detector
        gc.collect()

    nuaa_key = f"nuaa_s{args.nuaa_stride}"
    cs = ds_caches["celeba_spoof"]
    lc = ds_caches["lcc_fasd"]
    ca = ds_caches["casia_fasd"]
    nu = ds_caches[nuaa_key]

    cs_val, cs_te = cs["is_val"].astype(bool), cs["is_test"].astype(bool)
    lc_val, lc_te = lc["is_val"].astype(bool), lc["is_test"].astype(bool)

    print("\n=== Measuring Real ORT CPU Latency (4 threads, allow_spinning=False) & Size ===", flush=True)
    lat_info: dict[str, dict[str, float]] = {}
    shape_map = {"v2": (1, 3, 80, 80), "v1": (1, 3, 80, 80), "mvit": (1, 3, 256, 256), "vit224": (1, 3, 224, 224)}
    runners_4t: dict[str, OrtModelRunner] = {}
    dummies: dict[str, np.ndarray] = {}
    for mk, (mpath, bkind, _, _) in model_specs.items():
        if not mpath.is_file():
            continue
        r = OrtModelRunner(mpath, intra_threads=4, allow_spinning=False)
        d = np.random.randn(*shape_map[bkind]).astype(np.float32)
        runners_4t[mk] = r
        dummies[mk] = d
        res = benchmark_latency_ms(r.run, d, warmup=8, iters=50)
        sz = round(mpath.stat().st_size / (1024 * 1024), 2)
        lat_info[mk] = {"size_mb": sz, "p50_ms": round(res["p50_ms"], 2), "p95_ms": round(res["p95_ms"], 2)}
        print(f"  {mk:18s}: {sz:6.2f} MB | p50={res['p50_ms']:6.2f} ms | p95={res['p95_ms']:6.2f} ms", flush=True)

    def bench_combo(keys: list[str], parallel: bool = False) -> dict[str, float]:
        total_mb = round(sum(lat_info[k]["size_mb"] for k in keys), 2)
        if len(keys) == 1:
            return {"size_mb": total_mb, "p50_ms": lat_info[keys[0]]["p50_ms"], "p95_ms": lat_info[keys[0]]["p95_ms"]}
        pool = ThreadPoolExecutor(max_workers=len(keys)) if parallel else None
        try:
            def run_once(_x: Any) -> None:
                if pool is not None:
                    futs = [pool.submit(runners_4t[k].run, dummies[k]) for k in keys]
                    for f in futs:
                        f.result()
                else:
                    for k in keys:
                        runners_4t[k].run(dummies[k])
            res = benchmark_latency_ms(run_once, None, warmup=5, iters=30)
            return {"size_mb": total_mb, "p50_ms": round(res["p50_ms"], 2), "p95_ms": round(res["p95_ms"], 2)}
        finally:
            if pool is not None:
                pool.shutdown(wait=True)

    systems: list[dict[str, Any]] = [
        {
            "name": "A. v0.1.2/v0.1.3 Release (4-model @ 3.50)",
            "weights": {"v2": 0.25, "v1": 0.25, "vit_base": 0.35, "mobilevitv2": 0.15},
            "fixed_threshold": 3.50,
            "parallel": True,
        },
        {
            "name": "B. feat/class3-pad-tpm2 (4-model @ 1.52)",
            "weights": {"v2": 0.06, "v1": 0.08, "vit_base": 0.08, "molkaatb_old": 0.78},
            "fixed_threshold": 1.52,
            "parallel": True,
        },
        {"name": "C1. Single Molkaatb-FT INT8", "weights": {"molkaatb_ft": 1.0}, "fixed_threshold": None, "parallel": False},
        {"name": "C2. Single DINOv2-Small-FT INT8", "weights": {"dinov2_small_ft": 1.0}, "fixed_threshold": None, "parallel": False},
        {"name": "C3. Single ConvNeXt-Tiny-FT INT8", "weights": {"convnext_tiny_ft": 1.0}, "fixed_threshold": None, "parallel": False},
        {
            "name": "C4. ConvNeXt-Tiny-FT + MiniFASNet (0.85/0.075/0.075)",
            "weights": {"convnext_tiny_ft": 0.85, "v2": 0.075, "v1": 0.075},
            "fixed_threshold": None,
            "parallel": False,
        },
        {
            "name": "C5. ConvNeXt-Tiny-FT + DINOv2-Small-FT (0.5/0.5)",
            "weights": {"convnext_tiny_ft": 0.50, "dinov2_small_ft": 0.50},
            "fixed_threshold": None,
            "parallel": True,
        },
        {
            "name": "C6. ConvNeXt-Tiny-FT + DINOv2-Small-FT (0.6/0.4) + MiniFASNet",
            "weights": {"convnext_tiny_ft": 0.55, "dinov2_small_ft": 0.35, "v2": 0.05, "v1": 0.05},
            "fixed_threshold": None,
            "parallel": True,
        },
        {
            "name": "C7. Molkaatb-FT + ConvNeXt-Tiny-FT (0.5/0.5)",
            "weights": {"molkaatb_ft": 0.50, "convnext_tiny_ft": 0.50},
            "fixed_threshold": None,
            "parallel": True,
        },
    ]

    def score_sys(ds_dict: dict[str, Any], weights: dict[str, float], mask: np.ndarray | None = None) -> np.ndarray:
        s = None
        for mk, w in weights.items():
            arr = to_logit(ds_dict[mk])
            if mask is not None:
                arr = arr[mask]
            s = w * arr if s is None else (s + w * arr)
        return s

    report: dict[str, Any] = {
        "datasets_meta": {
            "celeba_spoof_test": {"n": int(cs_te.sum()), "live": int((cs["labels"][cs_te] == 1).sum()), "det_rate": round(float(cs["det_rate"]), 4)},
            "lcc_fasd_test": {"n": int(lc_te.sum()), "live": int((lc["labels"][lc_te] == 1).sum()), "det_rate": round(float(lc["det_rate"]), 4)},
            "casia_fasd_test": {"n": int(len(ca["labels"])), "live": int((ca["labels"] == 1).sum()), "det_rate": round(float(ca["det_rate"]), 4)},
            "nuaa_test": {"n": int(len(nu["labels"])), "live": int((nu["labels"] == 1).sum()), "det_rate": round(float(nu["det_rate"]), 4), "stride": args.nuaa_stride},
        },
        "models_latency": lat_info,
        "systems": [],
    }

    print("\n" + "=" * 114)
    print("FULL 4-DATASET COMPARISON (strictly val_m-calibrated thresholds — ZERO test/cross leakage)")
    print("=" * 114)

    for cfg in systems:
        w = cfg["weights"]
        if cfg["fixed_threshold"] is not None:
            th = float(cfg["fixed_threshold"])
        else:
            th = calibrate_joint_val_threshold(
                score_sys(cs, w, cs_val), cs["labels"][cs_val], cs["species"][cs_val],
                score_sys(lc, w, lc_val), lc["labels"][lc_val], lc["species"][lc_val],
                target_max_apcer=0.060,
            )

        perf = bench_combo(list(w.keys()), parallel=cfg["parallel"])
        m_val_cs = iso_metrics(score_sys(cs, w, cs_val), cs["labels"][cs_val], cs["species"][cs_val], th)
        m_val_lc = iso_metrics(score_sys(lc, w, lc_val), lc["labels"][lc_val], lc["species"][lc_val], th)
        m_te_cs = iso_metrics(score_sys(cs, w, cs_te), cs["labels"][cs_te], cs["species"][cs_te], th)
        m_te_lc = iso_metrics(score_sys(lc, w, lc_te), lc["labels"][lc_te], lc["species"][lc_te], th)
        m_ca = iso_metrics(score_sys(ca, w), ca["labels"], ca["species"], th)
        m_nu = iso_metrics(score_sys(nu, w), nu["labels"], nu["species"], th)

        report["systems"].append({
            "name": cfg["name"],
            "weights": w,
            "threshold": round(th, 5),
            "size_mb": perf["size_mb"],
            "cpu_p50_ms": perf["p50_ms"],
            "cpu_p95_ms": perf["p95_ms"],
            "val_m": {"celeba_spoof": m_val_cs, "lcc_fasd": m_val_lc},
            "test": {"celeba_spoof": m_te_cs, "lcc_fasd": m_te_lc, "casia_fasd": m_ca, "nuaa": m_nu},
        })

        print(f"\n>>> {cfg['name']} | th={th:+.4f} | {perf['size_mb']:.1f} MB | CPU p50={perf['p50_ms']:.1f} ms")
        print(f"    [val_m]      CelebA AP={m_val_cs['apcer_max']*100:5.2f}% BP={m_val_cs['bpcer']*100:5.2f}% AUC={m_val_cs['auc']:.4f} | LCC AP={m_val_lc['apcer_max']*100:5.2f}% BP={m_val_lc['bpcer']*100:5.2f}% AUC={m_val_lc['auc']:.4f}")
        print(f"    [CelebA te]  AP={m_te_cs['apcer_max']*100:5.2f}% BP={m_te_cs['bpcer']*100:5.2f}% ACER={m_te_cs['acer']*100:5.2f}% AUC={m_te_cs['auc']:.4f} | {m_te_cs['apcer_by_species']}")
        print(f"    [LCC te]     AP={m_te_lc['apcer_max']*100:5.2f}% BP={m_te_lc['bpcer']*100:5.2f}% ACER={m_te_lc['acer']*100:5.2f}% AUC={m_te_lc['auc']:.4f} | {m_te_lc['apcer_by_species']}")
        print(f"    [CASIA UNSE] AP={m_ca['apcer_max']*100:5.2f}% BP={m_ca['bpcer']*100:5.2f}% ACER={m_ca['acer']*100:5.2f}% AUC={m_ca['auc']:.4f} (BP@5%AP={m_ca['bpcer_at_5pct_apcer']*100:5.2f}%) | {m_ca['apcer_by_species']}")
        print(f"    [NUAA  UNSE] AP={m_nu['apcer_max']*100:5.2f}% BP={m_nu['bpcer']*100:5.2f}% ACER={m_nu['acer']*100:5.2f}% AUC={m_nu['auc']:.4f} (BP@5%AP={m_nu['bpcer_at_5pct_apcer']*100:5.2f}%) | {m_nu['apcer_by_species']}")

    args.out_json.write_text(json.dumps(report, indent=2))
    print(f"\nSaved full JSON report -> {args.out_json}")


if __name__ == "__main__":
    main()
