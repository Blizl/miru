# Verification & Algorithm Selection Gate (`benchmarks/SELECTION.md`)

**Status:** LOCKED (`benchmarks/selection.json`)
**Host Hardware:** Intel Core Ultra X7 358H (hybrid 16-thread CPU; Framework Laptop 13 Webcam `32ac:001c` & Logitech C922 Pro Stream Webcam `046d:085c`, `uvcvideo`)
**Date:** 2026-12-13

---

## 1. Selected Production Configuration Summary (7-Model Pipeline)

| Component | Selected Model / Strategy | Key Parameters | SHA-256 |
|---|---|---|---|
| **Detector** | `scrfd_2.5g_bnkps` | `input_size: [480, 480]`, `det_thresh: 0.5` | `bc24bb349491481c3ca793cf89306723162c280cb284c5a5e49df3760bf5c2ce` |
| **Recognizer** | `w600k_r50` | `RGB`, `arcface` `(x - 127.5) / 127.5`, `K=5` L2 centroid, `tau = 0.45` | `4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43` |
| **PAD Ensemble** | `LogitFusion(MiniFASNetV2 + MiniFASNetV1SE + ConvNeXt-Tiny-INT8 + DINOv2-Small-INT8)` | Logit weights `(0.175, 0.175, 0.325, 0.325)`, `threshold = 2.09`, `59.6 MB` total (`models-v3`) | See `selection.json` (100% **MIT / Apache-2.0**) |
| **Attention Gate** | `ocec_m` + 5-Landmark Head Pose | `1.69 MB`, `float32 [1, 3, 24, 40]` `RGB` `[0, 1]`, `eye_open_threshold = 0.30`, `1–2` threads (`allow_spinning = false`), `require_attention = true` | `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e` |
| **Execution Provider** | `onnxruntime` (`CPUExecutionProvider`) | `allow_spinning = false`, `det=8`, parallel `[rec(5) + att(2) \|\| pad(3/4)]` | `ort_dylib_sha256`: `6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f` |
| **Active Screen Flash** | Directional Left/Right Luma Illumination | `enabled_default = false`, `steps = ["left_bright", "right_bright"]`, `step_ms = 100`, `min_correlation = 0.55`, `min_shading_asymmetry = 0.08` | N/A |

---

## 2. Host Accelerator Probe & Threading Decision

Probing `openvino 2026.5.1` (`ov.Core().available_devices`) and `onnxruntime` (`ort.get_available_providers()`) on this host established:

- `ov.Core().available_devices` returns `['CPU']` only (no system Level Zero `/usr/lib/libze*` or Intel OpenCL ICDs installed; `/etc/OpenCL/vendors/` only contains `nvidia.icd`).
- `ort.get_available_providers()` returns `['AzureExecutionProvider', 'CPUExecutionProvider']`.
- **Single-model ORT vs OpenVINO CPU:** ONNX Runtime (`CPUExecutionProvider`) is faster and leaner than OpenVINO CPU across the pipeline (`convnext_tiny_liveness` INT8: `21.59 ms` on Framework 13 / `13.97 ms` desktop; `dinov2_small_liveness` INT8: `37.01 ms` on Framework 13 / `21.75 ms` desktop; `scrfd_2.5g@480`: `7.31 ms` vs `13.65 ms`; `w600k_r50`: `25.14 ms` vs `35.07 ms`).
- **Multi-session Spin Contention Fix:** Default ONNX Runtime settings (`intra_op_num_threads=0`, `session.intra_op.allow_spinning=1`) cause thread contention when 7 sessions coexist in the same daemon process. Setting `session.intra_op.allow_spinning="0"` and splitting parallel post-detection branches (`detector=8`, `recognizer=5`, `attention=2`, `pad=3–4` with `rayon::join` across heavy PAD models) eliminates thrashing.

---

## 3. Identity Verification Selection (`benchmarks/results/identity_results.md`)

All four candidates were verified on 10-fold `.bin` benchmarks with channel-order disambiguation on AgeDB-30 and CFP-FP (confirming `RGB` channel order across all models):

| Model | Channel / Norm | LFW 10-Fold | AgeDB-30 10-Fold | CFP-FP 10-Fold | ORT CPU p50 (ms) |
|---|---|---|---|---|---|
| `w600k_mbf` (Glance baseline) | RGB / `arcface` | 99.62% | 96.62% | 97.86% | 6.87 |
| **`w600k_r50` (Selected)** | **RGB / `arcface`** | **99.80%** | **98.02%** | **99.24%** | **25.14** |
| `glint360k_r100` | RGB / `arcface` | 99.82% | 98.42% | 99.14% | 78.48 |
| `adaface_ir50_webface4m` | RGB / `adaface` | 99.78% | 97.52% | 98.94% | 21.56 |

- **`w600k_r50` + `K=5` L2-normalized centroid @ unified `tau = 0.45` (`N_imp = 500,000` held-out without replacement per dataset; `1,500,000` pooled):**
  - **LFW:** `FA = 0/500,000`, `FAR = 0.00` (**95% CP upper = `5.99e-6` <= `1.0e-5`**), **`FRR = 0.05%`** (`0.00047`)
  - **AgeDB-30:** `FA = 2/500,000`, `FAR = 4.00e-6` (**95% CP upper = `1.26e-5` <= `2.0e-5`**), **`FRR = 4.44%`** (`0.04443`)
  - **CFP-FP:** `FA = 1/500,000`, `FAR = 2.00e-6` (**95% CP upper = `9.49e-6` <= `1.0e-5`**), **`FRR = 3.61%`** (`0.03608`)
  - **Pooled (`1.5M` pairs):** `FA = 3/1,500,000`, `FAR = 2.00e-6` (**`1 in 500,000`**; **95% CP upper = `5.17e-6` <= `1/100,000`**). **Mean FRR:** `2.70%` (`0.02699`).

---

## 4. Presentation Attack Detection (`models-v3` Symmetric Lighting Upgrade: `≤6.64%` APCER, `4.80%` Replay, `<4%` BPCER, `59.6 MB`, `43.48 ms`)

See [`benchmarks/HISTORY.md`](HISTORY.md) and [`benchmarks/results/cross_eval_report.json`](results/cross_eval_report.json) for full multi-era ablations across all 4 datasets.

### 4.1 Selected Models & Licensing Survey

| Paper / Source | Venue / Year | Repo / Base Model | License | Empirical / Integration Disposition |
|---|---|---|---|---|
| **ConvNeXt-Tiny** (Liu et al.) | CVPR 2022 | `timm convnext_tiny.fb_in22k_ft_in1k` fine-tuned symmetrically via [`benchmarks/train_pad.py`](train_pad.py) | **MIT** | **SELECTED (`convnext_tiny_liveness.onnx`, weight `0.325`, `models-v3`).** `id2label={0: "live", 1: "spoof"}` (`live_index=0`), `224x224` RGB `Half` norm (`scale=1.2`), MatMul+Gemm dynamic INT8 (`32.25 MiB` / `33.8 MB`), `21.59 ms` Framework 13 / `13.97 ms` desktop p50. Symmetric backlit + side-light resilient micro-texture & print detector. |
| **DINOv2-Small** (Oquab et al.) | TMLR 2024 | `facebook/dinov2-small` fine-tuned symmetrically via [`benchmarks/train_pad.py`](train_pad.py) | **Apache-2.0** | **SELECTED (`dinov2_small_liveness.onnx`, weight `0.325`, `models-v3`).** `224x224` RGB `Half` norm (`scale=1.2`), dynamic INT8 (`24.00 MiB`), `37.01 ms` Framework 13 / `21.75 ms` desktop p50. Symmetric backlit + side-light resilient global screen/replay detector (`0.9998` unseen NUAA AUC). |
| **Silent-Face-Anti-Spoofing** (`MiniFASNetV2`, `MiniFASNetV1SE`) | Open-Source FAS | [`minivision-ai/Silent-Face-Anti-Spoofing`](https://github.com/minivision-ai/Silent-Face-Anti-Spoofing) | **Apache-2.0** | **SELECTED (`2.7_80x80_MiniFASNetV2.onnx`, `4_0_0_80x80_MiniFASNetV1SE.onnx`, weights `0.175 + 0.175`).** `2.88 ms + 2.55 ms` Framework 13 ORT CPU; `80x80` BGR `[0,255]`, `scale=2.7` / `4.0`, `live_index=1` (wide context). |
| **Molkaatb / ViT-Base** (Superseded R1 baseline) | ICLR 2021 (backbone) | [`Molkaatb/Liveness_Vit`](https://huggingface.co/Molkaatb/Liveness_Vit), [`nguyenkhoa/vit_Liveness_detection_v1.0`](https://huggingface.co/nguyenkhoa/vit_Liveness_detection_v1.0) | **Apache-2.0** | **SUPERSEDED.** Earlier `feat/class3-pad-tpm2` ensemble hit `6.76%` replay APCER but suffered `413.7 MiB`, `136.80 ms` Framework p50, and `20.70% / 16.45%` single-frame BPCER. Replaced by ConvNeXt-Tiny + DINOv2-Small (`7x` smaller, `3.1x` faster, `4x` lower BPCER). |
| **MobileViTv2-Liveness** | CVPR / Open-Source | [`nguyenkhoa/mobilevitv2_Liveness_detection_v1.0`](https://huggingface.co/nguyenkhoa/mobilevitv2_Liveness_detection_v1.0) | **`other`** (Apple Sample Code License) | **REMOVED.** Non-permissive `other` license and weak cross-dataset AUC (`0.37–0.43`). |
| **FSFM / FLIP / S-Adapter / InstructFLIP / CDCN** | CVPR / ICCV / TIFS | Various | `CC-BY-NC-4.0` / `NONE` / Non-commercial | **EXCLUDED (No permissive license).** |

### 4.2 Held-Out `test_m` & Unseen Zero-Shot Cross-Dataset Results (Zero Validation/Test Leakage)

Trained strictly on disjoint CelebA-Spoof + LCC-FASD train splits (`0` overlapping subjects or filenames with `val_m`/`test_m`), calibrated strictly on `val_m`, and evaluated with a single locked threshold **`+2.09`** across all 4 datasets:

- **Selected 4-Model Weights (`models-v3`, `sum = 1.0`):** `2.7_80x80_MiniFASNetV2 = 0.175`, `4_0_0_80x80_MiniFASNetV1SE = 0.175`, `convnext_tiny_liveness (INT8) = 0.325`, `dinov2_small_liveness (INT8) = 0.325` @ **`threshold = 2.09`** (`59.6 MB` total).

| Dataset & Category | `v0.1.3` (`@ 3.50`) | `models-v2` (`@ 2.09`) | **`models-v3` Selected (`@ 2.09`)** | Target |
|---|---|---|---|---|
| **CelebA `mask` APCER** *(in-domain `test_m`)* | `0.85%` | `0.42%` | **`0.42%`** | `< 7%` |
| **CelebA `print` APCER** *(in-domain `test_m`)* | `6.90%` | `0.43%` | **`2.16%`** | `< 7%` |
| **CelebA `screen_photo` APCER** *(in-domain `test_m`)* | `12.03%` | `4.56%` | **`6.64%`** | `< 7%` |
| **LCC-FASD `eval_spoof` APCER** *(in-domain `test_m`)* | `5.40%` | `0.00%` | **`0.00%`** | `< 7%` |
| **LCC-FASD `screen_replay` APCER** *(in-domain `test_m`)* | `20.41%` | `5.54%` | **`4.80%`** | `< 7%` |
| **CelebA BPCER (Single-Frame)** | `4.42%` | `3.95%` | **`3.72%`** (`AUC 0.9944`) | `< 10%` |
| **LCC-FASD BPCER (Single-Frame)** | `11.82%` | `4.88%` | **`3.34%`** (`AUC 0.9919`) | `< 10%` |
| **Unseen CASIA-FASD** *(`N=2,408`, zero-shot)* | `0.00%` AP / `35.87%` BP | `1.55%` AP / `38.92%` BP | **`0.84%` max AP** (`0.00%` video) / **`28.77%` BP** (`AUC 0.9782`) | Zero-shot |
| **Unseen NUAA** *(`N=3,042`, zero-shot)* | `0.10%` AP / `0.27%` BP | `0.05%` AP / `25.78%` BP | **`0.05%` AP** / **`8.56%` BP** (`AUC 0.9998`) | Zero-shot |
| **Harsh Lighting Stress** *(backlit / side-light BPCER)* | — | `27.91% / 7.67%` (CelebA), `20.57% / 6.94%` (LCC) | **`9.07% / 3.95%`** (CelebA), **`11.82% / 6.43%`** (LCC) | Stress |

### 4.3 CPU Latency Comparison (`benchmarks/results/pad_results.json`)

Measured on **Framework Laptop 13** (Intel Core Ultra X7 358H, `CPUExecutionProvider`, `allow_spinning = false`) and desktop CPU (`eval_cross_pad.py`):

| PAD Configuration | Total Size | Framework 13 Parallel p50 / p95 | Framework 13 Seq p50 / p95 | Desktop Parallel p50 / p95 |
|---|---:|---:|---:|---:|
| **`v0.1.3` Baseline:** `MiniFASNet + ViT-Base + MobileViTv2` | `348.9 MB` | `126.33 / 127.62 ms` | `144.43 / 149.94 ms` | `90.82 / 99.50 ms` |
| **R1 Intermediate:** `MiniFASNet + ViT-Base + Molkaatb-INT8` | `413.7 MB` | `136.80 / 138.21 ms` | `177.56 / 180.57 ms` | `122.0 / 128.3 ms` |
| **`v0.2.0` Shipped:** `MiniFASNet + ConvNeXt-Tiny + DINOv2-Small INT8` | **`59.6 MB`** | **`43.48 / 45.56 ms`** | **`63.75 / 65.05 ms`** | **`38.76 / 41.73 ms`** |

- **Frame-2 Non-Bypass Safety:** Full MiniFASNet-only Frame-2 bypass (`fast_confirm_pad_score`) is disabled whenever any heavy model has `weight > 0.25`. Frame 1 always runs all 4 PAD models (`0.175 / 0.175 / 0.325 / 0.325`); Frame 2 always runs fresh `MiniFASNetV2 + V1SE + ConvNeXt-Tiny + ArcFace + OCEC-M` with `bbox IoU >= 0.80` (and runs fresh `DINOv2-Small` too unless Frame 1 cleared `threshold + 0.5` and every fresh Frame-2 model confirms live).

---

## 5. Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose)

- **Geometric Head Pose (`SCRFD-2.5G` 5 landmarks):** `|yaw_ratio| <= 0.30`, `0.22 <= pitch_ratio <= 0.78`, `|roll_deg| <= 25.0`.
- **Eyes-Open Model (`ocec_m.onnx`, `PINTO0309/OCEC`, MIT):** `1,693,332` bytes (`1.69 MB`), SHA-256 `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e`, `float32 [1, 3, 24, 40]` `RGB` `[0.0, 1.0]`, roll-invariant `0.40×d × 0.18×d` inter-ocular eye crop (matching `DEIMv2-Wholebody34` tight palpebral-fissure training boxes without eyebrow shadow), `eye_open_threshold = 0.30`, `intra_threads = 2` (`allow_spinning = false`), `1.23–1.49 ms` 2-eye pair p50 on Framework 13.
- **Measured Eye-Crop & Threshold Validation (`0.40×d × 0.18×d`, `eye_open_threshold = 0.30`):**
  - `LCC-FASD` live webcam (`N=239`, `d=134 px`): `47.70%` → **`77.82%`** at `0.50` (`+30.12 pp`; median min-eye `0.451` → `0.995`).
  - `CelebA-Spoof` live (`N=213`, `d=58 px`): `76.53%` → **`81.69%`** at `0.50` (`+5.16 pp`; median min-eye `0.922` → `0.999`).
  - Reference probe `AJ_Cook_0001.jpg`: `FAIL` (`0.054 / 0.007`) → **`PASS`** (`0.969 / 1.000`).
  - Framework 13 live `miru verify` E2E: `eye_open_threshold = 0.30` eliminates relaxed-gaze short-circuit stalls (previously `0.53–0.72` dips below `0.50` added `550–650 ms`), while closed-eye scans read `0.00–0.02` on both eyes and are rejected across `114/114` frames (`outcome=no_attention`, `0%` false accepts).
- **Blink-Tolerant Keep-Scanning:** Closed-eye or averted-gaze frames reset `consecutive_ok = 0` without spoof strike and return `"no_attention"` -> `PAM_IGNORE` on timeout.

---

## 6. Live Hardware Verification (`benchmarks/results/live_smoke.json` & `HISTORY.md`)

Verified on **Framework Laptop 13** (`32ac:001c`, `Laptop Webcam Module (2nd Gen)`, `uvcvideo`) and **Logitech C922 Pro Stream** (`046d:085c`):

- **Hardware Pin & Non-Contention:** `pinned_ok: true`, `pre_open_contention.uncontended = true`, `post_close_contention.uncontended = true` (`holders: []`).
- **Framework 13 Live Webcam & Lock-Screen E2E (`1920x1080` MJPG):**
  - `probe_pad_webcam.py`: `6/6` live face (`+3.684` med logit, `45.66 ms` PAD p50); `16/16` phone OLED video replay rejected (`-3.812` med logit, `43.29 ms` PAD p50).
  - Real `mirud.service` lock-screen E2E: phone video, phone photo, and printed photo all `spoof_denied` (`-8.95`, `-7.38`, `-4.10`); `7/7` lid-open & tilted-angle unlocks succeeded (`1.15 s` avg pre-warmed lid open, `831 ms` fastest, `608.7 MB` peak daemon RAM).
- **Logitech C922 Live E2E (`1920x1080` MJPG):** `12/12` live face (`+5.632`), `14/15` phone replay rejected (`0/14` 2-frame pairs passed), `12/12` close-up printed photo rejected (`-1.59`), `12/12` desk-distance printed photo rejected (`-3.34`).

---

## 7. Locked Runtime & Extensible IR Contracts (`face-core`)

1. Verify every ONNX file (all 7 models) and `libonnxruntime.so` SHA-256 against `selection.json` / config before session creation; refuse unverified files (fail-closed).
2. Open `/dev/video*` strictly via USB VID/PID/serial + `uvcvideo` (`sysfs` verification, rejecting `v4l2loopback`) on-demand per auth/enroll/test session, releasing FD immediately (`VIDIOC_STREAMOFF` + `close`) after completion.
3. Enforce `K=5` L2-normalized centroid matching (`cosine >= 0.45`).
4. Compute PAD score in logit space across all 4 MIT/Apache-2.0 PAD models (`0.175 V2 + 0.175 V1SE + 0.325 ConvNeXt-Tiny-INT8 + 0.325 DINOv2-Small-INT8 >= 2.09`), with `FrameModality` (`Rgb`, `IrGray8`, `IrGray16`), `CameraModality` (`Rgb` default, `Ir`, `Auto`), and `PadModality` (`Rgb` default, `Ir`, `Any`) so future IR sensors plug in cleanly without altering RGB defaults.
5. Disable Frame-2 heavy-model bypass whenever any heavy PAD model has `weight > 0.25`.
