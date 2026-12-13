"""Fetch and verify all models (with SHA-256) and benchmark datasets for Phase 1.

Usage:
  python fetch_assets.py --all
  python fetch_assets.py --models
  python fetch_assets.py --identity-datasets
  python fetch_assets.py --pad-datasets
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import random
import shutil
import struct
import sys
import zipfile
import zlib
from collections import defaultdict
from pathlib import Path

import numpy as np
import onnxruntime as ort
import requests
import torch
from huggingface_hub import hf_hub_download, hf_hub_url
from PIL import Image
from tqdm import tqdm

BENCH_DIR = Path(__file__).resolve().parent
ASSETS_DIR = BENCH_DIR / "assets"
MODELS_DIR = ASSETS_DIR / "models"
DATASETS_DIR = ASSETS_DIR / "datasets"

KNOWN_SHA256 = {
    "w600k_mbf.onnx": "9cc6e4a75f0e2bf0b1aed94578f144d15175f357bdc05e815e5c4a02b319eb4f",
    "w600k_r50.onnx": "4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43",
    "ocec_m.onnx": "810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e",
}


def load_selection() -> dict:
    sel_path = BENCH_DIR / "selection.json"
    if sel_path.exists():
        return json.loads(sel_path.read_text(encoding="utf-8"))
    return {}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_onnx_ort(onnx_path: Path, torch_model: torch.nn.Module, dummy: torch.Tensor, atol: float = 1e-3) -> None:
    torch_model.eval()
    with torch.no_grad():
        ref = torch_model(dummy)
        if hasattr(ref, "logits"):
            ref = ref.logits
        ref_np = ref.cpu().numpy()
    sess = ort.InferenceSession(str(onnx_path), providers=["CPUExecutionProvider"])
    in_name = sess.get_inputs()[0].name
    out_np = sess.run(None, {in_name: dummy.cpu().numpy()})[0]
    max_diff = float(np.max(np.abs(ref_np - out_np)))
    print(f"  ORT vs PyTorch max abs diff for {onnx_path.name}: {max_diff:.2e}")
    if max_diff > atol:
        raise RuntimeError(f"ONNX export mismatch for {onnx_path.name}: {max_diff} > {atol}")


def fetch_insightface_models() -> dict[str, str]:
    MODELS_DIR.mkdir(parents=True, exist_ok=True)
    checksums: dict[str, str] = {}

    # 1. scrfd_2.5g_bnkps.onnx
    scrfd25 = MODELS_DIR / "scrfd_2.5g_bnkps.onnx"
    if not scrfd25.exists():
        print("Downloading scrfd_2.5g_bnkps.onnx...")
        p = hf_hub_download("hsuyabc/scrfd_2.5g_bnkps.onnx", "scrfd_2.5g_bnkps.onnx")
        shutil.copyfile(p, scrfd25)
    checksums[scrfd25.name] = sha256_file(scrfd25)

    # 2. buffalo_s -> w600k_mbf.onnx (Glance baseline)
    mbf = MODELS_DIR / "w600k_mbf.onnx"
    if not mbf.exists():
        print("Downloading buffalo_s.zip -> w600k_mbf.onnx...")
        zp = hf_hub_download("jeantimex/insightface-backup", "v0.7/buffalo_s.zip", repo_type="dataset")
        with zipfile.ZipFile(zp) as zf:
            member = next(n for n in zf.namelist() if n.endswith("w600k_mbf.onnx"))
            mbf.write_bytes(zf.read(member))
    checksums[mbf.name] = sha256_file(mbf)
    assert checksums[mbf.name] == KNOWN_SHA256["w600k_mbf.onnx"], f"mbf sha mismatch: {checksums[mbf.name]}"

    # 3. buffalo_l -> w600k_r50.onnx & det_10g.onnx
    r50 = MODELS_DIR / "w600k_r50.onnx"
    det10g = MODELS_DIR / "scrfd_10g_bnkps.onnx"
    if not r50.exists() or not det10g.exists():
        print("Downloading buffalo_l.zip -> w600k_r50.onnx & det_10g.onnx...")
        zp = hf_hub_download("jeantimex/insightface-backup", "v0.7/buffalo_l.zip", repo_type="dataset")
        with zipfile.ZipFile(zp) as zf:
            if not r50.exists():
                m = next(n for n in zf.namelist() if n.endswith("w600k_r50.onnx"))
                r50.write_bytes(zf.read(m))
            if not det10g.exists():
                m = next(n for n in zf.namelist() if n.endswith("det_10g.onnx"))
                det10g.write_bytes(zf.read(m))
    checksums[r50.name] = sha256_file(r50)
    assert checksums[r50.name] == KNOWN_SHA256["w600k_r50.onnx"], f"r50 sha mismatch: {checksums[r50.name]}"
    checksums[det10g.name] = sha256_file(det10g)

    # 4. antelopev2 -> glint360k_r100.onnx
    r100 = MODELS_DIR / "glint360k_r100.onnx"
    if not r100.exists():
        print("Downloading antelopev2.zip -> glint360k_r100.onnx...")
        zp = hf_hub_download("jeantimex/insightface-backup", "v0.7/antelopev2.zip", repo_type="dataset")
        with zipfile.ZipFile(zp) as zf:
            m = next(n for n in zf.namelist() if n.endswith("glintr100.onnx"))
            r100.write_bytes(zf.read(m))
    checksums[r100.name] = sha256_file(r100)

    return checksums


def fetch_adaface_models() -> dict[str, str]:
    import types
    import importlib
    from huggingface_hub import snapshot_download
    from omegaconf import OmegaConf

    # Provide minimal stub for fvcore.nn.flop_count imported by cvlface iresnet
    if "fvcore" not in sys.modules:
        fvcore_mod = types.ModuleType("fvcore")
        fvcore_nn = types.ModuleType("fvcore.nn")
        fvcore_nn.flop_count = lambda *a, **kw: ({}, {})  # type: ignore
        fvcore_mod.nn = fvcore_nn  # type: ignore
        sys.modules["fvcore"] = fvcore_mod
        sys.modules["fvcore.nn"] = fvcore_nn

    MODELS_DIR.mkdir(parents=True, exist_ok=True)
    checksums: dict[str, str] = {}
    specs = [
        ("minchul/cvlface_adaface_ir50_webface4m", "adaface_ir50_webface4m.onnx"),
        ("minchul/cvlface_adaface_ir101_webface12m", "adaface_ir101_webface12m.onnx"),
    ]
    orig_cwd = os.getcwd()
    for repo_id, out_name in specs:
        out_path = MODELS_DIR / out_name
        if not out_path.exists():
            print(f"Fetching & exporting {repo_id} -> {out_name}...")
            snap = Path(snapshot_download(repo_id))
            try:
                os.chdir(snap)
                # Ensure this snapshot's `models` package is imported cleanly
                for k in list(sys.modules.keys()):
                    if k == "models" or k.startswith("models."):
                        del sys.modules[k]
                sys.path.insert(0, str(snap))
                models_pkg = importlib.import_module("models")
                cfg = OmegaConf.load(snap / "pretrained_model" / "model.yaml")
                model = models_pkg.get_model(cfg)
                model.load_state_dict_from_path(str(snap / "pretrained_model" / "model.pt"))
                model.eval()
            finally:
                os.chdir(orig_cwd)
                if str(snap) in sys.path:
                    sys.path.remove(str(snap))

            dummy = torch.randn(1, 3, 112, 112)
            with torch.no_grad():
                test_out = model(dummy)
            if isinstance(test_out, tuple):
                class Wrapper(torch.nn.Module):
                    def __init__(self, m):
                        super().__init__()
                        self.m = m
                    def forward(self, x):
                        out = self.m(x)
                        return out[0] if isinstance(out, tuple) else out
                export_m = Wrapper(model).eval()
            else:
                export_m = model
            torch.onnx.export(
                export_m,
                dummy,
                str(out_path),
                input_names=["input"],
                output_names=["embedding"],
                dynamic_axes={"input": {0: "batch"}, "embedding": {0: "batch"}},
                opset_version=17,
                dynamo=False,
            )
            verify_onnx_ort(out_path, export_m, dummy, atol=1e-3)
        checksums[out_name] = sha256_file(out_path)
    return checksums


def fetch_minifasnet_models() -> dict[str, str]:
    MODELS_DIR.mkdir(parents=True, exist_ok=True)
    checksums: dict[str, str] = {}
    src_dir = ASSETS_DIR / "_silent_face_src"
    src_dir.mkdir(parents=True, exist_ok=True)

    base_raw = "https://raw.githubusercontent.com/minivision-ai/Silent-Face-Anti-Spoofing/master"
    files_to_get = [
        ("src/model_lib/MiniFASNet.py", src_dir / "MiniFASNet.py"),
        ("resources/anti_spoof_models/2.7_80x80_MiniFASNetV2.pth", src_dir / "2.7_80x80_MiniFASNetV2.pth"),
        ("resources/anti_spoof_models/4_0_0_80x80_MiniFASNetV1SE.pth", src_dir / "4_0_0_80x80_MiniFASNetV1SE.pth"),
    ]
    for rel, dst in files_to_get:
        if not dst.exists():
            print(f"Downloading {rel}...")
            r = requests.get(f"{base_raw}/{rel}", timeout=60)
            r.raise_for_status()
            dst.write_bytes(r.content)

    sys.path.insert(0, str(src_dir))
    import MiniFASNet as mfn  # type: ignore

    # Silent-Face get_kernel(80, 80) -> ((80+15)//16, (80+15)//16) = (5, 5)
    # 2.7_80x80_MiniFASNetV2: MiniFASNetV2(conv6_kernel=(5, 5))
    # 4_0_0_80x80_MiniFASNetV1SE: MiniFASNetV1SE(conv6_kernel=(5, 5))
    configs = [
        ("2.7_80x80_MiniFASNetV2.pth", "2.7_80x80_MiniFASNetV2.onnx", mfn.MiniFASNetV2(conv6_kernel=(5, 5))),
        ("4_0_0_80x80_MiniFASNetV1SE.pth", "4_0_0_80x80_MiniFASNetV1SE.onnx", mfn.MiniFASNetV1SE(conv6_kernel=(5, 5))),
    ]
    for pth_name, onnx_name, net in configs:
        out_path = MODELS_DIR / onnx_name
        if not out_path.exists():
            print(f"Exporting {pth_name} -> {onnx_name}...")
            sd = torch.load(src_dir / pth_name, map_location="cpu", weights_only=True)
            clean_sd = {k.replace("module.", "", 1): v for k, v in sd.items()}
            net.load_state_dict(clean_sd, strict=True)
            net.eval()
            dummy = torch.randn(1, 3, 80, 80)
            torch.onnx.export(
                net,
                dummy,
                str(out_path),
                input_names=["input"],
                output_names=["logits"],
                dynamic_axes={"input": {0: "batch"}, "logits": {0: "batch"}},
                opset_version=17,
                dynamo=False,
            )
            verify_onnx_ort(out_path, net, dummy, atol=1e-4)
        checksums[onnx_name] = sha256_file(out_path)
    return checksums


def _assert_single_file_onnx(onnx_path: Path) -> None:
    """Ensure ONNX model has no external tensor data sidecar."""
    import onnx

    sidecar = Path(f"{onnx_path}.data")
    if sidecar.exists():
        m = onnx.load(str(onnx_path), load_external_data=True)
        onnx.save_model(m, str(onnx_path), save_as_external_data=False)
        sidecar.unlink(missing_ok=True)
    if Path(f"{onnx_path}.data").exists():
        raise RuntimeError(f"Expected single-file ONNX for {onnx_path}, found external .data sidecar")


def _export_hf_classifier_onnx(
    repo_id: str,
    out_path: Path,
    sz: int,
    subfolder: str | None = None,
) -> None:
    from transformers import AutoModelForImageClassification

    print(f"Fetching & exporting {repo_id}" + (f" ({subfolder})" if subfolder else "") + f" -> {out_path.name}...")
    kwargs = {"subfolder": subfolder} if subfolder else {}
    model = AutoModelForImageClassification.from_pretrained(repo_id, **kwargs)
    model.eval()

    id2label = {int(k): str(v).lower() for k, v in (model.config.id2label or {}).items()}
    if id2label.get(0) not in ("live", "real"):
        raise RuntimeError(f"Unexpected id2label for {repo_id}: {model.config.id2label} (expected live_index == 0)")
    print(f"  Verified id2label={model.config.id2label} (live_index == 0)")

    class LogitsWrap(torch.nn.Module):
        def __init__(self, m):
            super().__init__()
            self.m = m

        def forward(self, x):
            return self.m(pixel_values=x).logits

    wrap = LogitsWrap(model).eval()
    dummy = torch.randn(1, 3, sz, sz)
    try:
        torch.onnx.export(
            wrap,
            dummy,
            str(out_path),
            input_names=["pixel_values"],
            output_names=["logits"],
            dynamic_axes={"pixel_values": {0: "batch"}, "logits": {0: "batch"}},
            opset_version=17,
            dynamo=False,
        )
    except Exception as e:
        print(f"  Legacy ONNX export failed ({type(e).__name__}: {e}), using dynamo=True export...")
        ep = torch.onnx.export(
            wrap,
            (dummy,),
            input_names=["pixel_values"],
            output_names=["logits"],
            dynamic_shapes={"x": {0: torch.export.Dim("batch", min=1, max=64)}},
            opset_version=18,
            dynamo=True,
        )
        ep.save(str(out_path))
    _assert_single_file_onnx(out_path)
    verify_onnx_ort(out_path, wrap, dummy, atol=1e-3)


def fetch_vit_pad_models(force: bool = False) -> dict[str, str]:
    MODELS_DIR.mkdir(parents=True, exist_ok=True)
    checksums: dict[str, str] = {}
    specs = [
        ("nguyenkhoa/dinov2_Liveness_detection_v2.2", None, "dinov2_liveness.onnx", 112),
        ("nguyenkhoa/vit_Liveness_detection_v1.0", None, "vit_liveness.onnx", 224),
        ("Molkaatb/Liveness_Vit", "checkpoint-1268", "molkaatb_liveness_fp32.onnx", 224),
    ]
    sel = load_selection()
    sel_shas = {
        f"{m['name']}.onnx": str(m.get("sha256", "")).strip().lower()
        for m in sel.get("pad", {}).get("models", [])
        if isinstance(m, dict) and m.get("name")
    }
    for repo_id, subfolder, out_name, sz in specs:
        out_path = MODELS_DIR / out_name
        expected_sha = sel_shas.get(out_name, "")
        needs_export = force or not out_path.exists()
        if not needs_export and expected_sha:
            cur_sha = sha256_file(out_path)
            if cur_sha != expected_sha:
                print(f"Existing {out_name} SHA-256 ({cur_sha[:12]}...) != selection.json ({expected_sha[:12]}...), re-exporting...")
                needs_export = True
        if needs_export:
            _export_hf_classifier_onnx(repo_id, out_path, sz, subfolder=subfolder)
        checksums[out_name] = sha256_file(out_path)

    # Produce canonical shipped dynamic-INT8 molkaatb_liveness.onnx (83 MB, 2.7x faster ORT CPU)
    molka_fp32 = MODELS_DIR / "molkaatb_liveness_fp32.onnx"
    molka_shipped = MODELS_DIR / "molkaatb_liveness.onnx"
    expected_molka_sha = sel_shas.get("molkaatb_liveness.onnx", "")
    needs_quant = force or not molka_shipped.exists()
    if not needs_quant and expected_molka_sha:
        cur_sha = sha256_file(molka_shipped)
        if cur_sha != expected_molka_sha:
            print(f"Existing {molka_shipped.name} SHA-256 ({cur_sha[:12]}...) != selection.json ({expected_molka_sha[:12]}...), re-quantizing...")
            needs_quant = True
    if needs_quant:
        from onnxruntime.quantization import QuantType, quantize_dynamic

        print(f"Quantizing {molka_fp32.name} -> {molka_shipped.name} (dynamic QUInt8)...")
        quantize_dynamic(
            str(molka_fp32),
            str(molka_shipped),
            weight_type=QuantType.QUInt8,
        )
        _assert_single_file_onnx(molka_shipped)
    checksums[molka_shipped.name] = sha256_file(molka_shipped)
    return checksums


def fetch_attention_model() -> dict[str, str]:
    MODELS_DIR.mkdir(parents=True, exist_ok=True)
    sel = load_selection()
    att = sel.get("attention", {}) if isinstance(sel.get("attention"), dict) else {}
    model_name = str(att.get("model", "ocec_m"))
    if not model_name.endswith(".onnx"):
        model_name += ".onnx"
    expected_sha = str(att.get("sha256", KNOWN_SHA256.get(model_name, ""))).strip().lower()
    upstream_url = str(
        att.get(
            "upstream_url",
            "https://github.com/PINTO0309/OCEC/releases/download/onnx/ocec_m.onnx",
        )
    )
    release_url = f"https://github.com/Blizl/miru/releases/download/models-v1/{model_name}"

    out_path = MODELS_DIR / model_name
    if out_path.exists():
        got = sha256_file(out_path)
        if not expected_sha or got == expected_sha:
            return {model_name: got}
        print(f"Existing {model_name} SHA-256 mismatch ({got} != {expected_sha}); re-downloading...")
        out_path.unlink()

    urls = [u for u in (release_url, upstream_url) if u]
    last_err: Exception | None = None
    tmp_path = MODELS_DIR / f".{model_name}.part"
    for url in urls:
        try:
            print(f"Downloading {model_name} from {url}...")
            r = requests.get(url, stream=True, timeout=60)
            r.raise_for_status()
            with open(tmp_path, "wb") as f:
                for chunk in r.iter_content(1 << 16):
                    if chunk:
                        f.write(chunk)
            got = sha256_file(tmp_path)
            if expected_sha and got != expected_sha:
                tmp_path.unlink(missing_ok=True)
                raise RuntimeError(f"SHA-256 mismatch for {model_name} from {url}: expected {expected_sha}, got {got}")
            tmp_path.replace(out_path)
            # Smoke-verify ORT can open ocec_m.onnx with [1, 3, 24, 40]
            so = ort.SessionOptions()
            so.log_severity_level = 3
            so.intra_op_num_threads = int(att.get("intra_threads", 2))
            so.inter_op_num_threads = 1
            so.add_session_config_entry(
                "session.intra_op.allow_spinning",
                "1" if att.get("allow_spinning", False) else "0",
            )
            sess = ort.InferenceSession(str(out_path), sess_options=so, providers=["CPUExecutionProvider"])
            in_name = sess.get_inputs()[0].name
            in_w, in_h = [int(x) for x in att.get("input_size", [40, 24])]
            sess.run(None, {in_name: np.zeros((1, 3, in_h, in_w), dtype=np.float32)})
            return {model_name: got}
        except Exception as exc:
            last_err = exc
            tmp_path.unlink(missing_ok=True)
            print(f"  Fetch attempt from {url} failed: {exc}")

    raise RuntimeError(f"Failed to fetch and verify {model_name}: {last_err}")


def fetch_identity_datasets() -> None:
    from datasets import load_dataset

    DATASETS_DIR.mkdir(parents=True, exist_ok=True)

    # 1. Verification .bin packs for 10-fold sanity
    bins_dir = DATASETS_DIR / "eval_bins"
    bins_dir.mkdir(parents=True, exist_ok=True)
    for bname in ["lfw.bin", "agedb_30.bin", "cfp_fp.bin"]:
        dst = bins_dir / bname
        if not dst.exists():
            print(f"Downloading {bname}...")
            p = hf_hub_download("gaunernst/face-recognition-eval", bname, repo_type="dataset")
            shutil.copyfile(p, dst)

    # 2. Identity-labeled LFW (single tarball lfw-funneled.tgz from figshare)
    lfw_dir = DATASETS_DIR / "lfw"
    lfw_manifest = lfw_dir / "manifest.jsonl"
    if not lfw_manifest.exists():
        import tarfile

        print("Downloading & extracting lfw-funneled.tgz...")
        lfw_dir.mkdir(parents=True, exist_ok=True)
        tgz_path = DATASETS_DIR / "lfw-funneled.tgz"
        if not tgz_path.exists():
            r = requests.get("https://ndownloader.figshare.com/files/5976015", stream=True, timeout=180)
            r.raise_for_status()
            with open(tgz_path, "wb") as f:
                for chunk in r.iter_content(1 << 20):
                    f.write(chunk)
        with tarfile.open(tgz_path, "r:gz") as tf:
            tf.extractall(lfw_dir, filter="data")
        records = []
        base_lfw = lfw_dir / "lfw_funneled"
        for jpg in sorted(base_lfw.rglob("*.jpg")):
            subj = jpg.parent.name
            rel = jpg.relative_to(lfw_dir)
            records.append({"path": str(rel), "subject_id": subj})
        with open(lfw_manifest, "w") as f:
            for r in records:
                f.write(json.dumps(r) + "\n")
        print(f"  Indexed LFW: {len(records)} images, {len({r['subject_id'] for r in records})} subjects")

    # 3. Identity-labeled AgeDB (caojingtian1216/AgeDB archive/jpg.zip)
    agedb_dir = DATASETS_DIR / "agedb"
    agedb_manifest = agedb_dir / "manifest.jsonl"
    if not agedb_manifest.exists():
        print("Downloading & extracting caojingtian1216/AgeDB...")
        agedb_dir.mkdir(parents=True, exist_ok=True)
        zp = hf_hub_download("caojingtian1216/AgeDB", "archive/jpg.zip", repo_type="dataset")
        img_root = agedb_dir / "images"
        img_root.mkdir(parents=True, exist_ok=True)
        with zipfile.ZipFile(zp) as zf:
            zf.extractall(img_root)
        records = []
        for jpg in sorted(img_root.rglob("*.jpg")):
            # Format: <idx>_<Name>_<age>_<gender>.jpg
            parts = jpg.stem.split("_")
            subj = parts[1] if len(parts) >= 4 else jpg.stem
            age = int(parts[2]) if len(parts) >= 4 and parts[2].isdigit() else None
            rel = jpg.relative_to(agedb_dir)
            records.append({"path": str(rel), "subject_id": subj, "age": age})
        with open(agedb_manifest, "w") as f:
            for r in records:
                f.write(json.dumps(r) + "\n")
        print(f"  Indexed AgeDB: {len(records)} images, {len({r['subject_id'] for r in records})} subjects")

    # 4. Identity-labeled CFP-FP (cfpw.zip)
    cfp_dir = DATASETS_DIR / "cfp"
    cfp_manifest = cfp_dir / "manifest.jsonl"
    if not cfp_manifest.exists():
        cfp_zip = DATASETS_DIR / "cfpw.zip"
        if not cfp_zip.exists():
            print("Downloading cfpw.zip from Kaggle...")
            r = requests.get("https://www.kaggle.com/api/v1/datasets/download/chinafax/cfpw-dataset", stream=True, timeout=120)
            r.raise_for_status()
            with open(cfp_zip, "wb") as f:
                for chunk in r.iter_content(1 << 20):
                    f.write(chunk)
        print("Extracting & indexing cfpw.zip...")
        cfp_dir.mkdir(parents=True, exist_ok=True)
        with zipfile.ZipFile(cfp_zip) as zf:
            for name in zf.namelist():
                if name.startswith("cfp-dataset/Data/Images/") and name.endswith(".jpg"):
                    zf.extract(name, cfp_dir)
        records = []
        for jpg in sorted((cfp_dir / "cfp-dataset" / "Data" / "Images").rglob("*.jpg")):
            # .../Images/<subj>/<frontal|profile>/<idx>.jpg
            pose = jpg.parent.name
            subj = jpg.parent.parent.name
            rel = jpg.relative_to(cfp_dir)
            records.append({"path": str(rel), "subject_id": f"cfp_{subj}", "pose": pose})
        with open(cfp_manifest, "w") as f:
            for r in records:
                f.write(json.dumps(r) + "\n")
        print(f"  Indexed CFP: {len(records)} images, {len({r['subject_id'] for r in records})} subjects")


def _extract_lcc_fasd() -> None:
    lcc_dir = DATASETS_DIR / "lcc_fasd"
    manifest_path = lcc_dir / "manifest.jsonl"
    if manifest_path.exists():
        return
    lcc_zip = DATASETS_DIR / "lcc_fasd.zip"
    if not lcc_zip.exists():
        print("Downloading LCC-FASD from Kaggle (aleksandrpikul222/lcc-fasd)...")
        r = requests.get("https://www.kaggle.com/api/v1/datasets/download/aleksandrpikul222/lcc-fasd", stream=True, timeout=300)
        r.raise_for_status()
        with open(lcc_zip, "wb") as f:
            for chunk in r.iter_content(1 << 20):
                f.write(chunk)

    print("Indexing & extracting LCC-FASD test and validation splits...")
    lcc_dir.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(lcc_zip) as zf:
        def read_list(txt_member: str) -> list[str]:
            raw = zf.read(txt_member).decode("utf-8", errors="replace")
            return [line.strip().split("/")[-1] for line in raw.splitlines() if line.strip()]

        client_test = set(read_list("LCC_FASD/CLIENT_TEST.txt"))
        imposter_test = set(read_list("LCC_FASD/IMPOSTER_TEST.txt"))
        client_train = read_list("LCC_FASD/CLIENT_TRAIN.txt")
        imposter_train = read_list("LCC_FASD/IMPOSTER_TRAIN.txt")

        # Build subject-disjoint validation subset from TRAIN (by idXX token)
        def get_subj(fname: str) -> str:
            for tok in fname.split("_"):
                if tok.startswith("id") and tok[2:].isdigit():
                    return tok
            return fname.rsplit(".", 1)[0]

        train_subjs = sorted({get_subj(f) for f in client_train + imposter_train if "id" in f})
        rng = random.Random(42)
        val_subjs = set(rng.sample(train_subjs, min(40, len(train_subjs) // 4)))
        # Also sample some spoof_*.png from imposter_train for val
        spoof_train_misc = [f for f in imposter_train if f.startswith("spoof_")]
        val_misc = set(rng.sample(spoof_train_misc, min(400, len(spoof_train_misc) // 6)))

        wanted: list[tuple[str, str, str, str]] = []  # (fname, split, label, species)
        for fn in sorted(client_test):
            wanted.append((fn, "test", "live", "live"))
        for fn in sorted(imposter_test):
            # In LCC-FASD, YOUTUBE_ / FT720P_ are display/video replay; spoof_ are evaluation print/photo/replay
            if fn.startswith("YOUTUBE_") or fn.startswith("FT720P_"):
                species = "screen_replay"
            else:
                species = "eval_spoof"
            wanted.append((fn, "test", "spoof", species))

        for fn in client_train:
            if get_subj(fn) in val_subjs:
                wanted.append((fn, "val", "live", "live"))
        for fn in imposter_train:
            if get_subj(fn) in val_subjs or fn in val_misc:
                species = "screen_replay" if (fn.startswith("YOUTUBE_") or fn.startswith("FT720P_")) else "eval_spoof"
                wanted.append((fn, "val", "spoof", species))

        records = []
        avail = set(zf.namelist())
        for fn, split, label, species in tqdm(wanted, desc="Extracting LCC-FASD"):
            member = f"LCC_FASD/{fn}"
            if member not in avail:
                continue
            out_img = lcc_dir / split / label / fn
            out_img.parent.mkdir(parents=True, exist_ok=True)
            if not out_img.exists():
                out_img.write_bytes(zf.read(member))
            records.append({
                "path": str(out_img.relative_to(lcc_dir)),
                "split": split,
                "label": label,
                "species": species,
                "subject_id": get_subj(fn),
            })

    with open(manifest_path, "w") as f:
        for r in records:
            f.write(json.dumps(r) + "\n")
    print(f"  LCC-FASD extracted: {len(records)} images")


def _extract_celeba_spoof_stratified() -> None:
    from concurrent.futures import ThreadPoolExecutor, as_completed
    import threading

    cs_dir = DATASETS_DIR / "celeba_spoof"
    manifest_path = cs_dir / "manifest.jsonl"
    if manifest_path.exists():
        return

    cs_dir.mkdir(parents=True, exist_ok=True)
    part_size = 10737418240
    hf_urls = [hf_hub_url("namkuner/CelebA-Spoof-Dataset", f"data/part_{i:02d}.zip", repo_type="dataset") for i in range(8)]
    # Resolve final signed CDN URLs once so each Range request is 1 RTT instead of 2-3 redirects
    resolved_urls = []
    for u in hf_urls:
        hr = requests.head(u, allow_redirects=True, timeout=30)
        hr.raise_for_status()
        resolved_urls.append(hr.url)
    p7_len = int(requests.head(resolved_urls[7], timeout=30).headers["Content-Length"])

    tls = threading.local()

    def get_sess() -> requests.Session:
        if not hasattr(tls, "s"):
            tls.s = requests.Session()
        return tls.s

    def read_global_range(start: int, length: int) -> bytes:
        out = bytearray()
        cur = start
        rem = length
        s = get_sess()
        while rem > 0:
            pidx = cur // part_size
            poff = cur % part_size
            chunk = min(rem, part_size - poff)
            r = s.get(resolved_urls[pidx], headers={"Range": f"bytes={poff}-{poff+chunk-1}"}, timeout=60)
            if r.status_code in (401, 403):
                # Refresh CDN signed URL if expired
                resolved_urls[pidx] = requests.head(hf_urls[pidx], allow_redirects=True, timeout=30).url
                r = s.get(resolved_urls[pidx], headers={"Range": f"bytes={poff}-{poff+chunk-1}"}, timeout=60)
            r.raise_for_status()
            out.extend(r.content)
            cur += chunk
            rem -= chunk
        return bytes(out)

    print("Reading CelebA-Spoof Zip64 Central Directory via HTTP Range...")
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
        comp_method, comp_sz, uncomp_sz, lfh_off = entries[fn]
        # Fetch LFH + compressed payload (+ small margin for LFH fn/extra)
        hdr = read_global_range(lfh_off, 30)
        lfh_fn_len, lfh_ex_len = struct.unpack("<HH", hdr[26:30])
        data_off = lfh_off + 30 + lfh_fn_len + lfh_ex_len
        payload = read_global_range(data_off, comp_sz)
        if comp_method == 0:
            return payload
        if comp_method == 8:
            return zlib.decompress(payload, -zlib.MAX_WBITS)
        raise RuntimeError(f"Unsupported zip compression {comp_method} for {fn}")

    print("Fetching CelebA-Spoof test_label.json & train_label.json...")
    test_labels = json.loads(fetch_entry("CelebA_Spoof_/CelebA_Spoof/metas/intra_test/test_label.json"))
    train_labels = json.loads(fetch_entry("CelebA_Spoof_/CelebA_Spoof/metas/intra_test/train_label.json"))

    # Inspect label vector structure (44 items: [0..40]=attrs, [40]=spoof_type, [41]=illum, [42]=env, [43]=live/spoof)
    # Spoof types in CelebA-Spoof:
    #   0: Live
    #   1: Photo (Print), 2: Poster (Print), 3: A4 (Print)
    #   4: Face Mask, 5: Upper Body Mask, 6: Region Mask (Paper cut masks)
    #   7: PC (Screen/Replay), 8: Pad (Screen/Replay), 9: Phone (Screen/Replay)
    #   10: 3D Mask
    def map_species(vec: list[int]) -> tuple[str, str]:
        st = vec[40]
        is_spoof = vec[43]
        if is_spoof == 0 or st == 0:
            return "live", "live"
        if st in (1, 2, 3):
            return "spoof", "print"
        if st in (7, 8, 9):
            return "spoof", "screen_photo"
        if st in (4, 5, 6, 10):
            return "spoof", "mask"
        return "spoof", f"other_{st}"

    def build_stratified(labels_dict: dict, split_name: str, quotas: dict[str, int], seed: int) -> list[tuple[str, str, str, str, int]]:
        buckets: dict[str, list[tuple[str, str, str, str, int]]] = defaultdict(list)
        for rel_path, vec in labels_dict.items():
            full_key = f"CelebA_Spoof_/CelebA_Spoof/{rel_path}"
            if full_key not in entries:
                continue
            label, species = map_species(vec)
            if species in quotas:
                subj = rel_path.split("/")[2]
                buckets[species].append((full_key, split_name, label, species, vec[40], subj))
        rng = random.Random(seed)
        selected = []
        for sp, q in quotas.items():
            pool = buckets[sp]
            print(f"  CelebA-Spoof {split_name} available {sp}: {len(pool)}")
            rng.shuffle(pool)
            selected.extend(pool[:q])
        return selected

    val_items = build_stratified(
        train_labels,
        "val",
        {"live": 350, "print": 200, "screen_photo": 200, "mask": 150},
        seed=101,
    )
    test_items = build_stratified(
        test_labels,
        "test",
        {"live": 700, "print": 450, "screen_photo": 450, "mask": 350},
        seed=202,
    )

    def fetch_one(item):
        full_key, split_name, label, species, raw_st, subj = item
        rel_out = Path(split_name) / species / f"{subj}_{Path(full_key).name}"
        out_img = cs_dir / rel_out
        out_img.parent.mkdir(parents=True, exist_ok=True)
        if not out_img.exists():
            # Fetch LFH + compressed payload in ONE single Range request (30 + 256 + comp_sz)
            comp_method, comp_sz, _, lfh_off = entries[full_key]
            blob = read_global_range(lfh_off, 30 + 256 + comp_sz)
            lfh_fn_len, lfh_ex_len = struct.unpack("<HH", blob[26:30])
            payload = blob[30 + lfh_fn_len + lfh_ex_len : 30 + lfh_fn_len + lfh_ex_len + comp_sz]
            raw_bytes = payload if comp_method == 0 else zlib.decompress(payload, -zlib.MAX_WBITS)
            out_img.write_bytes(raw_bytes)
        return {
            "path": str(rel_out),
            "split": split_name,
            "label": label,
            "species": species,
            "raw_spoof_type": raw_st,
            "subject_id": f"celeba_{subj}",
        }

    all_items = val_items + test_items
    records = []
    with ThreadPoolExecutor(max_workers=24) as pool:
        futs = [pool.submit(fetch_one, it) for it in all_items]
        for fut in tqdm(as_completed(futs), total=len(futs), desc="Fetching CelebA-Spoof stratified"):
            records.append(fut.result())

    with open(manifest_path, "w") as f:
        for r in records:
            f.write(json.dumps(r) + "\n")
    print(f"  CelebA-Spoof stratified extracted: {len(records)} images")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--models", action="store_true")
    parser.add_argument("--force-pad", action="store_true")
    parser.add_argument("--attention", action="store_true")
    parser.add_argument("--identity-datasets", action="store_true")
    parser.add_argument("--pad-datasets", action="store_true")
    args = parser.parse_args()
    if not (args.all or args.models or args.attention or args.identity_datasets or args.pad_datasets):
        args.all = True

    if args.all or args.models:
        checksums = {}
        checksums.update(fetch_insightface_models())
        checksums.update(fetch_adaface_models())
        checksums.update(fetch_minifasnet_models())
        checksums.update(fetch_vit_pad_models(force=args.force_pad))
        checksums.update(fetch_attention_model())
        cs_path = MODELS_DIR / "checksums.json"
        cs_path.write_text(json.dumps(checksums, indent=2))
        print("Saved model checksums:", cs_path)
    elif args.attention:
        checksums = fetch_attention_model()
        cs_path = MODELS_DIR / "checksums.json"
        existing = json.loads(cs_path.read_text()) if cs_path.exists() else {}
        existing.update(checksums)
        cs_path.write_text(json.dumps(existing, indent=2))
        print("Updated model checksums:", cs_path)

    if args.all or args.identity_datasets:
        fetch_identity_datasets()

    if args.all or args.pad_datasets:
        _extract_lcc_fasd()
        _extract_celeba_spoof_stratified()


if __name__ == "__main__":
    main()
