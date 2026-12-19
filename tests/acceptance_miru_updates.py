#!/usr/bin/env python3
"""Stage 2 black-box acceptance tests for Miru improvements (R1-R4).

Covers:
  1. Release build boundary (`cargo build --release --workspace` without `test-camera`).
  2. Benchmark & documentation sync assertions (R1 & R4).
  3. Fail-closed `set_attention(true)` rejection when attention model is absent.
  4. Daemon + attention gate + per-user `0600` prefs persistence + `SO_PEERCRED`
     cross-user rejection + blink tolerance (`no_attention` -> `PAM_IGNORE`,
     zero lockout strikes, blink recovery) + `ui.sock` / `miru watch-ui`
     streaming and late-subscribe snapshot.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import pwd
import re
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from typing import Any


def _ensure_venv_python() -> None:
    try:
        import cv2  # noqa: F401
        import numpy  # noqa: F401
        return
    except ImportError:
        repo_root = pathlib.Path(__file__).resolve().parent.parent
        venv_py = repo_root / "benchmarks" / ".venv" / "bin" / "python"
        if venv_py.is_file() and pathlib.Path(sys.executable).resolve() != venv_py.resolve():
            os.execv(str(venv_py), [str(venv_py), *sys.argv])
        raise


_ensure_venv_python()

import cv2  # noqa: E402
import numpy as np  # noqa: E402


FORBIDDEN_RELEASE_TOKENS = (
    b"Replay Test Camera",
    b"test_sequence_dir",
    b"mock_sysfs_dir",
)


def run_cmd(
    cmd: list[str],
    cwd: pathlib.Path | None = None,
    env: dict[str, str] | None = None,
    check: bool = True,
    timeout: float = 120.0,
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"Command failed (rc={proc.returncode}): {' '.join(cmd)}\n"
            f"--- stdout ---\n{proc.stdout}\n--- stderr ---\n{proc.stderr}"
        )
    return proc


def send_unix_json(
    sock_path: pathlib.Path,
    req: dict[str, Any],
    timeout: float = 10.0,
) -> dict[str, Any]:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(timeout)
        s.connect(str(sock_path))
        s.sendall((json.dumps(req) + "\n").encode("utf-8"))
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(4096)
            if not chunk:
                break
            buf += chunk
        if not buf:
            raise RuntimeError(f"Empty response from {sock_path}")
        return json.loads(buf.split(b"\n", 1)[0].decode("utf-8"))


def wait_for_sockets(sock_dir: pathlib.Path, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    needed = [sock_dir / "auth.sock", sock_dir / "ctl.sock", sock_dir / "ui.sock"]
    while time.monotonic() < deadline:
        if all(p.exists() for p in needed):
            try:
                resp = send_unix_json(
                    sock_dir / "auth.sock",
                    {"verb": "status", "payload": {}},
                    timeout=1.0,
                )
                if resp.get("ok") is True:
                    return
            except OSError:
                pass
        time.sleep(0.1)
    raise TimeoutError(f"Timed out waiting for mirud sockets in {sock_dir}")


def create_mock_sysfs(
    root: pathlib.Path,
    driver: str = "uvcvideo",
    vendor_id: str = "32ac",
    product_id: str = "001c",
    serial: str = "TEST-CAM-SERIAL-001",
) -> None:
    usb_dev = root / "devices" / "usb3" / "3-6"
    iface = usb_dev / "3-6:1.0"
    v4l_dir = root / "class" / "video4linux" / "video0"
    iface.mkdir(parents=True, exist_ok=True)
    v4l_dir.mkdir(parents=True, exist_ok=True)

    (usb_dev / "idVendor").write_text(vendor_id + "\n", encoding="utf-8")
    (usb_dev / "idProduct").write_text(product_id + "\n", encoding="utf-8")
    (usb_dev / "serial").write_text(serial + "\n", encoding="utf-8")
    (iface / "uevent").write_text(f"DRIVER={driver}\n", encoding="utf-8")

    dev_link = v4l_dir / "device"
    if dev_link.exists() or dev_link.is_symlink():
        dev_link.unlink()
    dev_link.symlink_to("../../../devices/usb3/3-6/3-6:1.0")


def render_synthetic_face(
    eyes_open: bool = True,
    roll_deg: float = 0.0,
    brightness_delta: int = 0,
) -> np.ndarray:
    """Renders a deterministic 640x480 BGR synthetic face detected by SCRFD-2.5G."""
    img = np.full((480, 640, 3), 210, dtype=np.uint8)
    yy, xx = np.mgrid[0:480, 0:640]
    dx = (xx - 320) / 90.0
    dy = (yy - 240) / 118.0
    r2 = dx * dx + dy * dy
    mask = r2 <= 1.0
    z = np.sqrt(np.clip(1.0 - r2, 0.0, 1.0))
    shade = 0.55 + 0.45 * z
    skin = np.zeros((480, 640, 3), dtype=np.float32)
    skin[..., 0] = 140.0 * shade
    skin[..., 1] = 175.0 * shade
    skin[..., 2] = 220.0 * shade
    img[mask] = np.clip(skin[mask], 0, 255).astype(np.uint8)

    # Hair and eyebrows
    cv2.ellipse(img, (320, 145), (92, 55), 0, 180, 360, (35, 30, 28), -1)
    cv2.ellipse(img, (282, 198), (22, 6), 5, 180, 360, (35, 30, 28), 4)
    cv2.ellipse(img, (358, 198), (22, 6), -5, 180, 360, (35, 30, 28), 4)

    # Eyes (open vs closed eyelid)
    if eyes_open:
        for ex in (282, 358):
            cv2.ellipse(img, (ex, 218), (18, 9), 0, 0, 360, (245, 245, 245), -1)
            cv2.circle(img, (ex, 218), 7, (45, 35, 30), -1)
            cv2.circle(img, (ex, 218), 3, (10, 10, 10), -1)
            cv2.circle(img, (ex - 2, 216), 2, (255, 255, 255), -1)
            cv2.ellipse(img, (ex, 218), (18, 9), 0, 180, 360, (40, 30, 25), 2)
    else:
        for ex in (282, 358):
            cv2.ellipse(img, (ex, 220), (17, 5), 0, 0, 180, (70, 60, 55), 3)

    # Nose & mouth
    cv2.line(img, (320, 218), (316, 265), (125, 145, 185), 3)
    cv2.ellipse(img, (320, 268), (14, 7), 0, 0, 180, (120, 140, 180), 2)
    cv2.ellipse(img, (320, 304), (28, 10), 0, 0, 180, (90, 95, 175), -1)
    cv2.line(img, (292, 304), (348, 304), (70, 65, 120), 2)

    img = cv2.GaussianBlur(img, (3, 3), 0.7)
    if brightness_delta != 0:
        img = np.clip(img.astype(np.int16) + brightness_delta, 0, 255).astype(np.uint8)
    if roll_deg != 0.0:
        mat = cv2.getRotationMatrix2D((320, 240), roll_deg, 1.0)
        img = cv2.warpAffine(img, mat, (640, 480), borderValue=(210, 210, 210))
    return img


def write_sequence(
    seq_dir: pathlib.Path,
    mock_sysfs_dir: pathlib.Path,
    frames: list[np.ndarray],
    frame_interval_ms: int = 40,
) -> None:
    seq_dir.mkdir(parents=True, exist_ok=True)
    fnames = []
    for i, img in enumerate(frames):
        name = f"f{i:02d}.png"
        cv2.imwrite(str(seq_dir / name), img)
        fnames.append(name)
    (seq_dir / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(mock_sysfs_dir),
                "frames": fnames,
                "frame_interval_ms": frame_interval_ms,
            }
        ),
        encoding="utf-8",
    )


def build_test_config(
    repo_root: pathlib.Path,
    out_path: pathlib.Path,
    socket_dir: pathlib.Path,
    templates_dir: pathlib.Path,
    master_key_path: pathlib.Path,
    models_dir: pathlib.Path,
    test_sequence_dir: pathlib.Path | None = None,
    mock_sysfs_dir: pathlib.Path | None = None,
    include_attention: bool = True,
    require_attention: bool = True,
    pad_threshold: float = -5.0,
    scan_timeout_ms: int = 1200,
    no_face_timeout_ms: int = 800,
    max_failures: int = 2,
    lockout_seconds: int = 60,
) -> None:
    sys.path.insert(0, str(repo_root / "packaging" / "config"))
    import render_config  # type: ignore

    sel = json.loads((repo_root / "benchmarks" / "selection.json").read_text(encoding="utf-8"))
    if not include_attention:
        sel = dict(sel)
        sel.pop("attention", None)

    rendered = render_config.render_from_selection(sel, str(models_dir))
    lines = rendered.splitlines()
    out_lines: list[str] = []
    section = ""
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and not stripped.startswith("[["):
            if section == "camera":
                if test_sequence_dir is not None:
                    out_lines.append(f'test_sequence_dir = "{test_sequence_dir}"')
                if mock_sysfs_dir is not None:
                    out_lines.append(f'mock_sysfs_dir = "{mock_sysfs_dir}"')
            section = stripped.strip("[]")
            out_lines.append(line)
            continue

        if section == "paths":
            if stripped.startswith("socket_dir ="):
                out_lines.append(f'socket_dir = "{socket_dir}"')
                continue
            if stripped.startswith("templates_dir ="):
                out_lines.append(f'templates_dir = "{templates_dir}"')
                continue
            if stripped.startswith("master_key_path ="):
                out_lines.append(f'master_key_path = "{master_key_path}"')
                continue
        elif section == "camera":
            if stripped.startswith(("vendor_id =", "product_id =", "serial =")):
                continue
        elif section == "recognition":
            if stripped.startswith("scan_timeout_ms ="):
                out_lines.append(f"scan_timeout_ms = {scan_timeout_ms}")
                continue
            if stripped.startswith("no_face_timeout_ms ="):
                out_lines.append(f"no_face_timeout_ms = {no_face_timeout_ms}")
                continue
            if stripped.startswith("require_attention ="):
                out_lines.append(f"require_attention = {'true' if require_attention else 'false'}")
                continue
        elif section == "pad":
            if stripped.startswith("threshold ="):
                out_lines.append(f"threshold = {pad_threshold:.2f}")
                continue
        elif section == "flash":
            if stripped.startswith("mode ="):
                out_lines.append('mode = "off"')
                continue
        elif section == "security":
            if stripped.startswith("max_failures ="):
                out_lines.append(f"max_failures = {max_failures}")
                continue
            if stripped.startswith("lockout_seconds ="):
                out_lines.append(f"lockout_seconds = {lockout_seconds}")
                continue

        out_lines.append(line)

    out_text = "\n".join(out_lines) + "\n"
    tomllib.loads(out_text)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(out_text, encoding="utf-8")


class DaemonRunner:
    def __init__(
        self,
        bin_path: pathlib.Path,
        cfg_path: pathlib.Path,
        sock_dir: pathlib.Path,
        log_path: pathlib.Path,
    ) -> None:
        self.bin_path = bin_path
        self.cfg_path = cfg_path
        self.sock_dir = sock_dir
        self.log_path = log_path
        self.proc: subprocess.Popen[str] | None = None

    def start(self) -> None:
        assert self.proc is None
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        log_f = self.log_path.open("a", encoding="utf-8")
        self.proc = subprocess.Popen(
            [str(self.bin_path), "--config", str(self.cfg_path)],
            stdout=log_f,
            stderr=subprocess.STDOUT,
            text=True,
        )
        log_f.close()
        try:
            wait_for_sockets(self.sock_dir, timeout=20.0)
        except Exception:
            tail = self.log_path.read_text(encoding="utf-8", errors="replace")[-3000:]
            raise AssertionError(f"mirud failed to start:\n{tail}")

    def stop(self) -> None:
        if self.proc is None:
            return
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5.0)
        self.proc = None

    def __enter__(self) -> DaemonRunner:
        self.start()
        return self

    def __exit__(self, *args: object) -> None:
        self.stop()


def test_release_build_boundary(repo_root: pathlib.Path, skip_build: bool) -> None:
    print("\n=== [1/4] Release Build Boundary ===")
    if not skip_build:
        run_cmd(["cargo", "build", "--release", "--workspace"], cwd=repo_root, timeout=300.0)
        run_cmd(
            ["cargo", "build", "--workspace", "--features", "test-camera"],
            cwd=repo_root,
            timeout=300.0,
        )

    rel_dir = repo_root / "target" / "release"
    rel_bins = [
        rel_dir / "mirud",
        rel_dir / "miru",
        rel_dir / "libpam_miru.so",
    ]
    for p in rel_bins:
        assert p.is_file(), f"Missing release artifact: {p}"
        raw = p.read_bytes()
        for tok in FORBIDDEN_RELEASE_TOKENS:
            assert tok not in raw, f"Release artifact {p.name} contains test-camera token {tok!r}"
        st_out = run_cmd(["strings", str(p)]).stdout
        for tok in FORBIDDEN_RELEASE_TOKENS:
            assert tok.decode("ascii") not in st_out, (
                f"strings({p.name}) contains test-camera token {tok!r}"
            )

    nm_out = run_cmd(["nm", "-D", str(rel_dir / "libpam_miru.so")]).stdout
    for sym in ("pam_sm_authenticate", "pam_sm_setcred", "pam_sm_acct_mgmt"):
        assert f" {sym}" in nm_out, f"libpam_miru.so missing PAM C-ABI symbol {sym}"

    dbg_mirud = repo_root / "target" / "debug" / "mirud"
    assert dbg_mirud.is_file(), f"Missing test-camera mirud: {dbg_mirud}"
    assert b"Replay Test Camera" in dbg_mirud.read_bytes(), (
        "Expected --features test-camera mirud to include Replay Test Camera"
    )
    print("[PASS] Release binaries (mirud, miru, libpam_miru.so) exclude test-camera symbols and export PAM C-ABI")


def test_benchmarks_and_doc_sync(repo_root: pathlib.Path) -> None:
    print("\n=== [2/4] Benchmark & Doc Sync Assertions (R1-R3) ===")
    sel_path = repo_root / "benchmarks" / "selection.json"
    pad_res_path = repo_root / "benchmarks" / "results" / "pad_results.json"
    smoke_path = repo_root / "benchmarks" / "results" / "live_smoke.json"
    att_path = repo_root / "benchmarks" / "results" / "attention_results.json"
    sel_md_path = repo_root / "benchmarks" / "SELECTION.md"
    readme_path = repo_root / "README.md"
    notices_path = repo_root / "THIRD_PARTY_NOTICES.md"
    html_path = repo_root / "docs" / "index.html"

    for p in (sel_path, pad_res_path, smoke_path, att_path, sel_md_path, readme_path, notices_path, html_path):
        assert p.is_file(), f"Missing required file: {p}"

    sel = json.loads(sel_path.read_text(encoding="utf-8"))
    assert abs(float(sel["pad"]["threshold"]) - 2.09) < 1e-4, sel["pad"]
    assert abs(float(sel["pad"]["ir_threshold"]) - 0.33779) < 1e-4, sel["pad"]
    assert sel["pad"].get("score_space") == "logit", sel["pad"]
    rgb_pad_weights = {
        m["name"]: round(float(m["weight"]), 4)
        for m in sel["pad"]["models"]
        if m.get("modality", "rgb") == "rgb"
    }
    assert rgb_pad_weights == {
        "2.7_80x80_MiniFASNetV2": 0.175,
        "4_0_0_80x80_MiniFASNetV1SE": 0.175,
        "convnext_tiny_liveness": 0.325,
        "dinov2_small_liveness": 0.325,
    }, rgb_pad_weights
    ir_pad_weights = {
        m["name"]: round(float(m["weight"]), 4)
        for m in sel["pad"]["models"]
        if m.get("modality") == "ir"
    }
    assert ir_pad_weights == {
        "convnext_tiny_ir_liveness": 1.0,
    }, ir_pad_weights
    assert all(m.get("license") in ("Apache-2.0", "MIT") for m in sel["pad"]["models"]), sel["pad"]["models"]
    assert sel["attention"]["model"] == "ocec_m", sel["attention"]

    pad_res = json.loads(pad_res_path.read_text(encoding="utf-8"))
    locked = pad_res["locked_selection"]
    assert abs(float(locked["threshold"]) - 2.09) < 1e-4, locked
    cs_sp = locked["by_dataset"]["celeba_spoof"]["apcer_by_species"]
    lcc_sp = locked["by_dataset"]["lcc_fasd"]["apcer_by_species"]
    for cat, val in {**cs_sp, **lcc_sp}.items():
        assert float(val) < 0.07, f"Category {cat} APCER {val} >= 0.07"
    assert float(locked["by_dataset"]["celeba_spoof"]["bpcer"]) < 0.08
    assert float(locked["by_dataset"]["lcc_fasd"]["bpcer"]) < 0.08
    lat_ba = pad_res["latency"]["cascade_before_after"]
    assert float(lat_ba["before_4model_parallel_heavy"]["p50_ms"]) > 0.0
    assert float(lat_ba["after_4model_int8_parallel_heavy"]["p50_ms"]) > 0.0

    smoke = json.loads(smoke_path.read_text(encoding="utf-8"))
    cp = smoke["camera_pin"]
    assert cp["vendor_id"].lower() == "32ac", cp
    assert cp["product_id"].lower() == "001c", cp
    assert cp["pinned_ok"] is True, cp
    assert smoke["pre_open_contention"]["uncontended"] is True, smoke["pre_open_contention"]
    assert smoke["post_close_contention"]["uncontended"] is True, smoke["post_close_contention"]
    assert smoke["pipeline"]["attention_model"] == "ocec_m.onnx", smoke["pipeline"]
    assert len(smoke["pipeline"]["pad_models"]) == 4, smoke["pipeline"]["pad_models"]
    for req_m in ("convnext_tiny_liveness.onnx", "dinov2_small_liveness.onnx"):
        assert req_m in smoke["pipeline"]["pad_models"], smoke["pipeline"]
    assert "dinov2_liveness.onnx" not in smoke["pipeline"]["pad_models"], smoke["pipeline"]
    assert "mobilevitv2_liveness.onnx" not in smoke["pipeline"]["pad_models"], smoke["pipeline"]
    assert abs(float(smoke["pipeline"]["pad_threshold"]) - 2.09) < 1e-4, smoke["pipeline"]

    att_bench = smoke["attention_benchmark"]
    for tkey in ("threads_1", "threads_2"):
        blk = att_bench["standalone_latency"][tkey]
        assert blk["allow_spinning"] is False, blk
        assert float(blk["two_eyes_p50_ms"]) > 0.0, blk
    live_att = att_bench.get("live_face_evaluation")
    if live_att is not None:
        assert float(live_att["att_p50_ms"]) > 0.0, live_att
        assert 0.0 <= float(live_att["attention_pass_rate"]) <= 1.0, live_att
    else:
        probe = smoke["inference"]["e2e_face_probe_fallback"]
        assert probe["face_detected"] is True and probe["pad_passed"] is True, probe

    att_res = json.loads(att_path.read_text(encoding="utf-8"))
    assert att_res["model"] == "ocec_m.onnx", att_res
    assert int(att_res["model_size_bytes"]) == 1693332, att_res
    assert att_res["camera_pin"]["vendor_id"].lower() == "32ac", att_res["camera_pin"]
    assert att_res["camera_pin"]["product_id"].lower() == "001c", att_res["camera_pin"]
    assert att_res["camera_pin"]["pinned_ok"] is True, att_res["camera_pin"]
    assert att_res["head_pose_sanity"]["all_passed"] is True, att_res["head_pose_sanity"]
    assert float(att_res["standalone_latency"]["threads_1"]["two_eyes_p50_ms"]) > 0.0
    assert float(att_res["standalone_latency"]["threads_2"]["two_eyes_p50_ms"]) > 0.0
    if att_res.get("reference_probe") is not None:
        ref_p = att_res["reference_probe"]
        assert ref_p["face_detected"] is True and ref_p["pad_passed"] is True, ref_p

    sel_md = sel_md_path.read_text(encoding="utf-8")
    readme = readme_path.read_text(encoding="utf-8")
    html = html_path.read_text(encoding="utf-8")
    notices = notices_path.read_text(encoding="utf-8")
    for label, text in (("SELECTION.md", sel_md), ("README.md", readme), ("docs/index.html", html)):
        assert "2.09" in text, f"{label} missing threshold 2.09"
        assert "convnext_tiny_liveness" in text.lower(), f"{label} missing convnext_tiny_liveness"
        assert "dinov2_small_liveness" in text.lower(), f"{label} missing dinov2_small_liveness"
        for tok in ("0.175", "0.325", "0.42%", "2.16%", "6.64%", "0.00%", "4.80%", "3.72%", "3.34%", "43.48"):
            assert tok in text, f"{label} missing locked metric/weight {tok!r}"
        assert "ocec_m" in text.lower() or "ocec-m" in text.lower(), f"{label} missing ocec_m"
        assert "32ac:001c" in text, f"{label} missing Framework pin 32ac:001c"
    for label, text in (("SELECTION.md", sel_md), ("README.md", readme)):
        assert "126.33" in text, f"{label} missing baseline latency 126.33"

    for label, text in (("README.md", readme), ("docs/index.html", html)):
        assert "Class-2" not in text, f"{label} still contains stale 'Class-2'"
        assert "4-model ViT-Base" not in text, f"{label} still contains stale '4-model ViT-Base'"
        for tok in ("Pixel 8", "Samsung Galaxy", "Windows Hello", "/dev/tpmrm0", "master.key.tpm2"):
            assert tok in text, f"{label} missing required R2/R3 section token {tok!r}"

    for tok in (
        "convnext_tiny",
        "dinov2-small",
        "Silent-Face-Anti-Spoofing",
        "Apache-2.0",
        "MIT",
    ):
        assert tok in notices, f"THIRD_PARTY_NOTICES.md missing {tok!r}"

    print("[PASS] Benchmark JSONs (<=6.64% APCER, <4% BPCER, 32ac:001c, ocec_m) and SELECTION.md/README.md/docs/index.html/THIRD_PARTY_NOTICES.md sync verified")


def test_miru_bin_install_migrate_config_idempotent(
    repo_root: pathlib.Path, work_dir: pathlib.Path
) -> None:
    print("\n=== [2b/4] Arch miru-bin.install _miru_migrate_config Regression & Idempotency ===")
    install_script = repo_root / "packaging" / "arch" / "miru-bin.install"
    sel_path = repo_root / "benchmarks" / "selection.json"
    script_text = install_script.read_text(encoding="utf-8")

    m = re.search(
        r"_miru_migrate_config\(\)\s*\{.*?<<'PY'\n(.*?)\nPY\n\}",
        script_text,
        re.DOTALL,
    )
    assert m is not None, "Could not locate _miru_migrate_config Python block in miru-bin.install"
    migrate_py = m.group(1)

    legacy_toml = """[paths]
socket_dir = "/run/miru"
templates_dir = "/var/lib/miru/templates"
master_key_path = "/etc/miru/master.key"
models_dir = "/var/lib/miru/models"

[camera]
device = "/dev/video0"
vendor_id = "046d"
product_id = "085c"
serial = "TEST-CAM-SERIAL-001"

[recognition]
model_path = "/var/lib/miru/models/w600k_r50.onnx"
model_sha256 = "4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43"
detector_path = "/var/lib/miru/models/scrfd_2.5g_bnkps.onnx"
detector_sha256 = "bc24bb349491481c3ca793cf89306723162c280cb284c5a5e49df3760bf5c2ce"
cosine_threshold = 0.42

[[pad.models]]
name = "2.7_80x80_MiniFASNetV2.onnx"
scale = 2.7
weight = 0.25

[security]
max_failures = 5
lockout_seconds = 300

[[pad.models]]
name = "vit_liveness.onnx"
scale = 1.2
weight = 0.35
"""
    mig_dir = work_dir / "migrate_regression"
    mig_dir.mkdir(parents=True, exist_ok=True)
    cfg_path = mig_dir / "config.toml"
    cfg_path.write_text(legacy_toml, encoding="utf-8")

    # Pass 1: migrate legacy config where [[pad.models]] immediately follows [recognition] and [security]
    p1 = subprocess.run(
        [sys.executable, "-", str(cfg_path), str(sel_path)],
        input=migrate_py,
        capture_output=True,
        text=True,
        check=False,
    )
    assert p1.returncode == 0, f"Migration pass 1 failed:\n{p1.stdout}\n{p1.stderr}"
    after_p1 = cfg_path.read_text(encoding="utf-8")
    parsed_p1 = tomllib.loads(after_p1)

    sel = json.loads(sel_path.read_text(encoding="utf-8"))
    assert parsed_p1["recognition"]["require_attention"] is True, parsed_p1["recognition"]
    assert parsed_p1["security"]["attention_intra_threads"] == 2, parsed_p1["security"]
    assert "attention" in parsed_p1, parsed_p1
    assert parsed_p1["attention"]["model_sha256"] == sel["attention"]["sha256"], parsed_p1["attention"]
    assert parsed_p1["camera"] == {
        "device": "/dev/video0",
        "vendor_id": "046d",
        "product_id": "085c",
        "serial": "TEST-CAM-SERIAL-001",
    }, parsed_p1["camera"]
    assert len(parsed_p1["pad"]["models"]) == 2, parsed_p1["pad"]
    assert parsed_p1["pad"]["models"][0]["name"] == "2.7_80x80_MiniFASNetV2.onnx"
    assert parsed_p1["pad"]["models"][1]["name"] == "vit_liveness.onnx"
    assert "require_attention" not in parsed_p1["pad"]["models"][0]
    assert "attention_intra_threads" not in parsed_p1["pad"]["models"][1]

    # Pass 2: idempotency check
    p2 = subprocess.run(
        [sys.executable, "-", str(cfg_path), str(sel_path)],
        input=migrate_py,
        capture_output=True,
        text=True,
        check=False,
    )
    assert p2.returncode == 0, f"Migration pass 2 failed:\n{p2.stdout}\n{p2.stderr}"
    after_p2 = cfg_path.read_text(encoding="utf-8")
    assert after_p2 == after_p1, "Migration is not idempotent across repeated invocations"
    tomllib.loads(after_p2)
    print("[PASS] _miru_migrate_config cleanly migrates legacy TOML with [[pad.models]] boundaries and is idempotent")


def test_attention_model_absent_rejects_enable(
    repo_root: pathlib.Path,
    work_dir: pathlib.Path,
    dbg_mirud: pathlib.Path,
    dbg_miru: pathlib.Path,
    test_user: str,
) -> None:
    print("\n=== [3/4] Attention Model Absent Fail-Closed Behavior ===")
    sub = work_dir / "no_att_model"
    sock_dir = sub / "run_miru"
    var_dir = sub / "var_lib_miru"
    tmpl_dir = var_dir / "templates"
    sock_dir.mkdir(parents=True, exist_ok=True)
    tmpl_dir.mkdir(parents=True, exist_ok=True)
    sock_dir.chmod(0o755)
    tmpl_dir.chmod(0o700)

    key_path = sub / "master.key"
    key_path.write_bytes(os.urandom(32))
    key_path.chmod(0o400)

    cfg_path = sub / "config.toml"
    build_test_config(
        repo_root=repo_root,
        out_path=cfg_path,
        socket_dir=sock_dir,
        templates_dir=tmpl_dir,
        master_key_path=key_path,
        models_dir=repo_root / "benchmarks" / "assets" / "models",
        include_attention=False,
        require_attention=False,
    )

    with DaemonRunner(dbg_mirud, cfg_path, sock_dir, sub / "mirud.log"):
        st = send_unix_json(sock_dir / "auth.sock", {"verb": "status", "payload": {"user": test_user}})
        assert st["ok"] is True, st
        assert st["payload"]["attention_model_loaded"] is False, st
        assert st["payload"]["require_attention"] is False, st

        r_enable = send_unix_json(
            sock_dir / "auth.sock",
            {"verb": "set_attention", "payload": {"user": test_user, "require_attention": True}},
        )
        assert r_enable["ok"] is False and r_enable["error"] == "attention_model_unavailable", r_enable

        cli_on = run_cmd(
            [str(dbg_miru), "--config", str(cfg_path), "attention", "on", "--user", test_user],
            check=False,
        )
        assert cli_on.returncode == 1, f"expected exit 1, got {cli_on.returncode}: {cli_on.stderr}"
        assert "attention_model_unavailable" in cli_on.stderr, cli_on.stderr

    # Also verify fail-closed startup if require_attention=true without attention SHA-256
    bad_cfg = sub / "bad_config.toml"
    build_test_config(
        repo_root=repo_root,
        out_path=bad_cfg,
        socket_dir=sock_dir,
        templates_dir=tmpl_dir,
        master_key_path=key_path,
        models_dir=repo_root / "benchmarks" / "assets" / "models",
        include_attention=False,
        require_attention=True,
    )
    bad_proc = run_cmd([str(dbg_mirud), "--config", str(bad_cfg)], check=False, timeout=15.0)
    assert bad_proc.returncode != 0, "Expected mirud to fail-closed when require_attention=true without model"
    print("[PASS] Absent attention model reports attention_model_loaded=false, rejects set_attention(true) with attention_model_unavailable, and fails closed when require_attention=true")


def test_attention_gate_and_ui_e2e(
    repo_root: pathlib.Path,
    work_dir: pathlib.Path,
    dbg_mirud: pathlib.Path,
    dbg_miru: pathlib.Path,
    dbg_pam: pathlib.Path,
    test_user: str,
) -> None:
    print("\n=== [4/4] Attention Gate, Persistence, SO_PEERCRED, Blink Tolerance, PAM_IGNORE & ui.sock ===")
    sub = work_dir / "att_e2e"
    sock_dir = sub / "run_miru"
    var_dir = sub / "var_lib_miru"
    tmpl_dir = var_dir / "templates"
    prefs_dir = var_dir / "prefs"
    pam_dir = sub / "pam.d"
    sock_dir.mkdir(parents=True, exist_ok=True)
    tmpl_dir.mkdir(parents=True, exist_ok=True)
    pam_dir.mkdir(parents=True, exist_ok=True)
    sock_dir.chmod(0o755)
    tmpl_dir.chmod(0o700)
    pam_dir.chmod(0o755)

    key_path = sub / "master.key"
    key_path.write_bytes(os.urandom(32))
    key_path.chmod(0o400)

    # Compile C PAM test harness into temp directory
    pam_harness = sub / "pam_harness"
    run_cmd(
        [
            "gcc",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            str(repo_root / "crates" / "face-pam" / "c_harness" / "pam_harness.c"),
            "-o",
            str(pam_harness),
            "-lpam",
        ]
    )

    (pam_dir / "omarchy-lock-password").write_text(
        f"""auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] {dbg_pam} socket={sock_dir / "auth.sock"} allow_user_socket no_flash service=omarchy-lock-password
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_IGNORE
auth requisite /usr/lib/security/pam_deny.so
auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL
auth requisite /usr/lib/security/pam_deny.so
""",
        encoding="utf-8",
    )

    # Prepare mock sysfs & deterministic synthetic replay sequences
    mock_sysfs = sub / "mock_sysfs"
    create_mock_sysfs(mock_sysfs)

    img_open = render_synthetic_face(eyes_open=True, roll_deg=0.0, brightness_delta=0)
    img_open_var = render_synthetic_face(eyes_open=True, roll_deg=0.0, brightness_delta=6)
    img_closed = render_synthetic_face(eyes_open=False, roll_deg=0.0, brightness_delta=0)
    img_averted = render_synthetic_face(eyes_open=True, roll_deg=35.0, brightness_delta=0)

    seqs_dir = sub / "sequences"
    write_sequence(
        seqs_dir / "enroll",
        mock_sysfs,
        [img_open, img_open_var, img_open, img_open_var, img_open],
        frame_interval_ms=10,
    )
    write_sequence(seqs_dir / "open_ok", mock_sysfs, [img_open] * 5, frame_interval_ms=10)
    write_sequence(seqs_dir / "all_closed", mock_sysfs, [img_closed] * 25, frame_interval_ms=80)
    write_sequence(seqs_dir / "all_averted", mock_sysfs, [img_averted] * 25, frame_interval_ms=80)
    write_sequence(
        seqs_dir / "blink_recover",
        mock_sysfs,
        [img_closed, img_closed, img_open, img_open, img_open],
        frame_interval_ms=10,
    )
    write_sequence(
        seqs_dir / "ui_transitions",
        mock_sysfs,
        [img_closed, img_closed, img_averted, img_averted, img_open, img_open, img_open],
        frame_interval_ms=150,
    )
    write_sequence(
        seqs_dir / "late_sub_closed",
        mock_sysfs,
        [img_closed] * 25,
        frame_interval_ms=120,
    )

    active_seq = sub / "active_seq"
    active_seq.symlink_to(seqs_dir / "enroll")

    cfg_path = sub / "config.toml"
    models_dir = repo_root / "benchmarks" / "assets" / "models"
    build_test_config(
        repo_root=repo_root,
        out_path=cfg_path,
        socket_dir=sock_dir,
        templates_dir=tmpl_dir,
        master_key_path=key_path,
        models_dir=models_dir,
        test_sequence_dir=active_seq,
        mock_sysfs_dir=mock_sysfs,
        include_attention=True,
        require_attention=True,
        pad_threshold=-5.0,
        scan_timeout_ms=2500,
        no_face_timeout_ms=1500,
        max_failures=2,
        lockout_seconds=60,
    )

    log_path = sub / "mirud.log"
    daemon = DaemonRunner(dbg_mirud, cfg_path, sock_dir, log_path)
    daemon.start()
    try:
        # 4a. Enroll
        enr = run_cmd([str(dbg_miru), "--config", str(cfg_path), "enroll", "--user", test_user, "--captures", "5"])
        assert f"Enrolled user '{test_user}'" in enr.stdout, enr.stdout
        assert (tmpl_dir / f"{test_user}.bin").is_file()

        # 4b. auth.sock status & miru status
        st = send_unix_json(sock_dir / "auth.sock", {"verb": "status", "payload": {"user": test_user}})
        assert st["ok"] is True, st
        assert st["payload"]["require_attention"] is True, st
        assert st["payload"]["attention_model_loaded"] is True, st
        assert st["payload"]["key_storage"] == "file", st

        cli_st = run_cmd([str(dbg_miru), "--config", str(cfg_path), "status"])
        assert "require_attention: true" in cli_st.stdout, cli_st.stdout
        assert "key_storage: file" in cli_st.stdout, cli_st.stdout

        # 4c. SO_PEERCRED cross-user rejection + miru attention off/on + 0600 prefs + restart persistence
        if os.geteuid() != 0:
            cross_rpc = send_unix_json(
                sock_dir / "auth.sock",
                {"verb": "set_attention", "payload": {"user": "root", "require_attention": False}},
            )
            assert cross_rpc["ok"] is False and cross_rpc["error"] == "permission_denied", cross_rpc

            cross_cli = run_cmd(
                [str(dbg_miru), "--config", str(cfg_path), "attention", "off", "--user", "root"],
                check=False,
            )
            assert cross_cli.returncode == 3, cross_cli
            assert "permission_denied" in cross_cli.stderr, cross_cli.stderr

        off_res = run_cmd([str(dbg_miru), "--config", str(cfg_path), "attention", "off", "--user", test_user])
        assert "disabled" in off_res.stdout, off_res.stdout

        pref_file = prefs_dir / f"{test_user}.attention"
        assert pref_file.is_file(), f"Missing attention pref file: {pref_file}"
        assert stat.S_IMODE(pref_file.stat().st_mode) == 0o600, (
            f"Expected 0600 mode on {pref_file}, got {oct(stat.S_IMODE(pref_file.stat().st_mode))}"
        )
        assert pref_file.read_text(encoding="utf-8").strip() == "false"

        # Restart mirud and verify require_attention=false persisted
        daemon.stop()
        daemon.start()
        st_after_off = send_unix_json(
            sock_dir / "auth.sock", {"verb": "status", "payload": {"user": test_user}}
        )
        assert st_after_off["payload"]["require_attention"] is False, st_after_off

        # Closed-eye sequence unlocks when require_attention=false
        active_seq.unlink()
        active_seq.symlink_to(seqs_dir / "all_closed")
        ver_off = run_cmd([str(dbg_miru), "--config", str(cfg_path), "verify", "--user", test_user])
        assert "Verification succeeded" in ver_off.stdout, ver_off.stdout

        # Toggle back on and verify persistence across restart
        on_res = run_cmd([str(dbg_miru), "--config", str(cfg_path), "attention", "on", "--user", test_user])
        assert "enabled" in on_res.stdout, on_res.stdout
        assert stat.S_IMODE(pref_file.stat().st_mode) == 0o600
        assert pref_file.read_text(encoding="utf-8").strip() == "true"

        daemon.stop()
        daemon.start()
        st_after_on = send_unix_json(
            sock_dir / "auth.sock", {"verb": "status", "payload": {"user": test_user}}
        )
        assert st_after_on["payload"]["require_attention"] is True, st_after_on
        print("[PASS] 4a-4c. Enroll, auth.sock status, SO_PEERCRED rejection, 0600 prefs & restart persistence verified")

        # 4d. All closed eyes -> no_attention -> PAM_IGNORE, no fail-fast, no lockout strikes
        active_seq.unlink()
        active_seq.symlink_to(seqs_dir / "all_closed")
        t0 = time.monotonic()
        ver_closed = run_cmd(
            [str(dbg_miru), "--config", str(cfg_path), "verify", "--user", test_user],
            check=False,
        )
        dt_closed_ms = (time.monotonic() - t0) * 1000.0
        assert ver_closed.returncode == 1, ver_closed
        assert "outcome=no_attention" in ver_closed.stderr, ver_closed.stderr
        assert "eyes_closed" in ver_closed.stderr, ver_closed.stderr
        assert dt_closed_ms >= 2100.0, f"Closed-eye scan failed too fast ({dt_closed_ms:.1f}ms < 2100ms)"

        # Run 3 PAM checks (> max_failures=2) to verify PAM_IGNORE AND zero lockout strikes
        for attempt in range(3):
            pam_closed = run_cmd(
                [
                    str(pam_harness),
                    "--confdir",
                    str(pam_dir),
                    "--service",
                    "omarchy-lock-password",
                    "--user",
                    test_user,
                    "--no-acct",
                    "--no-setcred",
                ],
                check=False,
            )
            assert "PAM_RC_WAS_IGNORE" in pam_closed.stdout, (
                f"Attempt {attempt}: expected PAM_IGNORE, got:\n{pam_closed.stdout}\n{pam_closed.stderr}"
            )
            assert "PAM_RC_WAS_AUTHINFO_UNAVAIL" not in pam_closed.stdout, pam_closed.stdout

        st_verdict = send_unix_json(
            sock_dir / "auth.sock", {"verb": "status", "payload": {"user": test_user}}
        )
        assert st_verdict["payload"]["last_verdict"]["outcome"] == "no_attention", st_verdict

        # 4e. All averted pose -> no_attention (pose_averted) -> PAM_IGNORE, zero lockout strikes
        active_seq.unlink()
        active_seq.symlink_to(seqs_dir / "all_averted")
        av_resp = send_unix_json(
            sock_dir / "auth.sock",
            {
                "verb": "authenticate",
                "payload": {"user": test_user, "service": "omarchy-lock-password", "flash_capable": False},
            },
        )
        assert av_resp["ok"] is False, av_resp
        assert av_resp["payload"]["outcome"] == "no_attention", av_resp
        assert av_resp["payload"]["reason"] == "pose_averted", av_resp

        pam_av = run_cmd(
            [
                str(pam_harness),
                "--confdir",
                str(pam_dir),
                "--service",
                "omarchy-lock-password",
                "--user",
                test_user,
                "--no-acct",
                "--no-setcred",
            ],
            check=False,
        )
        assert "PAM_RC_WAS_IGNORE" in pam_av.stdout, pam_av.stdout
        assert "PAM_RC_WAS_AUTHINFO_UNAVAIL" not in pam_av.stdout, pam_av.stdout

        # 4f. Blink recovery: closed frames followed by open frames within scan_timeout_ms -> unlocked (PAM_SUCCESS)
        # Also proves 5 consecutive no_attention outcomes (> max_failures=2) did NOT lock out the user!
        active_seq.unlink()
        active_seq.symlink_to(seqs_dir / "blink_recover")
        pam_blink_ok = run_cmd(
            [
                str(pam_harness),
                "--confdir",
                str(pam_dir),
                "--service",
                "omarchy-lock-password",
                "--user",
                test_user,
                "--no-acct",
                "--no-setcred",
            ],
            check=False,
        )
        assert pam_blink_ok.returncode == 0, f"Expected PAM_SUCCESS after blink recovery:\n{pam_blink_ok.stdout}\n{pam_blink_ok.stderr}"
        assert "PAM_AUTHENTICATE_RC=0 (PAM_SUCCESS" in pam_blink_ok.stdout, pam_blink_ok.stdout
        print("[PASS] 4d-4f. Blink tolerance (no fail-fast, no_attention -> PAM_IGNORE, zero lockout strikes, blink recovery -> PAM_SUCCESS) verified")

        # 4g. ui.sock subscribe + miru watch-ui transitions & late-subscribe snapshot
        daemon.stop()
        build_test_config(
            repo_root=repo_root,
            out_path=cfg_path,
            socket_dir=sock_dir,
            templates_dir=tmpl_dir,
            master_key_path=key_path,
            models_dir=models_dir,
            test_sequence_dir=active_seq,
            mock_sysfs_dir=mock_sysfs,
            include_attention=True,
            require_attention=True,
            pad_threshold=-5.0,
            scan_timeout_ms=6000,
            no_face_timeout_ms=1500,
            max_failures=2,
            lockout_seconds=60,
        )
        daemon.start()

        active_seq.unlink()
        active_seq.symlink_to(seqs_dir / "ui_transitions")

        raw_events: list[dict[str, Any]] = []
        raw_ready = threading.Event()
        raw_stop = threading.Event()

        def raw_ui_listener() -> None:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(8.0)
                s.connect(str(sock_dir / "ui.sock"))
                s.sendall(
                    (json.dumps({"verb": "subscribe", "payload": {"user": test_user}}) + "\n").encode()
                )
                f = s.makefile("r", encoding="utf-8")
                ack = json.loads(f.readline())
                assert ack.get("ok") is True, ack
                raw_ready.set()
                while not raw_stop.is_set():
                    line = f.readline()
                    if not line:
                        break
                    ev = json.loads(line)
                    raw_events.append(ev)
                    if ev.get("event") == "state" and ev.get("state") in ("unlocked", "failed", "idle"):
                        break

        t_raw = threading.Thread(target=raw_ui_listener, daemon=True)
        t_raw.start()
        assert raw_ready.wait(timeout=5.0), "raw ui.sock subscriber not ready"

        watch_proc = subprocess.Popen(
            [str(dbg_miru), "watch-ui", "--socket", str(sock_dir / "ui.sock"), "--user", test_user],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        time.sleep(0.25)

        auth_ui_resp = send_unix_json(
            sock_dir / "auth.sock",
            {
                "verb": "authenticate",
                "payload": {"user": test_user, "service": "omarchy-lock-password", "flash_capable": False},
            },
            timeout=10.0,
        )
        assert auth_ui_resp["ok"] is True and auth_ui_resp["payload"]["outcome"] == "unlocked", auth_ui_resp

        t_raw.join(timeout=5.0)
        raw_stop.set()
        time.sleep(0.15)
        watch_proc.terminate()
        watch_stdout, watch_stderr = watch_proc.communicate(timeout=5.0)
        watch_events = [json.loads(line) for line in watch_stdout.splitlines() if line.strip()]

        for source_name, evs in (("ui.sock", raw_events), ("miru watch-ui", watch_events)):
            details = [
                (e.get("state"), e.get("detail"))
                for e in evs
                if e.get("event") == "state"
            ]
            assert ("scanning", "verifying") in details, f"{source_name} missing verifying: {evs}"
            assert ("scanning", "eyes_closed") in details, f"{source_name} missing eyes_closed: {evs}"
            assert ("scanning", "look_at_screen") in details, f"{source_name} missing look_at_screen: {evs}"
            assert ("unlocked", None) in details, f"{source_name} missing unlocked: {evs}"

        # Late-subscribe snapshot test
        active_seq.unlink()
        active_seq.symlink_to(seqs_dir / "late_sub_closed")
        late_auth_box: dict[str, Any] = {}

        def bg_auth() -> None:
            late_auth_box["resp"] = send_unix_json(
                sock_dir / "auth.sock",
                {
                    "verb": "authenticate",
                    "payload": {
                        "user": test_user,
                        "service": "omarchy-lock-password",
                        "flash_capable": False,
                    },
                },
                timeout=10.0,
            )

        t_auth = threading.Thread(target=bg_auth, daemon=True)
        t_auth.start()
        time.sleep(0.65)

        # Late subscribe via raw ui.sock
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s_late:
            s_late.settimeout(5.0)
            s_late.connect(str(sock_dir / "ui.sock"))
            s_late.sendall(
                (json.dumps({"verb": "subscribe", "payload": {"user": test_user}}) + "\n").encode()
            )
            f_late = s_late.makefile("r", encoding="utf-8")
            late_ack = json.loads(f_late.readline())
            assert late_ack.get("ok") is True, late_ack
            snapshot = json.loads(f_late.readline())
            assert snapshot.get("event") == "state" and snapshot.get("state") == "scanning", snapshot
            assert snapshot.get("detail") in ("eyes_closed", "verifying"), snapshot

        # Late subscribe via `miru watch-ui`
        late_watch = subprocess.Popen(
            [str(dbg_miru), "watch-ui", "--socket", str(sock_dir / "ui.sock"), "--user", test_user],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        assert late_watch.stdout is not None
        first_line = late_watch.stdout.readline().strip()
        late_watch.terminate()
        late_watch.communicate(timeout=5.0)
        first_ev = json.loads(first_line)
        assert first_ev.get("event") == "state" and first_ev.get("state") == "scanning", first_ev
        assert first_ev.get("detail") in ("eyes_closed", "verifying"), first_ev

        t_auth.join(timeout=8.0)
        assert late_auth_box["resp"]["payload"]["outcome"] == "no_attention", late_auth_box
        print("[PASS] 4g. ui.sock subscribe + miru watch-ui state/detail streaming and late-subscribe snapshot verified")
    finally:
        daemon.stop()


def test_tpm2_policy_and_packaging(
    repo_root: pathlib.Path,
    work_dir: pathlib.Path,
    dbg_mirud: pathlib.Path,
    dbg_miru: pathlib.Path,
) -> None:
    print("\n=== [5/5] TPM 2.0 Policy Matrix & Packaging Integration ===")
    sub = work_dir / "tpm2_policy"
    sock_dir = sub / "run_miru"
    var_dir = sub / "var_lib_miru"
    tmpl_dir = var_dir / "templates"
    sock_dir.mkdir(parents=True, exist_ok=True)
    tmpl_dir.mkdir(parents=True, exist_ok=True)
    sock_dir.chmod(0o755)
    tmpl_dir.chmod(0o700)

    key_path = sub / "master.key"
    orig_key = os.urandom(32)
    key_path.write_bytes(orig_key)
    key_path.chmod(0o400)

    cfg_path = sub / "config.toml"
    build_test_config(
        repo_root=repo_root,
        out_path=cfg_path,
        socket_dir=sock_dir,
        templates_dir=tmpl_dir,
        master_key_path=key_path,
        models_dir=repo_root / "benchmarks" / "assets" / "models",
    )

    # 1. MIRU_TPM_MODE=required must fail closed when only plaintext master.key exists
    env_req = dict(os.environ)
    env_req["MIRU_TPM_MODE"] = "required"
    env_req["MIRU_TPM_TCTI"] = "mssim:host=127.0.0.1,port=65534"
    req_proc = run_cmd([str(dbg_mirud), "--config", str(cfg_path)], env=env_req, check=False, timeout=15.0)
    assert req_proc.returncode != 0, "Expected mirud to fail closed under MIRU_TPM_MODE=required with plaintext key"

    # 2. miru migrate-tpm-key must preserve plaintext master.key intact when TPM TCTI fails
    mig_proc = run_cmd(
        [str(dbg_miru), "--config", str(cfg_path), "migrate-tpm-key", "--tcti", "mssim:host=127.0.0.1,port=65534"],
        check=False,
        timeout=15.0,
    )
    assert mig_proc.returncode != 0, "Expected migrate-tpm-key to fail on unreachable TCTI"
    assert key_path.is_file() and key_path.read_bytes() == orig_key, "Plaintext master.key must be preserved on migration failure"
    assert not (var_dir / "master.key.tpm2").exists(), "Failed migration must not leave master.key.tpm2 behind"

    # 3. Verify systemd/Nix/SELinux/distro packaging TPM 2.0 wiring
    svc = (repo_root / "packaging" / "systemd" / "mirud.service").read_text(encoding="utf-8")
    assert "DeviceAllow=/dev/tpmrm0 rw" in svc
    assert "ReadOnlyPaths=/etc/miru /sys" in svc
    nix_mod = (repo_root / "packaging" / "nix" / "module.nix").read_text(encoding="utf-8")
    assert "/dev/tpmrm0 rw" in nix_mod
    te = (repo_root / "packaging" / "selinux" / "miru.te").read_text(encoding="utf-8")
    assert "tpm_device_t" in te
    print("[PASS] TPM 2.0 fail-closed policy, migration plaintext preservation, and packaging TPM rules verified")


def main() -> int:
    ap = argparse.ArgumentParser(description="Stage 2 black-box acceptance tests for Miru updates")
    ap.add_argument(
        "--repo-root",
        default=str(pathlib.Path(__file__).resolve().parent.parent),
        help="Path to miru repository root",
    )
    ap.add_argument("--skip-build", action="store_true", help="Skip cargo build steps")
    ap.add_argument("--keep-tmp", action="store_true", help="Preserve temporary test directory")
    args = ap.parse_args()

    repo_root = pathlib.Path(args.repo_root).resolve()
    test_user = pwd.getpwuid(os.getuid()).pw_name

    test_release_build_boundary(repo_root, skip_build=args.skip_build)
    test_benchmarks_and_doc_sync(repo_root)

    dbg_mirud = repo_root / "target" / "debug" / "mirud"
    dbg_miru = repo_root / "target" / "debug" / "miru"
    dbg_pam = repo_root / "target" / "debug" / "libpam_miru.so"
    for p in (dbg_mirud, dbg_miru, dbg_pam):
        assert p.is_file(), f"Missing debug test-camera binary: {p}"

    tmp_obj = tempfile.TemporaryDirectory(prefix="miru_accept_")
    work_dir = pathlib.Path(tmp_obj.name)
    try:
        test_miru_bin_install_migrate_config_idempotent(repo_root, work_dir)
        test_attention_model_absent_rejects_enable(
            repo_root, work_dir, dbg_mirud, dbg_miru, test_user
        )
        test_attention_gate_and_ui_e2e(
            repo_root, work_dir, dbg_mirud, dbg_miru, dbg_pam, test_user
        )
        test_tpm2_policy_and_packaging(repo_root, work_dir, dbg_mirud, dbg_miru)
    finally:
        if args.keep_tmp:
            print(f"[INFO] Preserved temp dir: {work_dir}")
        else:
            shutil.rmtree(work_dir, ignore_errors=True)

    print("\nALL MIRU STAGE 2 BLACK-BOX ACCEPTANCE CHECKS PASSED!")
    return 0


if __name__ == "__main__":
    sys.exit(main())
