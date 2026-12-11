#!/usr/bin/env python3
"""QEMU QMP graphical display recorder, input driver, and ffmpeg encoder.

Works over a QEMU QMP Unix domain socket (-qmp unix:/path/qmp.sock,server,nowait)
with zero guest display dependencies (works for Wayland, X11, GDM, Cinnamon,
COSMIC, KDE/SDDM, etc.).
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import signal
import socket
import subprocess
import sys
import time
from typing import Any


class QmpClient:
    def __init__(self, sock_path: str, timeout: float = 15.0) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(timeout)
        self.sock.connect(sock_path)
        self._buf = b""
        # Read QMP greeting
        _ = self._read_msg()
        # Negotiate capabilities
        self.execute("qmp_capabilities")

    def _read_msg(self) -> dict[str, Any]:
        while b"\n" not in self._buf:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("QMP socket closed")
            self._buf += chunk
        line, self._buf = self._buf.split(b"\n", 1)
        return json.loads(line.decode("utf-8", errors="replace"))

    def execute(self, cmd: str, arguments: dict[str, Any] | None = None) -> Any:
        payload: dict[str, Any] = {"execute": cmd}
        if arguments is not None:
            payload["arguments"] = arguments
        raw = (json.dumps(payload) + "\n").encode("utf-8")
        self.sock.sendall(raw)
        while True:
            msg = self._read_msg()
            if "event" in msg:
                continue
            if "error" in msg:
                raise RuntimeError(f"QMP {cmd} failed: {msg['error']}")
            if "return" in msg:
                return msg["return"]

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


def cmd_screenshot(args: argparse.Namespace) -> int:
    out = pathlib.Path(args.out).resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    client = QmpClient(args.qmp)
    try:
        client.execute("screendump", {"filename": str(out)})
    finally:
        client.close()
    return 0


def cmd_send_key(args: argparse.Namespace) -> int:
    keys = [{"type": "qcode", "data": k} for k in args.keys.split("+") if k]
    client = QmpClient(args.qmp)
    try:
        client.execute("send-key", {"keys": keys, "hold-time": args.hold_ms})
    finally:
        client.close()
    return 0


def cmd_mouse_click(args: argparse.Namespace) -> int:
    # Absolute coordinates in QEMU usb-tablet space: 0..32767
    ax = int(round(max(0.0, min(1.0, args.x)) * 32767))
    ay = int(round(max(0.0, min(1.0, args.y)) * 32767))
    client = QmpClient(args.qmp)
    try:
        client.execute(
            "input-send-event",
            {
                "events": [
                    {"type": "abs", "data": {"axis": "x", "value": ax}},
                    {"type": "abs", "data": {"axis": "y", "value": ay}},
                ]
            },
        )
        time.sleep(0.15)
        if not args.move_only:
            client.execute(
                "input-send-event",
                {"events": [{"type": "btn", "data": {"down": True, "button": "left"}}]},
            )
            time.sleep(0.08)
            client.execute(
                "input-send-event",
                {"events": [{"type": "btn", "data": {"down": False, "button": "left"}}]},
            )
    finally:
        client.close()
    return 0


def cmd_record(args: argparse.Namespace) -> int:
    out_dir = pathlib.Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.pid_file:
        pathlib.Path(args.pid_file).write_text(f"{os.getpid()}\n", encoding="utf-8")

    stop = False

    def _handle_stop(_signum: int, _frame: Any) -> None:
        nonlocal stop
        stop = True

    signal.signal(signal.SIGTERM, _handle_stop)
    signal.signal(signal.SIGINT, _handle_stop)

    interval = 1.0 / max(1.0, float(args.fps))
    max_sec = float(args.max_seconds)
    start = time.monotonic()
    idx = 0
    client = QmpClient(args.qmp, timeout=30.0)
    try:
        while not stop:
            now = time.monotonic()
            if max_sec > 0 and (now - start) >= max_sec:
                break
            frame_path = out_dir / f"frame_{idx:05d}.ppm"
            try:
                client.execute("screendump", {"filename": str(frame_path)})
                if frame_path.exists() and frame_path.stat().st_size > 64:
                    idx += 1
            except Exception as exc:
                print(f"[qmp_recorder] screendump error at frame {idx}: {exc}", file=sys.stderr)
                time.sleep(0.2)
                continue
            elapsed = time.monotonic() - now
            sleep_for = interval - elapsed
            if sleep_for > 0:
                time.sleep(sleep_for)
    finally:
        client.close()
        if args.pid_file:
            try:
                pathlib.Path(args.pid_file).unlink(missing_ok=True)
            except OSError:
                pass
    print(f"[qmp_recorder] Captured {idx} frames into {out_dir}")
    return 0


def cmd_encode(args: argparse.Namespace) -> int:
    frames_dir = pathlib.Path(args.frames_dir).resolve()
    out_mp4 = pathlib.Path(args.out).resolve()
    out_mp4.parent.mkdir(parents=True, exist_ok=True)

    frames = sorted(frames_dir.glob("frame_*.ppm"))
    if not frames:
        raise RuntimeError(f"No PPM frames found in {frames_dir}")

    # Normalize to sequential numbering in case a frame was skipped
    vf_parts = ["scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2:black"]
    if args.title:
        # Clean subtle bottom-left badge using ffmpeg drawtext if font exists
        font_candidates = [
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Bold.ttf",
        ]
        font_file = next((f for f in font_candidates if pathlib.Path(f).is_file()), "")
        safe_title = args.title.replace("\\", "\\\\").replace(":", "\\:").replace("'", "\\'")
        font_opt = f"fontfile='{font_file}':" if font_file else ""
        vf_parts.append(
            f"drawbox=x=18:y=ih-52:w=iw-36:h=36:color=black@0.62:t=fill"
        )
        vf_parts.append(
            f"drawtext={font_opt}text='{safe_title}':fontcolor=white:fontsize=18:x=32:y=ih-42"
        )

    vf = ",".join(vf_parts)
    cmd = [
        "ffmpeg",
        "-y",
        "-framerate",
        str(args.fps),
        "-i",
        str(frames_dir / "frame_%05d.ppm"),
        "-vf",
        vf,
        "-r",
        "30",
        "-c:v",
        "libx264",
        "-profile:v",
        "high",
        "-level:v",
        "4.1",
        "-preset",
        "medium",
        "-crf",
        "20",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
        str(out_mp4),
    ]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        # Retry without drawtext in case ffmpeg lacks libfreetype
        cmd_plain = [
            "ffmpeg",
            "-y",
            "-framerate",
            str(args.fps),
            "-i",
            str(frames_dir / "frame_%05d.ppm"),
            "-vf",
            "scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2:black",
            "-r",
            "30",
            "-c:v",
            "libx264",
            "-profile:v",
            "high",
            "-level:v",
            "4.1",
            "-preset",
            "medium",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            str(out_mp4),
        ]
        res2 = subprocess.run(cmd_plain, capture_output=True, text=True)
        if res2.returncode != 0:
            raise RuntimeError(f"ffmpeg failed:\n{res.stderr}\n{res2.stderr}")

    # Extract 4 verification keyframes directly from the FINAL encoded MP4 (including any title badge)
    if args.keyframes_dir:
        kf_dir = pathlib.Path(args.keyframes_dir).resolve()
        kf_dir.mkdir(parents=True, exist_ok=True)
        total_sec = len(frames) / max(1.0, float(args.fps))
        picks = [
            ("01_lockscreen.png", max(0.0, total_sec * 0.12)),
            ("02_verifying.png", max(0.0, total_sec * 0.28)),
            ("03_homescreen.png", max(0.0, total_sec * 0.52)),
            ("04_auth_logs.png", max(0.0, total_sec * 0.88)),
        ]
        for label, ts in picks:
            subprocess.run(
                ["ffmpeg", "-y", "-ss", f"{ts:.2f}", "-i", str(out_mp4), "-frames:v", "1", str(kf_dir / label)],
                capture_output=True,
                check=False,
            )

    size_kb = out_mp4.stat().st_size // 1024
    print(f"[qmp_recorder] Encoded {out_mp4} ({size_kb} KiB, {len(frames)} frames @ {args.fps} fps)")
    return 0


def main() -> int:
    p = argparse.ArgumentParser(description="QEMU QMP graphical display recorder")
    sub = p.add_subparsers(dest="cmd", required=True)

    s_shot = sub.add_parser("screenshot")
    s_shot.add_argument("--qmp", required=True)
    s_shot.add_argument("--out", required=True)
    s_shot.set_defaults(func=cmd_screenshot)

    s_key = sub.add_parser("send-key")
    s_key.add_argument("--qmp", required=True)
    s_key.add_argument("--keys", required=True, help="QEMU qcodes joined with '+', e.g. ret, spc, ctrl+alt+l")
    s_key.add_argument("--hold-ms", type=int, default=80)
    s_key.set_defaults(func=cmd_send_key)

    s_click = sub.add_parser("mouse-click")
    s_click.add_argument("--qmp", required=True)
    s_click.add_argument("--x", type=float, required=True, help="Normalized X 0.0..1.0")
    s_click.add_argument("--y", type=float, required=True, help="Normalized Y 0.0..1.0")
    s_click.add_argument("--move-only", action="store_true")
    s_click.set_defaults(func=cmd_mouse_click)

    s_rec = sub.add_parser("record")
    s_rec.add_argument("--qmp", required=True)
    s_rec.add_argument("--out-dir", required=True)
    s_rec.add_argument("--fps", type=float, default=10.0)
    s_rec.add_argument("--max-seconds", type=float, default=45.0)
    s_rec.add_argument("--pid-file", default="")
    s_rec.set_defaults(func=cmd_record)

    s_enc = sub.add_parser("encode")
    s_enc.add_argument("--frames-dir", required=True)
    s_enc.add_argument("--fps", type=float, default=10.0)
    s_enc.add_argument("--out", required=True)
    s_enc.add_argument("--title", default="")
    s_enc.add_argument("--keyframes-dir", default="")
    s_enc.set_defaults(func=cmd_encode)

    args = p.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
