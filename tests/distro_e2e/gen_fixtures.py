#!/usr/bin/env python3
"""Deterministic host-side fixture generator for tests/distro_e2e/.

Generates pre-rendered PNG + manifest.json replay sequences and a mock_sysfs
USB tree so target containers and VMs need zero cv2/numpy dependencies.

Sequences produced under <out_dir>:
  - mock_sysfs/                 (uvcvideo 32ac:001c TEST-CAM-SERIAL-001)
  - sequences/enroll/           (5 open-eyes bonafide frames)
  - sequences/bonafide/         (5 open-eyes bonafide frames -> PAM_SUCCESS)
  - sequences/imposter/         (5 distinct-identity open-eyes frames -> PAM_AUTH_ERR / no_match)
  - sequences/spoof/            (5 screen-moire spoof frames -> PAM_AUTH_ERR / spoof_denied)
  - sequences/closed_eyes/      (12 closed-eyes frames -> PAM_IGNORE / no_attention)
  - sequences/no_face/          (10 dark/blank frames -> PAM_IGNORE / no_face)
  - fixtures_summary.json       (deterministic SHA-256 inventory)
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import sys


def _ensure_venv_python() -> None:
    try:
        import cv2  # noqa: F401
        import numpy  # noqa: F401
        return
    except ImportError:
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
        venv_py = repo_root / "benchmarks" / ".venv" / "bin" / "python"
        if venv_py.is_file() and pathlib.Path(sys.executable).resolve() != venv_py.resolve():
            os.execv(str(venv_py), [str(venv_py), *sys.argv])
        raise


_ensure_venv_python()

import cv2  # noqa: E402
import numpy as np  # noqa: E402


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


def render_imposter_face(brightness_delta: int = 0) -> np.ndarray:
    """Renders a distinct synthetic face detected by SCRFD-2.5G that fails ArcFace match."""
    img = np.full((480, 640, 3), 135, dtype=np.uint8)
    yy, xx = np.mgrid[0:480, 0:640]
    # Narrower, longer angular face shifted slightly and darker skin tone
    dx = (xx - 320) / 82.0
    dy = (yy - 245) / 132.0
    r2 = np.power(np.abs(dx), 2.4) + np.power(np.abs(dy), 2.2)
    mask = r2 <= 1.0
    z = np.sqrt(np.clip(1.0 - r2, 0.0, 1.0))
    shade = 0.40 + 0.60 * z
    skin = np.zeros((480, 640, 3), dtype=np.float32)
    skin[..., 0] = 68.0 * shade
    skin[..., 1] = 92.0 * shade
    skin[..., 2] = 132.0 * shade
    img[mask] = np.clip(skin[mask], 0, 255).astype(np.uint8)

    # Distinct parted hair, steep angled eyebrows, narrow eyes, wide nose, thin lips, full lower beard
    cv2.ellipse(img, (320, 128), (88, 36), 0, 180, 360, (16, 16, 20), -1)
    cv2.ellipse(img, (280, 146), (48, 22), -14, 0, 360, (16, 16, 20), -1)
    cv2.line(img, (262, 198), (304, 188), (15, 15, 18), 6)
    cv2.line(img, (336, 188), (378, 198), (15, 15, 18), 6)

    # Closer-set smaller almond eyes + lower eyelid bags + distinct irises
    for ex in (284, 356):
        cv2.ellipse(img, (ex, 214), (14, 7), 0, 0, 360, (235, 238, 242), -1)
        cv2.circle(img, (ex, 214), 5, (24, 48, 30), -1)
        cv2.circle(img, (ex, 214), 2, (5, 5, 5), -1)
        cv2.ellipse(img, (ex, 214), (14, 7), 0, 180, 360, (20, 18, 18), 2)
        cv2.ellipse(img, (ex, 224), (14, 4), 0, 0, 180, (48, 66, 98), 2)

    # Prominent nose bridge & wide nostrils + cheekbones + cleft chin beard
    cv2.line(img, (320, 208), (318, 268), (112, 138, 182), 5)
    cv2.ellipse(img, (318, 272), (24, 9), 0, 0, 360, (58, 78, 114), -1)
    cv2.ellipse(img, (274, 258), (16, 10), 0, 0, 360, (82, 106, 148), -1)
    cv2.ellipse(img, (366, 258), (16, 10), 0, 0, 360, (82, 106, 148), -1)

    # Heavy mustache + thin dark lips + pointed beard
    cv2.ellipse(img, (320, 294), (42, 9), 0, 180, 360, (18, 18, 22), -1)
    cv2.line(img, (298, 309), (342, 309), (54, 44, 76), 4)
    cv2.fillPoly(
        img,
        [np.array([[252, 315], [388, 315], [356, 368], [320, 382], [284, 368]], dtype=np.int32)],
        (18, 18, 22),
    )

    img = cv2.GaussianBlur(img, (3, 3), 0.7)
    if brightness_delta != 0:
        img = np.clip(img.astype(np.int16) + brightness_delta, 0, 255).astype(np.uint8)
    return img


def render_spoof_frame() -> np.ndarray:
    """Renders a screen-replay spoof frame with bezel, glare, and RGB moire lines."""
    base = render_synthetic_face(eyes_open=True, roll_deg=0.0, brightness_delta=10).astype(np.float32)
    # Add high-frequency LCD moire grid and specular glare band
    yy, xx = np.mgrid[0:480, 0:640]
    moire = 18.0 * np.sin(xx * 0.9) + 14.0 * np.cos(yy * 1.1)
    base[..., 0] += moire
    base[..., 1] += moire * 0.6
    base[..., 2] -= moire * 0.4
    # Diagonal specular reflection strip
    glare = np.exp(-(((xx - 290) + 0.6 * (yy - 210)) ** 2) / 900.0) * 55.0
    base += glare[..., None]
    out = np.clip(base, 0, 255).astype(np.uint8)
    # Screen bezel around edges
    cv2.rectangle(out, (0, 0), (639, 479), (18, 18, 18), 28)
    return out


def render_no_face_frame() -> np.ndarray:
    """Renders a dark blank frame containing no face."""
    return np.full((480, 640, 3), 12, dtype=np.uint8)


def write_sequence(
    seq_dir: pathlib.Path,
    mock_sysfs_rel: str,
    frames: list[np.ndarray],
    frame_interval_ms: int = 40,
    modality: str | None = None,
    ir_available: bool | None = None,
    rgb_fallback_frames: list[np.ndarray] | None = None,
) -> list[dict[str, str]]:
    seq_dir.mkdir(parents=True, exist_ok=True)
    fnames = []
    file_hashes = []
    for i, img in enumerate(frames):
        name = f"f{i:02d}.png"
        out_p = seq_dir / name
        ok = cv2.imwrite(str(out_p), img)
        if not ok:
            raise RuntimeError(f"cv2.imwrite failed for {out_p}")
        fnames.append(name)
        file_hashes.append({
            "file": name,
            "sha256": hashlib.sha256(out_p.read_bytes()).hexdigest(),
        })
    fb_names: list[str] = []
    if rgb_fallback_frames:
        for i, img in enumerate(rgb_fallback_frames):
            name = f"fb{i:02d}.png"
            out_p = seq_dir / name
            ok = cv2.imwrite(str(out_p), img)
            if not ok:
                raise RuntimeError(f"cv2.imwrite failed for {out_p}")
            fb_names.append(name)
    manifest: dict[str, object] = {
        "driver": "uvcvideo",
        "vendor_id": "32ac",
        "product_id": "001c",
        "serial": "TEST-CAM-SERIAL-001",
        "mock_sysfs": mock_sysfs_rel,
        "frames": fnames,
        "frame_interval_ms": frame_interval_ms,
    }
    if modality is not None:
        manifest["modality"] = modality
    if ir_available is not None:
        manifest["ir_available"] = ir_available
    if fb_names:
        manifest["rgb_fallback_frames"] = fb_names
    (seq_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n",
        encoding="utf-8",
    )
    return file_hashes


def generate_all(out_dir: pathlib.Path) -> dict[str, object]:
    out_dir.mkdir(parents=True, exist_ok=True)
    mock_sysfs = out_dir / "mock_sysfs"
    create_mock_sysfs(mock_sysfs)

    img_open = render_synthetic_face(eyes_open=True, roll_deg=0.0, brightness_delta=0)
    img_open_var = render_synthetic_face(eyes_open=True, roll_deg=0.0, brightness_delta=6)
    img_imposter = render_imposter_face(brightness_delta=0)
    img_imposter_var = render_imposter_face(brightness_delta=5)
    img_spoof = render_spoof_frame()
    img_closed = render_synthetic_face(eyes_open=False, roll_deg=0.0, brightness_delta=0)
    img_dark = render_no_face_frame()

    seqs_dir = out_dir / "sequences"
    rel_sysfs = "../../mock_sysfs"

    summary_seqs = {}
    summary_seqs["enroll"] = write_sequence(
        seqs_dir / "enroll",
        rel_sysfs,
        [img_open, img_open_var, img_open, img_open_var, img_open],
        frame_interval_ms=10,
    )
    summary_seqs["bonafide"] = write_sequence(
        seqs_dir / "bonafide",
        rel_sysfs,
        [img_open] * 5,
        frame_interval_ms=10,
    )
    summary_seqs["imposter"] = write_sequence(
        seqs_dir / "imposter",
        rel_sysfs,
        [img_imposter, img_imposter_var, img_imposter, img_imposter_var, img_imposter],
        frame_interval_ms=10,
    )
    summary_seqs["spoof"] = write_sequence(
        seqs_dir / "spoof",
        rel_sysfs,
        [img_spoof] * 5,
        frame_interval_ms=10,
    )
    summary_seqs["closed_eyes"] = write_sequence(
        seqs_dir / "closed_eyes",
        rel_sysfs,
        [img_closed] * 12,
        frame_interval_ms=40,
    )
    summary_seqs["no_face"] = write_sequence(
        seqs_dir / "no_face",
        rel_sysfs,
        [img_dark] * 10,
        frame_interval_ms=80,
    )

    def _to_ir_gray3(bgr: np.ndarray) -> np.ndarray:
        g = cv2.cvtColor(bgr, cv2.COLOR_BGR2GRAY)
        return cv2.merge([g, g, g])

    ir_open = _to_ir_gray3(img_open)
    ir_open_var = _to_ir_gray3(img_open_var)
    ir_spoof = _to_ir_gray3(img_spoof)
    ir_black = np.zeros((480, 640, 3), dtype=np.uint8)

    summary_seqs["ir_bonafide"] = write_sequence(
        seqs_dir / "ir_bonafide",
        rel_sysfs,
        [ir_open, ir_open_var, ir_open, ir_open_var, ir_open],
        frame_interval_ms=10,
        modality="ir_gray8",
        ir_available=True,
    )
    summary_seqs["ir_spoof"] = write_sequence(
        seqs_dir / "ir_spoof",
        rel_sysfs,
        [ir_spoof] * 5,
        frame_interval_ms=10,
        modality="ir_gray8",
        ir_available=True,
    )
    summary_seqs["ir_emitter_off"] = write_sequence(
        seqs_dir / "ir_emitter_off",
        rel_sysfs,
        [ir_black] * 4,
        frame_interval_ms=10,
        modality="ir_gray16",
        ir_available=True,
        rgb_fallback_frames=[img_open] * 5,
    )

    summary = {
        "mock_sysfs": str(mock_sysfs),
        "sequences": {k: len(v) for k, v in summary_seqs.items()},
        "first_frame_sha256": {k: v[0]["sha256"] for k, v in summary_seqs.items()},
    }
    (out_dir / "fixtures_summary.json").write_text(
        json.dumps(summary, indent=2) + "\n",
        encoding="utf-8",
    )
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description="Generate deterministic replay fixtures for distro E2E")
    ap.add_argument("--out-dir", required=True, help="Output directory for fixtures")
    args = ap.parse_args()

    out_dir = pathlib.Path(args.out_dir).resolve()
    summary = generate_all(out_dir)
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
