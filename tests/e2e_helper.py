#!/usr/bin/env python3
"""E2E acceptance test helper for FaceUnlock (M5)."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import socket
import sys
import threading
import time
import tomllib
from typing import Any

import cv2
import numpy as np


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_phase1_artifacts(repo_root: pathlib.Path) -> None:
    bench_dir = repo_root / "benchmarks"
    required = [
        bench_dir / "selection.json",
        bench_dir / "SELECTION.md",
        bench_dir / "results" / "identity_results.json",
        bench_dir / "results" / "pad_results.json",
        bench_dir / "results" / "live_smoke.json",
    ]
    for p in required:
        if not p.is_file():
            raise AssertionError(f"Missing Phase 1 artifact: {p}")

    sel = json.loads((bench_dir / "selection.json").read_text(encoding="utf-8"))
    rec = sel["recognizer"]
    pad = sel["pad"]

    assert float(rec["calibrated_far_upper_95"]) <= 2.0e-5, (
        f"calibrated_far_upper_95={rec['calibrated_far_upper_95']} > 2.0e-5"
    )
    for ds, far_u95 in rec.get("far_upper_95_by_dataset", {}).items():
        assert float(far_u95) <= 2.0e-5, f"dataset {ds} far_upper_95={far_u95} > 2.0e-5"

    assert float(pad["apcer_print"]) < 0.20, f"apcer_print={pad['apcer_print']} >= 0.20"
    assert float(pad["apcer_screen"]) < 0.20, f"apcer_screen={pad['apcer_screen']} >= 0.20"
    assert float(pad["apcer_replay"]) < 0.20, f"apcer_replay={pad['apcer_replay']} >= 0.20"

    # Cross-check identity_results.json
    id_res = json.loads((bench_dir / "results" / "identity_results.json").read_text(encoding="utf-8"))
    rec_name = rec["model"]
    for ds_name in ("lfw", "agedb", "cfp"):
        ds_models = id_res["datasets"][ds_name]["models"]
        assert rec_name in ds_models, f"{rec_name} missing in identity_results.json[{ds_name}]"
        cal_u95 = ds_models[rec_name]["single_template"]["cal_far_cp95_upper"]
        assert float(cal_u95) <= 2.0e-5, (
            f"identity_results[{ds_name}][{rec_name}] cal_far_cp95_upper={cal_u95} > 2.0e-5"
        )

    # Cross-check pad_results.json
    pad_res = json.loads((bench_dir / "results" / "pad_results.json").read_text(encoding="utf-8"))
    celeba_ens = pad_res["datasets"]["celeba_spoof"]["models"]["LogitFusion(Selected@3.2653)"]
    lcc_ens = pad_res["datasets"]["lcc_fasd"]["models"]["LogitFusion(Selected@3.2653)"]
    assert float(celeba_ens["apcer_by_species"]["print"]) < 0.20
    assert float(celeba_ens["apcer_by_species"]["screen_photo"]) < 0.20
    assert float(lcc_ens["apcer_by_species"]["screen_replay"]) < 0.20

    # Cross-check live_smoke.json
    smoke = json.loads((bench_dir / "results" / "live_smoke.json").read_text(encoding="utf-8"))
    assert smoke["camera_pin"]["pinned_ok"] is True, "live_smoke camera_pin.pinned_ok != true"
    assert smoke["pre_open_contention"]["uncontended"] is True, "live_smoke pre_open_contention != true"
    assert smoke["post_close_contention"]["uncontended"] is True, "live_smoke post_close_contention != true"

    print(
        f"[PASS] Phase 1 artifacts verified: model={rec_name}, "
        f"FAR_u95={rec['calibrated_far_upper_95']:.2e}, "
        f"APCER(print={pad['apcer_print']:.4f}, screen={pad['apcer_screen']:.4f}, replay={pad['apcer_replay']:.4f}), "
        f"live_smoke pinned_ok=True"
    )


def write_test_config(
    repo_root: pathlib.Path,
    out_path: pathlib.Path,
    socket_dir: pathlib.Path,
    templates_dir: pathlib.Path,
    master_key_path: pathlib.Path,
    models_dir: pathlib.Path,
    test_sequence_dir: pathlib.Path | None = None,
    mock_sysfs_dir: pathlib.Path | None = None,
    prewarm_ttl_ms: int = 2500,
    flash_mode: str = "auto",
    flash_step_ms: int = 100,
    flash_tail_ms: int = 50,
    max_failures: int = 5,
    lockout_seconds: int = 300,
    scan_timeout_ms: int = 5000,
    no_face_timeout_ms: int = 2500,
    device: str = "/dev/video0",
) -> None:
    sys.path.insert(0, str(repo_root / "packaging" / "config"))
    import render_config  # type: ignore

    sel = json.loads((repo_root / "benchmarks" / "selection.json").read_text(encoding="utf-8"))
    rendered = render_config.render_from_selection(sel, str(models_dir))

    # Replace paths and test-specific fields cleanly using TOML parse + explicit emit or line patch.
    # Use line-based patch of known keys plus appending test-camera fields in [camera].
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
            if stripped.startswith("device ="):
                out_lines.append(f'device = "{device}"')
                continue
        elif section == "prewarm":
            if stripped.startswith("ttl_ms ="):
                out_lines.append(f"ttl_ms = {prewarm_ttl_ms}")
                continue
        elif section == "recognition":
            if stripped.startswith("scan_timeout_ms ="):
                out_lines.append(f"scan_timeout_ms = {scan_timeout_ms}")
                continue
            if stripped.startswith("no_face_timeout_ms ="):
                out_lines.append(f"no_face_timeout_ms = {no_face_timeout_ms}")
                continue
        elif section == "flash":
            if stripped.startswith("mode ="):
                out_lines.append(f'mode = "{flash_mode}"')
                continue
            if stripped.startswith("step_ms ="):
                out_lines.append(f"step_ms = {flash_step_ms}")
                continue
            if stripped.startswith("exposure_tail_ms ="):
                out_lines.append(f"exposure_tail_ms = {flash_tail_ms}")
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
    # Validate TOML parses cleanly
    tomllib.loads(out_text)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(out_text, encoding="utf-8")


def send_unix_json(sock_path: pathlib.Path, req: dict[str, Any], timeout: float = 5.0) -> dict[str, Any]:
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
        line = buf.split(b"\n", 1)[0].decode("utf-8")
        return json.loads(line)


def find_video_holders(device: str = "/dev/video0") -> list[tuple[int, str]]:
    target = os.path.realpath(device)
    holders: list[tuple[int, str]] = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        pid = int(entry)
        fd_dir = f"/proc/{pid}/fd"
        try:
            fds = os.listdir(fd_dir)
        except OSError:
            continue
        for fd in fds:
            try:
                link = os.path.realpath(f"{fd_dir}/{fd}")
            except OSError:
                continue
            if link == target:
                try:
                    comm = pathlib.Path(f"/proc/{pid}/comm").read_text().strip()
                except OSError:
                    comm = "?"
                holders.append((pid, comm))
                break
    return holders


def wait_for_sockets(sock_dir: pathlib.Path, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    needed = [sock_dir / "auth.sock", sock_dir / "ctl.sock", sock_dir / "ui.sock"]
    while time.monotonic() < deadline:
        if all(p.exists() for p in needed):
            # Also verify ctl.sock answers status
            try:
                resp = send_unix_json(sock_dir / "ctl.sock", {"verb": "status", "payload": {}}, timeout=1.0)
                if resp.get("ok"):
                    return
            except OSError:
                pass
        time.sleep(0.1)
    raise TimeoutError(f"Timed out waiting for daemon sockets in {sock_dir}")


def create_mock_sysfs(
    root: pathlib.Path,
    driver: str = "uvcvideo",
    vendor_id: str = "32ac",
    product_id: str = "001c",
    serial: str | None = "TEST-CAM-SERIAL-001",
) -> None:
    usb_dev = root / "devices" / "usb3" / "3-6"
    iface = usb_dev / "3-6:1.0"
    v4l_dir = root / "class" / "video4linux" / "video0"
    iface.mkdir(parents=True, exist_ok=True)
    v4l_dir.mkdir(parents=True, exist_ok=True)

    (usb_dev / "idVendor").write_text(vendor_id + "\n", encoding="utf-8")
    (usb_dev / "idProduct").write_text(product_id + "\n", encoding="utf-8")
    if serial is not None:
        (usb_dev / "serial").write_text(serial + "\n", encoding="utf-8")
    (iface / "uevent").write_text(f"DRIVER={driver}\n", encoding="utf-8")

    dev_link = v4l_dir / "device"
    if dev_link.exists() or dev_link.is_symlink():
        dev_link.unlink()
    dev_link.symlink_to("../../../devices/usb3/3-6/3-6:1.0")


def apply_directional_flash(bgr: np.ndarray, nose_x: float, eye_dist: float, mode: str) -> np.ndarray:
    h, w = bgr.shape[:2]
    xs = np.arange(w, dtype=np.float32)[None, :]
    ramp = np.tanh((nose_x - xs) / max(0.18 * eye_dist, 4.0))
    if mode == "left_bright":
        delta = 26.0 * ramp + 4.0
    elif mode == "right_bright":
        delta = -26.0 * ramp + 4.0
    elif mode == "uniform":
        delta = np.full((1, w), 22.0, dtype=np.float32)
    else:
        raise ValueError(f"unknown mode {mode}")
    return np.clip(bgr.astype(np.float32) + delta[..., None], 0, 255).astype(np.uint8)


def prepare_fixtures(repo_root: pathlib.Path, work_dir: pathlib.Path) -> dict[str, Any]:
    """Generate deterministic test sequences and mock_sysfs fixtures under work_dir."""
    sys.path.insert(0, str(repo_root / "benchmarks"))
    import common_vision as cv_mod

    models_dir = repo_root / "benchmarks" / "assets" / "models"
    sel = json.loads((repo_root / "benchmarks" / "selection.json").read_text(encoding="utf-8"))
    det = cv_mod.FaceDetectorSCRFD(
        models_dir / f"{sel['detector']['model']}.onnx",
        input_size=tuple(sel["detector"]["input_size"]),
    )

    celeba = repo_root / "benchmarks" / "assets" / "datasets" / "celeba_spoof"
    lfw = repo_root / "benchmarks" / "assets" / "datasets" / "lfw" / "lfw_funneled"

    # Subject celeba_5170: 3 distinct live images + 1 real print spoof of same subject
    live_paths = [
        celeba / "test" / "live" / "5170_532058.png",
        celeba / "test" / "live" / "5170_558326.png",
        celeba / "test" / "live" / "5170_518648.png",
    ]
    spoof_path = celeba / "test" / "print" / "5170_552663.png"
    # Imposter: LFW Gerhard_Schroeder (distinct person, PAD >= 4.7)
    imposter_paths = [
        lfw / "Gerhard_Schroeder" / "Gerhard_Schroeder_0001.jpg",
        lfw / "Gerhard_Schroeder" / "Gerhard_Schroeder_0002.jpg",
        lfw / "Gerhard_Schroeder" / "Gerhard_Schroeder_0003.jpg",
    ]

    for p in live_paths + [spoof_path] + imposter_paths:
        if not p.is_file():
            raise FileNotFoundError(f"Required dataset image missing: {p}")

    # Create mock sysfs trees
    sysfs_dir = work_dir / "mock_sysfs"
    create_mock_sysfs(sysfs_dir / "valid", "uvcvideo", "32ac", "001c", "TEST-CAM-SERIAL-001")
    create_mock_sysfs(sysfs_dir / "loopback", "v4l2loopback", "32ac", "001c", "TEST-CAM-SERIAL-001")
    create_mock_sysfs(sysfs_dir / "bad_usb", "uvcvideo", "046d", "0825", "TEST-CAM-SERIAL-001")
    create_mock_sysfs(sysfs_dir / "bad_serial", "uvcvideo", "32ac", "001c", "WRONG_SERIAL_999")

    seqs_dir = work_dir / "sequences"
    seqs_dir.mkdir(parents=True, exist_ok=True)

    # 1. Enrollment sequence (5 live captures of celeba_5170)
    seq_enroll = seqs_dir / "enroll"
    seq_enroll.mkdir(parents=True, exist_ok=True)
    enroll_sources = [live_paths[0], live_paths[1], live_paths[2], live_paths[0], live_paths[1]]
    enroll_frames = []
    for i, src in enumerate(enroll_sources):
        fname = f"f{i:02d}.png"
        cv2.imwrite(str(seq_enroll / fname), cv2.imread(str(src)))
        enroll_frames.append(fname)
    (seq_enroll / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": enroll_frames,
                "frame_interval_ms": 10,
            }
        ),
        encoding="utf-8",
    )

    # 2. Bonafide verify + flash sequence (live_paths[2] + directional flash assets)
    seq_bonafide = seqs_dir / "bonafide_flash"
    seq_bonafide.mkdir(parents=True, exist_ok=True)
    base_bgr = cv2.imread(str(live_paths[2]))
    det_res = det.detect_primary(base_bgr)
    assert det_res is not None, "Failed to detect face in bonafide image"
    _, kps5 = det_res
    eye_dist = float(np.linalg.norm(kps5[1] - kps5[0]))
    nose_x = float(kps5[2][0])

    left_bgr = apply_directional_flash(base_bgr, nose_x, eye_dist, "left_bright")
    right_bgr = apply_directional_flash(base_bgr, nose_x, eye_dist, "right_bright")
    uniform_bgr = apply_directional_flash(base_bgr, nose_x, eye_dist, "uniform")

    flash_assets = work_dir / "flash_assets"
    flash_assets.mkdir(parents=True, exist_ok=True)
    cv2.imwrite(str(flash_assets / "base.jpg"), base_bgr, [cv2.IMWRITE_JPEG_QUALITY, 95])
    cv2.imwrite(str(flash_assets / "left_bright.jpg"), left_bgr, [cv2.IMWRITE_JPEG_QUALITY, 95])
    cv2.imwrite(str(flash_assets / "right_bright.jpg"), right_bgr, [cv2.IMWRITE_JPEG_QUALITY, 95])
    cv2.imwrite(str(flash_assets / "uniform.jpg"), uniform_bgr, [cv2.IMWRITE_JPEG_QUALITY, 95])

    bf_frames = []
    for i in range(16):
        fname = f"f{i:02d}.jpg"
        cv2.imwrite(str(seq_bonafide / fname), base_bgr, [cv2.IMWRITE_JPEG_QUALITY, 95])
        bf_frames.append(fname)
    (seq_bonafide / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": bf_frames,
                "frame_interval_ms": 60,
            }
        ),
        encoding="utf-8",
    )

    # 3. Uniform/uncorrelated flash replay sequence
    seq_flash_fail = seqs_dir / "flash_uniform_fail"
    seq_flash_fail.mkdir(parents=True, exist_ok=True)
    ff_frames = []
    for i in range(16):
        fname = f"f{i:02d}.jpg"
        img = base_bgr if i < 3 else uniform_bgr
        cv2.imwrite(str(seq_flash_fail / fname), img, [cv2.IMWRITE_JPEG_QUALITY, 95])
        ff_frames.append(fname)
    (seq_flash_fail / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": ff_frames,
                "frame_interval_ms": 60,
            }
        ),
        encoding="utf-8",
    )

    # 4. Imposter sequence (Gerhard_Schroeder)
    seq_imposter = seqs_dir / "imposter"
    seq_imposter.mkdir(parents=True, exist_ok=True)
    imp_frames = []
    for i, src in enumerate(imposter_paths):
        fname = f"f{i:02d}.png"
        cv2.imwrite(str(seq_imposter / fname), cv2.imread(str(src)))
        imp_frames.append(fname)
    (seq_imposter / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": imp_frames,
                "frame_interval_ms": 10,
            }
        ),
        encoding="utf-8",
    )

    # 5. Spoof sequence (real print spoof of celeba_5170)
    seq_spoof = seqs_dir / "spoof"
    seq_spoof.mkdir(parents=True, exist_ok=True)
    spoof_bgr = cv2.imread(str(spoof_path))
    sp_frames = []
    for i in range(3):
        fname = f"f{i:02d}.png"
        cv2.imwrite(str(seq_spoof / fname), spoof_bgr)
        sp_frames.append(fname)
    (seq_spoof / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": sp_frames,
                "frame_interval_ms": 10,
            }
        ),
        encoding="utf-8",
    )

    # 6. Empty / No-face sequence (dark frames)
    seq_empty = seqs_dir / "no_face"
    seq_empty.mkdir(parents=True, exist_ok=True)
    dark = np.full((480, 640, 3), 24, dtype=np.uint8)
    empty_frames = []
    for i in range(2):
        fname = f"f{i:02d}.png"
        cv2.imwrite(str(seq_empty / fname), dark)
        empty_frames.append(fname)
    (seq_empty / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": empty_frames,
                "frame_interval_ms": 15,
            }
        ),
        encoding="utf-8",
    )

    # 7. Slow empty sequence for cancel_auth (< 200ms fast abort)
    seq_cancel = seqs_dir / "cancel_wait"
    seq_cancel.mkdir(parents=True, exist_ok=True)
    cancel_frames = []
    for i in range(40):
        fname = f"f{i:02d}.png"
        cv2.imwrite(str(seq_cancel / fname), dark)
        cancel_frames.append(fname)
    (seq_cancel / "manifest.json").write_text(
        json.dumps(
            {
                "driver": "uvcvideo",
                "vendor_id": "32ac",
                "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(sysfs_dir / "valid"),
                "frames": cancel_frames,
                "frame_interval_ms": 30,
            }
        ),
        encoding="utf-8",
    )

    # 8. Pinning rejection sequences
    for name, is_lb, drv, ms_name in [
        ("reject_loopback", True, "v4l2loopback", "loopback"),
        ("reject_usb", False, "uvcvideo", "bad_usb"),
        ("reject_serial", False, "uvcvideo", "bad_serial"),
    ]:
        sdir = seqs_dir / name
        sdir.mkdir(parents=True, exist_ok=True)
        cv2.imwrite(str(sdir / "f00.png"), base_bgr)
        (sdir / "manifest.json").write_text(
            json.dumps(
                {
                    "is_v4l2loopback": is_lb,
                    "driver": drv,
                    "mock_sysfs": str(sysfs_dir / ms_name),
                    "frames": ["f00.png"],
                }
            ),
            encoding="utf-8",
        )

    return {"sequences_dir": str(seqs_dir), "flash_assets_dir": str(flash_assets)}


def reset_bonafide_frames(seq_dir: pathlib.Path, flash_assets_dir: pathlib.Path) -> None:
    base_src = flash_assets_dir / "base.jpg"
    for i in range(16):
        dst = seq_dir / f"f{i:02d}.jpg"
        tmp = seq_dir / f".tmp_f{i:02d}.jpg"
        if tmp.exists():
            tmp.unlink()
        os.link(base_src, tmp)
        os.replace(tmp, dst)


def run_ui_flash_driver(
    ui_sock: pathlib.Path,
    user: str,
    seq_dir: pathlib.Path | None,
    flash_assets_dir: pathlib.Path | None,
    mode: str,
    ready_event: threading.Event,
    result_box: dict[str, Any],
) -> None:
    """Connects to ui.sock, manages lock_state/display_ready, and handles flash_challenge or cancel_auth."""
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(8.0)
        s.connect(str(ui_sock))

        def send(obj: dict[str, Any]) -> None:
            s.sendall((json.dumps(obj) + "\n").encode("utf-8"))

        send({"verb": "subscribe", "payload": {"user": user}})
        send({"verb": "lock_state", "payload": {"locked": True}})
        send({"verb": "display_ready", "payload": {"ready": True}})

        buf = b""
        seen_ready_acks = 0
        while seen_ready_acks < 3:
            chunk = s.recv(4096)
            if not chunk:
                raise RuntimeError("ui.sock closed during handshake")
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                msg = json.loads(line.decode("utf-8"))
                if msg.get("ok"):
                    seen_ready_acks += 1

        ready_event.set()

        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            s.settimeout(max(0.1, deadline - time.monotonic()))
            while b"\n" not in buf:
                chunk = s.recv(4096)
                if not chunk:
                    return
                buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                msg = json.loads(line.decode("utf-8"))
                ev = msg.get("event")
                if ev == "state":
                    result_box.setdefault("states", []).append(msg.get("state"))
                    if mode == "cancel_on_scanning" and msg.get("state") == "scanning":
                        time.sleep(0.280)
                        t_cancel = time.monotonic()
                        send({"verb": "cancel_auth", "payload": {"user": user}})
                        result_box["cancel_sent_at"] = t_cancel
                    if msg.get("state") in ("unlocked", "failed", "idle"):
                        result_box["final_state"] = msg.get("state")
                        return
                elif ev == "flash_challenge":
                    cid = int(msg["challenge_id"])
                    steps = msg["steps"]
                    result_box["challenge"] = msg
                    if mode == "correlated" and seq_dir is not None and flash_assets_dir is not None:
                        p0 = steps[0]["pattern"]
                        p1 = steps[1]["pattern"]
                        src0 = flash_assets_dir / f"{p0}.jpg"
                        src1 = flash_assets_dir / f"{p1}.jpg"
                        for idx in range(3, 4):
                            tmp = seq_dir / f".tmp_f{idx:02d}.jpg"
                            if tmp.exists():
                                tmp.unlink()
                            os.link(src0, tmp)
                            os.replace(tmp, seq_dir / f"f{idx:02d}.jpg")
                        for idx in range(4, 16):
                            tmp = seq_dir / f".tmp_f{idx:02d}.jpg"
                            if tmp.exists():
                                tmp.unlink()
                            os.link(src1, tmp)
                            os.replace(tmp, seq_dir / f"f{idx:02d}.jpg")

                    time.sleep(0.130)
                    send({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 0, "ts_ms": int(time.time() * 1000)}})
                    time.sleep(0.350)
                    send({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 1, "ts_ms": int(time.time() * 1000)}})


def test_live_prewarm_and_led_off(
    sock_dir: pathlib.Path,
    device: str = "/dev/video0",
    ttl_ms: int = 1200,
) -> None:
    ui_sock = sock_dir / "ui.sock"
    ctl_sock = sock_dir / "ctl.sock"

    assert not find_video_holders(device), f"{device} unexpectedly held before live prewarm test"

    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(5.0)
        s.connect(str(ui_sock))

        def rpc(obj: dict[str, Any]) -> dict[str, Any]:
            s.sendall((json.dumps(obj) + "\n").encode("utf-8"))
            buf = b""
            while b"\n" not in buf:
                chunk = s.recv(4096)
                if not chunk:
                    raise RuntimeError("ui.sock closed unexpectedly")
                buf += chunk
            return json.loads(buf.split(b"\n", 1)[0].decode("utf-8"))

        # 1. lock_state = false -> prewarm MUST fail closed (session_unlocked)
        r_ls0 = rpc({"verb": "lock_state", "payload": {"locked": False}})
        assert r_ls0["ok"] is True
        r_pw0 = rpc({"verb": "prewarm", "payload": {"reason": "lid_open"}})
        assert r_pw0["ok"] is False and r_pw0["error"] == "session_unlocked", (
            f"Expected session_unlocked on ui.sock prewarm while unlocked, got {r_pw0}"
        )
        r_ctl0 = send_unix_json(ctl_sock, {"verb": "prewarm", "payload": {"reason": "resume"}})
        assert r_ctl0["ok"] is False and r_ctl0["error"] == "session_unlocked", (
            f"Expected session_unlocked on ctl.sock prewarm while unlocked, got {r_ctl0}"
        )
        assert not find_video_holders(device), f"{device} held after rejected prewarm!"

        # 2. lock_state = true -> prewarm succeeds, device opened ONLY by faceunlockd
        r_ls1 = rpc({"verb": "lock_state", "payload": {"locked": True}})
        assert r_ls1["ok"] is True
        r_pw1 = rpc({"verb": "prewarm", "payload": {"reason": "lid_open"}})
        assert r_pw1["ok"] is True and int(r_pw1["payload"]["ttl_ms"]) > 0, (
            f"Expected prewarm success while locked, got {r_pw1}"
        )
        holders = find_video_holders(device)
        assert len(holders) == 1 and "faceunlockd" in holders[0][1], (
            f"Expected faceunlockd holding {device} during prewarm, got {holders}"
        )

        # 3. lock_state = false immediately closes /dev/video0 (LED off invariant)
        r_ls_off = rpc({"verb": "lock_state", "payload": {"locked": False}})
        assert r_ls_off["ok"] is True
        # Allow tiny kernel close settle
        deadline = time.monotonic() + 0.5
        while time.monotonic() < deadline and find_video_holders(device):
            time.sleep(0.02)
        holders_after_unlock = find_video_holders(device)
        assert not holders_after_unlock, (
            f"LED-OFF VIOLATION: {device} still held after lock_state=false: {holders_after_unlock}"
        )
        st_after_unlock = send_unix_json(ctl_sock, {"verb": "status", "payload": {}})
        assert st_after_unlock["payload"]["state"] == "idle", st_after_unlock

        # 4. TTL expiry closes /dev/video0 automatically
        assert rpc({"verb": "lock_state", "payload": {"locked": True}})["ok"] is True
        r_pw2 = rpc({"verb": "prewarm", "payload": {"reason": "lid_open"}})
        assert r_pw2["ok"] is True
        assert len(find_video_holders(device)) == 1
        time.sleep(ttl_ms / 1000.0 + 0.35)
        holders_after_ttl = find_video_holders(device)
        assert not holders_after_ttl, (
            f"LED-OFF VIOLATION: {device} still held after prewarm TTL expiry: {holders_after_ttl}"
        )
        st_after_ttl = send_unix_json(ctl_sock, {"verb": "status", "payload": {}})
        assert st_after_ttl["payload"]["state"] == "idle", st_after_ttl

    print("[PASS] Live /dev/video0 prewarm gate (locked/unlocked fail-closed, unlock teardown, TTL expiry)")


def main() -> int:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_p1 = sub.add_parser("verify-phase1")
    p_p1.add_argument("--repo-root", required=True)

    p_cfg = sub.add_parser("write-config")
    p_cfg.add_argument("--repo-root", required=True)
    p_cfg.add_argument("--output", required=True)
    p_cfg.add_argument("--socket-dir", required=True)
    p_cfg.add_argument("--templates-dir", required=True)
    p_cfg.add_argument("--master-key", required=True)
    p_cfg.add_argument("--models-dir", required=True)
    p_cfg.add_argument("--test-sequence-dir", default="")
    p_cfg.add_argument("--mock-sysfs-dir", default="")
    p_cfg.add_argument("--prewarm-ttl-ms", type=int, default=2500)
    p_cfg.add_argument("--flash-mode", default="auto")
    p_cfg.add_argument("--flash-step-ms", type=int, default=100)
    p_cfg.add_argument("--flash-tail-ms", type=int, default=50)
    p_cfg.add_argument("--max-failures", type=int, default=5)
    p_cfg.add_argument("--lockout-seconds", type=int, default=300)
    p_cfg.add_argument("--scan-timeout-ms", type=int, default=5000)
    p_cfg.add_argument("--no-face-timeout-ms", type=int, default=2500)
    p_cfg.add_argument("--device", default="/dev/video0")

    p_fix = sub.add_parser("prepare-fixtures")
    p_fix.add_argument("--repo-root", required=True)
    p_fix.add_argument("--work-dir", required=True)

    p_wait = sub.add_parser("wait-sockets")
    p_wait.add_argument("--socket-dir", required=True)
    p_wait.add_argument("--timeout", type=float, default=15.0)

    p_holders = sub.add_parser("assert-no-video-holders")
    p_holders.add_argument("--device", default="/dev/video0")

    p_live = sub.add_parser("test-live-prewarm")
    p_live.add_argument("--socket-dir", required=True)
    p_live.add_argument("--device", default="/dev/video0")
    p_live.add_argument("--ttl-ms", type=int, default=1200)

    p_sock = sub.add_parser("socket-rpc")
    p_sock.add_argument("--socket", required=True)
    p_sock.add_argument("--json", required=True)

    p_flash = sub.add_parser("run-pam-with-ui")
    p_flash.add_argument("--socket-dir", required=True)
    p_flash.add_argument("--user", required=True)
    p_flash.add_argument("--mode", required=True, choices=["correlated", "uniform", "cancel_on_scanning", "skip_next_auth"])
    p_flash.add_argument("--seq-dir", default="")
    p_flash.add_argument("--flash-assets-dir", default="")
    p_flash.add_argument("--pam-cmd", nargs=argparse.REMAINDER, required=True)

    p_stage = sub.add_parser("verify-stage")
    p_stage.add_argument("--repo-root", required=True)
    p_stage.add_argument("--stage-dir", required=True)
    p_stage.add_argument("--user", required=True)
    p_stage.add_argument("--phase", choices=["installed", "reinstalled", "uninstalled", "purged"], required=True)
    p_stage.add_argument("--prev-key-sha", default="")

    args = ap.parse_args()
    if args.cmd == "verify-phase1":
        verify_phase1_artifacts(pathlib.Path(args.repo_root))
        return 0
    if args.cmd == "write-config":
        write_test_config(
            repo_root=pathlib.Path(args.repo_root),
            out_path=pathlib.Path(args.output),
            socket_dir=pathlib.Path(args.socket_dir),
            templates_dir=pathlib.Path(args.templates_dir),
            master_key_path=pathlib.Path(args.master_key),
            models_dir=pathlib.Path(args.models_dir),
            test_sequence_dir=pathlib.Path(args.test_sequence_dir) if args.test_sequence_dir else None,
            mock_sysfs_dir=pathlib.Path(args.mock_sysfs_dir) if args.mock_sysfs_dir else None,
            prewarm_ttl_ms=args.prewarm_ttl_ms,
            flash_mode=args.flash_mode,
            flash_step_ms=args.flash_step_ms,
            flash_tail_ms=args.flash_tail_ms,
            max_failures=args.max_failures,
            lockout_seconds=args.lockout_seconds,
            scan_timeout_ms=args.scan_timeout_ms,
            no_face_timeout_ms=args.no_face_timeout_ms,
            device=args.device,
        )
        return 0
    if args.cmd == "prepare-fixtures":
        res = prepare_fixtures(pathlib.Path(args.repo_root), pathlib.Path(args.work_dir))
        print(json.dumps(res))
        return 0
    if args.cmd == "wait-sockets":
        wait_for_sockets(pathlib.Path(args.socket_dir), args.timeout)
        return 0
    if args.cmd == "assert-no-video-holders":
        holders = find_video_holders(args.device)
        if holders:
            raise AssertionError(f"Lingering {args.device} holders: {holders}")
        print(f"[PASS] Zero holders on {args.device}")
        return 0
    if args.cmd == "test-live-prewarm":
        test_live_prewarm_and_led_off(pathlib.Path(args.socket_dir), args.device, args.ttl_ms)
        return 0
    if args.cmd == "socket-rpc":
        resp = send_unix_json(pathlib.Path(args.socket), json.loads(args.json))
        print(json.dumps(resp))
        return 0
    if args.cmd == "run-pam-with-ui":
        import subprocess
        sock_dir = pathlib.Path(args.socket_dir)
        ui_sock = sock_dir / "ui.sock"
        pam_cmd = [x for x in args.pam_cmd if x != "--"]
        seq_dir = pathlib.Path(args.seq_dir) if args.seq_dir else None
        assets_dir = pathlib.Path(args.flash_assets_dir) if args.flash_assets_dir else None
        if args.mode == "correlated" and seq_dir and assets_dir:
            reset_bonafide_frames(seq_dir, assets_dir)

        if args.mode == "skip_next_auth":
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(5.0)
                s.connect(str(ui_sock))
                f_sock = s.makefile("r", encoding="utf-8")
                s.sendall((json.dumps({"verb": "subscribe", "payload": {"user": args.user}}) + "\n").encode())
                sub_ack = json.loads(f_sock.readline())
                assert sub_ack.get("ok") is True, sub_ack
                s.sendall((json.dumps({"verb": "skip_next_auth", "payload": {"user": args.user, "ttl_ms": 2000}}) + "\n").encode())
                ack = json.loads(f_sock.readline())
                assert ack.get("ok") is True, ack
            t0 = time.monotonic()
            proc = subprocess.run(pam_cmd, capture_output=True, text=True)
            dt_ms = (time.monotonic() - t0) * 1000.0
            print(json.dumps({"pam_rc": proc.returncode, "elapsed_ms": round(dt_ms, 2), "stdout": proc.stdout, "stderr": proc.stderr}))
            return 0

        ready_ev = threading.Event()
        res_box: dict[str, Any] = {}
        t = threading.Thread(
            target=run_ui_flash_driver,
            args=(ui_sock, args.user, seq_dir, assets_dir, args.mode, ready_ev, res_box),
            daemon=True,
        )
        t.start()
        assert ready_ev.wait(timeout=5.0), "ui.sock driver did not become ready"

        t0 = time.monotonic()
        proc = subprocess.run(pam_cmd, capture_output=True, text=True)
        dt_ms = (time.monotonic() - t0) * 1000.0
        t.join(timeout=3.0)
        cancel_elapsed_ms = None
        if "cancel_sent_at" in res_box:
            cancel_elapsed_ms = round((time.monotonic() - res_box["cancel_sent_at"]) * 1000.0, 2)
        print(
            json.dumps(
                {
                    "pam_rc": proc.returncode,
                    "elapsed_ms": round(dt_ms, 2),
                    "cancel_to_exit_ms": cancel_elapsed_ms,
                    "stdout": proc.stdout,
                    "stderr": proc.stderr,
                    "ui": res_box,
                }
            )
        )
        return 0
    if args.cmd == "verify-stage":
        repo_root = pathlib.Path(args.repo_root)
        stage = pathlib.Path(args.stage_dir)
        home = pathlib.Path(os.path.expanduser(f"~{args.user}")).relative_to("/")
        plugin_dir = stage / home / ".config" / "omarchy" / "plugins" / "ivancorrea.chromeos-lock"
        master_key = stage / "etc" / "faceunlock" / "master.key"
        pam_cfg = stage / "etc" / "pam.d" / "omarchy-lock-password"
        pam_bak = stage / "etc" / "faceunlock" / "backup" / "omarchy-lock-password.pre-faceunlock"

        if args.phase in ("installed", "reinstalled"):
            for rel in [
                "usr/bin/faceunlockd",
                "usr/bin/faceunlock",
                "usr/lib/security/pam_faceunlock.so",
                "usr/lib/systemd/system/faceunlockd.service",
                "usr/lib/systemd/system-sleep/faceunlock-prewarm",
                "etc/faceunlock/faceunlock-lid.conf",
                "etc/faceunlock/config.toml",
            ]:
                assert (stage / rel).is_file(), f"Missing staged file: {stage / rel}"
            assert os.access(stage / "usr/lib/systemd/system-sleep/faceunlock-prewarm", os.X_OK)
            assert master_key.is_file() and (master_key.stat().st_mode & 0o777) == 0o400
            assert len(master_key.read_bytes()) == 32
            key_sha = sha256_file(master_key)
            if args.phase == "reinstalled" and args.prev_key_sha:
                assert key_sha == args.prev_key_sha, f"master.key rotated on reinstall! {key_sha} != {args.prev_key_sha}"

            # Parse staged config.toml cleanly
            cfg_data = tomllib.loads((stage / "etc/faceunlock/config.toml").read_text(encoding="utf-8"))
            assert cfg_data["paths"]["master_key_path"] == "/etc/faceunlock/master.key"

            # Verify all 6 models copied and SHA-256 matched against selection.json
            sel = json.loads((repo_root / "benchmarks/selection.json").read_text(encoding="utf-8"))
            models_dir = stage / "var/lib/faceunlock/models"
            expected_models = [
                (sel["detector"]["model"] + ".onnx", sel["detector"]["sha256"]),
                (sel["recognizer"]["model"] + ".onnx", sel["recognizer"]["sha256"]),
            ] + [(m["name"] + ".onnx", m["sha256"]) for m in sel["pad"]["models"]]
            assert len(expected_models) == 6
            for fname, exp_sha in expected_models:
                mp = models_dir / fname
                assert mp.is_file(), f"Missing staged model {mp}"
                assert sha256_file(mp) == exp_sha, f"SHA-256 mismatch on staged model {mp}"

            # Verify PAM backup and staged PAM config
            assert pam_bak.is_file(), "Missing PAM backup"
            assert "pam_glance.so" in pam_bak.read_text(encoding="utf-8")
            assert "pam_faceunlock.so" in pam_cfg.read_text(encoding="utf-8")

            # Verify chromeos-lock staged files & backups
            for fname in ("FaceUnlockModel.js", "Service.qml", "LockView.qml"):
                assert (plugin_dir / fname).is_file(), f"Missing staged {fname}"
                assert (stage / "etc/faceunlock/backup/chromeos-lock" / fname).is_file(), f"Missing backup {fname}"
            print(key_sha)
        elif args.phase == "uninstalled":
            for rel in [
                "usr/bin/faceunlockd",
                "usr/bin/faceunlock",
                "usr/lib/security/pam_faceunlock.so",
                "usr/lib/systemd/system/faceunlockd.service",
                "usr/lib/systemd/system-sleep/faceunlock-prewarm",
                "etc/faceunlock/faceunlock-lid.conf",
            ]:
                assert not (stage / rel).exists(), f"File should have been removed: {stage / rel}"
            assert master_key.is_file(), "master.key must be preserved on non-purge uninstall"
            if args.prev_key_sha:
                assert sha256_file(master_key) == args.prev_key_sha
            assert "pam_glance.so" in pam_cfg.read_text(encoding="utf-8")
            assert "pam_faceunlock.so" not in pam_cfg.read_text(encoding="utf-8")
            # Original chromeos-lock restored
            host_plugin = pathlib.Path(os.path.expanduser(f"~{args.user}/.config/omarchy/plugins/ivancorrea.chromeos-lock"))
            for fname in ("FaceUnlockModel.js", "Service.qml", "LockView.qml"):
                assert (plugin_dir / fname).read_bytes() == (host_plugin / fname).read_bytes(), (
                    f"Restored {fname} differs from original"
                )
        elif args.phase == "purged":
            for rel in ("etc/faceunlock", "var/lib/faceunlock", "run/faceunlock"):
                assert not (stage / rel).exists(), f"Purged dir still exists: {stage / rel}"
        return 0

    return 1


if __name__ == "__main__":
    sys.exit(main())
