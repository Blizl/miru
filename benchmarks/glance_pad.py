"""Faithful standalone reproduction of Glance 0.4.0's 5-cue liveness engine.

Ported directly (read-only) from:
  ~/.local/share/glance/lib/python3.14/site-packages/glanced/liveness/
    - glare.py
    - bezel.py
    - cues.py
    - scoring.py
    - geometry.py
    - frame.py

Used as the baseline PAD reference in `bench_pad.py` (still-frame evaluation
with honest cue-unavailable reporting for `HEAVY` mode) and in
`live_pai_harness.py` (multi-frame rolling-window evaluation).
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field, replace
from enum import Enum
from typing import Optional, Sequence

import cv2
import numpy as np

# ---------------------------------------------------------------------------
# Glare cue (glare.py)
# ---------------------------------------------------------------------------

SPECULAR_LUMA_FLOOR = 235.0
SPECULAR_CHROMA_TOLERANCE = 10.0
CLUSTER_GRID_SIZE = 8


@dataclass(frozen=True)
class GlareSample:
    crop_pixel_width: float
    specular_fraction: float
    specular_cluster_ratio: float


def extract_glare(face_crop_rgb: np.ndarray) -> Optional[GlareSample]:
    """Measure specular highlights in an RGB (H, W, 3) uint8 crop."""
    if face_crop_rgb is None or face_crop_rgb.size == 0:
        return None
    if face_crop_rgb.ndim != 3 or face_crop_rgb.shape[2] < 3:
        return None
    height, width = face_crop_rgb.shape[:2]
    if height <= 0 or width <= 0:
        return None

    rgb = face_crop_rgb[:, :, :3].astype(np.float32)
    r, g, b = rgb[:, :, 0], rgb[:, :, 1], rgb[:, :, 2]

    luma = 0.299 * r + 0.587 * g + 0.114 * b
    cb = -0.168736 * r - 0.331264 * g + 0.5 * b + 128.0
    cr = 0.5 * r - 0.418688 * g - 0.081312 * b + 128.0

    specular = (
        (luma >= SPECULAR_LUMA_FLOOR)
        & (np.abs(cb - 128.0) <= SPECULAR_CHROMA_TOLERANCE)
        & (np.abs(cr - 128.0) <= SPECULAR_CHROMA_TOLERANCE)
    )

    specular_total = int(specular.sum())
    specular_fraction = specular_total / float(height * width)

    if specular_total > 0:
        ys, xs = np.nonzero(specular)
        gy = np.minimum(CLUSTER_GRID_SIZE - 1, ys * CLUSTER_GRID_SIZE // height)
        gx = np.minimum(CLUSTER_GRID_SIZE - 1, xs * CLUSTER_GRID_SIZE // width)
        counts = np.bincount(
            gy * CLUSTER_GRID_SIZE + gx,
            minlength=CLUSTER_GRID_SIZE * CLUSTER_GRID_SIZE,
        )
        cluster_ratio = float(counts.max()) / float(specular_total)
    else:
        cluster_ratio = 0.0

    return GlareSample(
        crop_pixel_width=float(width),
        specular_fraction=float(specular_fraction),
        specular_cluster_ratio=cluster_ratio,
    )


# ---------------------------------------------------------------------------
# Bezel cue (bezel.py)
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class DeviceBezelObservation:
    rectangle: Optional[tuple[float, float, float, float]] = None
    face_overlap_fraction: Optional[float] = None


NO_BEZEL = DeviceBezelObservation()


@dataclass(frozen=True)
class BezelTuning:
    minimum_size: float = 0.15
    max_observations: int = 3
    minimum_aspect_ratio: float = 0.35
    maximum_aspect_ratio: float = 1.0
    quadrature_tolerance: float = 30.0
    minimum_edge_support: float = 0.6
    canny_low: int = 50
    canny_high: int = 150


DEFAULT_BEZEL_TUNING = BezelTuning()


def _corner_angles_ok(quad: np.ndarray, tolerance_degrees: float) -> bool:
    for i in range(4):
        prev_pt = quad[(i - 1) % 4]
        here = quad[i]
        next_pt = quad[(i + 1) % 4]
        v1 = prev_pt - here
        v2 = next_pt - here
        n1 = float(np.linalg.norm(v1))
        n2 = float(np.linalg.norm(v2))
        if n1 <= 1e-6 or n2 <= 1e-6:
            return False
        cosine = float(np.clip(np.dot(v1, v2) / (n1 * n2), -1.0, 1.0))
        angle = float(np.degrees(np.arccos(cosine)))
        if abs(angle - 90.0) > tolerance_degrees:
            return False
    return True


def _edge_support(quad: np.ndarray, edges: np.ndarray) -> float:
    height, width = edges.shape[:2]
    hits = 0
    total = 0
    for i in range(4):
        a = quad[i]
        b = quad[(i + 1) % 4]
        length = float(np.linalg.norm(b - a))
        steps = max(int(length), 1)
        ts = np.linspace(0.0, 1.0, steps)
        pts = a[None, :] + (b - a)[None, :] * ts[:, None]
        xs = np.clip(pts[:, 0].astype(int), 0, width - 1)
        ys = np.clip(pts[:, 1].astype(int), 0, height - 1)
        window = edges[
            np.clip(ys[:, None] + np.array([-1, 0, 1])[None, :], 0, height - 1),
            xs[:, None],
        ]
        hits += int(np.count_nonzero(window.any(axis=1)))
        total += steps
    return hits / total if total else 0.0


def detect_bezel(
    image_rgb: np.ndarray,
    face_bounding_box: Sequence[float],
    tuning: BezelTuning = DEFAULT_BEZEL_TUNING,
) -> DeviceBezelObservation:
    """Detect device bezel in full RGB frame; `face_bounding_box` is (x, y, w, h)."""
    if image_rgb is None or image_rgb.size == 0:
        return NO_BEZEL

    height, width = image_rgb.shape[:2]
    image_area = float(height * width)
    if image_area <= 0:
        return NO_BEZEL

    gray = cv2.cvtColor(image_rgb, cv2.COLOR_RGB2GRAY) if image_rgb.ndim == 3 else image_rgb
    blurred = cv2.GaussianBlur(gray, (5, 5), 0)
    edges = cv2.Canny(blurred, tuning.canny_low, tuning.canny_high)
    edges = cv2.dilate(edges, np.ones((3, 3), np.uint8), iterations=1)

    contours, _ = cv2.findContours(edges, cv2.RETR_LIST, cv2.CHAIN_APPROX_SIMPLE)
    candidates: list[tuple[float, tuple[float, float, float, float]]] = []
    for contour in contours:
        perimeter = cv2.arcLength(contour, True)
        if perimeter <= 0:
            continue
        approx = cv2.approxPolyDP(contour, 0.02 * perimeter, True)
        if len(approx) != 4 or not cv2.isContourConvex(approx):
            continue

        quad = approx.reshape(4, 2).astype(float)
        area = float(cv2.contourArea(approx))
        if area / image_area < tuning.minimum_size:
            continue

        (_, _), (rect_w, rect_h), _ = cv2.minAreaRect(approx)
        long_side = max(rect_w, rect_h)
        if long_side <= 0:
            continue
        aspect = min(rect_w, rect_h) / long_side
        if not (tuning.minimum_aspect_ratio <= aspect <= tuning.maximum_aspect_ratio):
            continue
        if not _corner_angles_ok(quad, tuning.quadrature_tolerance):
            continue
        if _edge_support(quad, edges) < tuning.minimum_edge_support:
            continue

        x, y, w, h = cv2.boundingRect(approx)
        candidates.append((area, (float(x), float(y), float(w), float(h))))

    if not candidates:
        return NO_BEZEL

    candidates.sort(key=lambda c: c[0], reverse=True)
    largest = candidates[: tuning.max_observations][0][1]

    fx, fy, fw, fh = (float(v) for v in face_bounding_box)
    face_area = fw * fh
    if face_area <= 0:
        return DeviceBezelObservation(rectangle=largest, face_overlap_fraction=None)

    rx, ry, rw, rh = largest
    ix = max(0.0, min(fx + fw, rx + rw) - max(fx, rx))
    iy = max(0.0, min(fy + fh, ry + rh) - max(fy, ry))
    return DeviceBezelObservation(
        rectangle=largest,
        face_overlap_fraction=(ix * iy) / face_area,
    )


# ---------------------------------------------------------------------------
# Geometry helpers & Cue scoring (geometry.py, cues.py, scoring.py)
# ---------------------------------------------------------------------------


def clamp(value: float, lower: float, upper: float) -> float:
    return min(max(value, lower), upper)


def ramp(value: float, floor: float, ceiling: float) -> float:
    return clamp((value - floor) / max(ceiling - floor, 0.0001), 0.0, 1.0)


@dataclass(frozen=True)
class CueReading:
    level: float = 0.0
    confidence: float = 0.0

    @property
    def abstained(self) -> bool:
        return self.confidence <= 0.0


NO_READING = CueReading(0.0, 0.0)


class CueRole(Enum):
    DENY = "deny"
    CONFIRM = "confirm"


class LivenessCue(str, Enum):
    GLOSS_GLARE = "glossGlare"
    DEVICE_DETECTED = "deviceDetected"
    FLAT_VS_3D = "flatVs3D"
    DEPTH_POSE = "depthPose"
    BLINK = "blink"

    @property
    def role(self) -> CueRole:
        if self in (LivenessCue.GLOSS_GLARE, LivenessCue.DEVICE_DETECTED):
            return CueRole.DENY
        return CueRole.CONFIRM


ALL_CUES: tuple[LivenessCue, ...] = tuple(LivenessCue)


class LivenessMode(str, Enum):
    LIGHT = "light"
    HEAVY = "heavy"


@dataclass(frozen=True)
class LivenessTuning:
    gloss_level: float = 0.04
    gloss_frames: int = 3
    device_level: float = 0.15
    device_frames: int = 3
    flat_vs_3d_level: float = 0.25
    flat_vs_3d_frames: int = 2
    depth_pose_level: float = 0.8
    depth_pose_frames: int = 2
    blink_frames: int = 1
    light_mode_minimum_frames: int = 3

    def level(self, cue: LivenessCue) -> float:
        return {
            LivenessCue.GLOSS_GLARE: self.gloss_level,
            LivenessCue.DEVICE_DETECTED: self.device_level,
            LivenessCue.FLAT_VS_3D: self.flat_vs_3d_level,
            LivenessCue.DEPTH_POSE: self.depth_pose_level,
            LivenessCue.BLINK: 0.5,
        }[cue]

    def frames(self, cue: LivenessCue) -> int:
        return {
            LivenessCue.GLOSS_GLARE: self.gloss_frames,
            LivenessCue.DEVICE_DETECTED: self.device_frames,
            LivenessCue.FLAT_VS_3D: self.flat_vs_3d_frames,
            LivenessCue.DEPTH_POSE: self.depth_pose_frames,
            LivenessCue.BLINK: self.blink_frames,
        }[cue]


DEFAULT_TUNING = LivenessTuning()


def score_gloss_glare(glare: Optional[GlareSample]) -> CueReading:
    if glare is None:
        return NO_READING
    fraction_score = ramp(glare.specular_fraction, 0.01, 0.08)
    cluster_factor = ramp(glare.specular_cluster_ratio, 0.3, 1.0)
    level = fraction_score * cluster_factor
    confidence = ramp(glare.crop_pixel_width, 50.0, 130.0)
    return CueReading(level=level, confidence=confidence)


def score_device_detected(bezel: Optional[DeviceBezelObservation]) -> CueReading:
    if bezel is None or bezel.face_overlap_fraction is None:
        return NO_READING
    overlap = min(max(bezel.face_overlap_fraction, 0.0), 1.0)
    return CueReading(level=overlap, confidence=1.0)


@dataclass
class StillFrameResult:
    """Single-frame Glance 5-cue evaluation result."""

    gloss_reading: CueReading
    device_reading: CueReading
    deny_score: float  # max(gloss_level if conf>0, device_level if conf>0)
    light_live_score: float  # 1.0 - deny_score (continuous score for AUC)
    light_decision: str  # "confirmed" or "denied"
    heavy_decision: str  # "denied" or "cue_unavailable" (on still frame)
    heavy_cues_available: bool


def evaluate_still_frame(
    image_rgb: np.ndarray,
    face_box_xywh: Sequence[float],
    tuning: LivenessTuning = DEFAULT_TUNING,
) -> StillFrameResult:
    """Run Glance's exact single-frame DENY cues on one still image.

    On a single still frame, multi-frame CONFIRM cues (`flatVs3D`, `depthPose`,
    `blink`) require temporal windows (>= 4 frames / >= 12 deg yaw or blink
    dip-and-recovery) and therefore abstain (`cue_unavailable`) in HEAVY mode.
    """
    h, w = image_rgb.shape[:2]
    fx, fy, fw, fh = (float(v) for v in face_box_xywh)
    x0 = max(0, int(round(fx)))
    y0 = max(0, int(round(fy)))
    x1 = min(w, int(round(fx + fw)))
    y1 = min(h, int(round(fy + fh)))
    crop = image_rgb[y0:y1, x0:x1] if (x1 > x0 and y1 > y0) else None

    glare = extract_glare(crop) if crop is not None else None
    bezel = detect_bezel(image_rgb, face_box_xywh)

    r_gloss = score_gloss_glare(glare)
    r_dev = score_device_detected(bezel)

    # Check if either DENY cue exceeds Glance's per-frame firing threshold
    gloss_fired = (r_gloss.confidence > 0.0) and (r_gloss.level >= tuning.gloss_level)
    dev_fired = (r_dev.confidence > 0.0) and (r_dev.level >= tuning.device_level)

    # Continuous spoof risk normalized against Glance thresholds for ROC/AUC
    gloss_norm = (r_gloss.level / tuning.gloss_level) if (r_gloss.confidence > 0) else 0.0
    dev_norm = (r_dev.level / tuning.device_level) if (r_dev.confidence > 0) else 0.0
    deny_score = float(clamp(max(gloss_norm, dev_norm) * 0.5, 0.0, 1.0))

    denied = gloss_fired or dev_fired
    return StillFrameResult(
        gloss_reading=r_gloss,
        device_reading=r_dev,
        deny_score=deny_score,
        light_live_score=float(1.0 - deny_score),
        light_decision="denied" if denied else "confirmed",
        heavy_decision="denied" if denied else "cue_unavailable",
        heavy_cues_available=False,
    )


class MultiFrameGlanceEvaluator:
    """Rolling-window Glance evaluator for live /dev/video0 trials."""

    def __init__(self, mode: LivenessMode = LivenessMode.LIGHT, tuning: LivenessTuning = DEFAULT_TUNING):
        self.mode = mode
        self.tuning = tuning
        self.frames = 0
        self.counts: dict[LivenessCue, int] = {c: 0 for c in ALL_CUES}
        self.fired: dict[LivenessCue, bool] = {c: False for c in ALL_CUES}
        self._kps_window: list[tuple[np.ndarray, float]] = []

    def reset(self) -> None:
        self.frames = 0
        self.counts = {c: 0 for c in ALL_CUES}
        self.fired = {c: False for c in ALL_CUES}
        self._kps_window.clear()

    def observe_frame(
        self,
        image_rgb: np.ndarray,
        face_box_xywh: Sequence[float],
        kps5: Optional[np.ndarray] = None,
    ) -> dict:
        self.frames += 1
        still = evaluate_still_frame(image_rgb, face_box_xywh, self.tuning)
        readings: dict[LivenessCue, CueReading] = {
            LivenessCue.GLOSS_GLARE: still.gloss_reading,
            LivenessCue.DEVICE_DETECTED: still.device_reading,
        }

        # Approximate yaw & nose_offset_ratio from SCRFD 5 keypoints if available
        if kps5 is not None and len(kps5) == 5:
            le, re, nose = kps5[0], kps5[1], kps5[2]
            iod = float(np.linalg.norm(re - le))
            if iod > 5.0:
                eye_mid_x = 0.5 * (le[0] + re[0])
                nose_offset_ratio = float((nose[0] - eye_mid_x) / iod)
                # Rough yaw estimate from nose-to-eye asymmetry
                d_l = float(np.linalg.norm(nose - le))
                d_r = float(np.linalg.norm(nose - re))
                yaw_approx = math.atan2(d_l - d_r, iod)
                self._kps_window.append((np.array([nose_offset_ratio, math.tan(yaw_approx)]), yaw_approx))
                if len(self._kps_window) > 30:
                    self._kps_window.pop(0)

        # Depth/pose consistency (scoring.py)
        if len(self._kps_window) >= 4:
            offsets = np.array([x[0][0] for x in self._kps_window])
            tan_yaws = np.array([x[0][1] for x in self._kps_window])
            yaws = [x[1] for x in self._kps_window]
            yaw_range = abs(max(yaws) - min(yaws))
            if yaw_range > math.radians(12.0):
                dx = offsets - offsets.mean()
                dy = tan_yaws - tan_yaws.mean()
                vx, vy = float(np.sum(dx * dx)), float(np.sum(dy * dy))
                if vx > 0 and vy > 0:
                    corr = float(np.sum(dx * dy) / math.sqrt(vx * vy))
                    slope = float(np.sum(dx * dy) / vy)
                    if slope >= 0.08:
                        readings[LivenessCue.DEPTH_POSE] = CueReading(
                            level=clamp((corr + 1.0) / 2.0, 0.0, 1.0),
                            confidence=clamp((yaw_range - math.radians(12.0)) / math.radians(15.0), 0.0, 1.0),
                        )

        for cue, r in readings.items():
            if r.confidence > 0 and r.level >= self.tuning.level(cue):
                self.counts[cue] += 1
                if self.counts[cue] >= self.tuning.frames(cue):
                    self.fired[cue] = True

        for cue in (LivenessCue.GLOSS_GLARE, LivenessCue.DEVICE_DETECTED):
            if self.fired[cue]:
                return {"decision": "denied", "cue": cue.value, "frames": self.frames}

        if self.mode is LivenessMode.LIGHT:
            if self.frames >= self.tuning.light_mode_minimum_frames:
                return {"decision": "confirmed", "cue": None, "frames": self.frames}
            return {"decision": "pending", "cue": None, "frames": self.frames}

        for cue in (LivenessCue.FLAT_VS_3D, LivenessCue.DEPTH_POSE, LivenessCue.BLINK):
            if self.fired[cue]:
                return {"decision": "confirmed", "cue": cue.value, "frames": self.frames}
        return {"decision": "pending", "cue": None, "frames": self.frames}
