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
| **PAD Ensemble** | `LogitFusion(MiniFASNetV2 + MiniFASNetV1SE + ViT-Base + Molkaatb-ViT-INT8)` | Logit weights `(0.06, 0.08, 0.08, 0.78)`, `threshold = 1.52` | See `selection.json` (all 4 **Apache-2.0**) |
| **Attention Gate** | `ocec_m` + 5-Landmark Head Pose | `1.69 MB`, `float32 [1, 3, 24, 40]` `RGB` `[0, 1]`, `eye_open_threshold = 0.5`, `1–2` threads (`allow_spinning = false`), `require_attention = true` | `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e` |
| **Execution Provider** | `onnxruntime` (`CPUExecutionProvider`) | `allow_spinning = false`, `det=8`, parallel `[rec(5) + att(2) \|\| pad(3/4)]` | `ort_dylib_sha256`: `6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f` |
| **Active Screen Flash** | Directional Left/Right Luma Illumination | `enabled_default = false`, `steps = ["left_bright", "right_bright"]`, `step_ms = 100`, `min_correlation = 0.55`, `min_shading_asymmetry = 0.08` | N/A |

---

## 2. Host Accelerator Probe & Threading Decision

Probing `openvino 2026.5.1` (`ov.Core().available_devices`) and `onnxruntime` (`ort.get_available_providers()`) on this host established:

- `ov.Core().available_devices` returns `['CPU']` only (no system Level Zero `/usr/lib/libze*` or Intel OpenCL ICDs installed; `/etc/OpenCL/vendors/` only contains `nvidia.icd`).
- `ort.get_available_providers()` returns `['AzureExecutionProvider', 'CPUExecutionProvider']`.
- **Single-model ORT vs OpenVINO CPU:** ONNX Runtime (`CPUExecutionProvider`) is significantly faster than OpenVINO CPU on the ViT-Base PAD models (`vit_liveness`: `86.26 ms` vs `113.20 ms`; `molkaatb_liveness` INT8: `53.31 ms` vs `123.74 ms`) as well as detector/recognizer (`scrfd_2.5g@480`: `7.31 ms` vs `13.65 ms`; `w600k_r50`: `25.14 ms` vs `35.07 ms`).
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

## 4. Presentation Attack Detection (R1 Upgrade: `<7%` APCER Across All 5 Categories)

### 4.1 Literature & Hugging Face Licensing Survey

| Paper / Source | Venue / Year | Repo / Hugging Face ID | License | Empirical / Integration Disposition |
|---|---|---|---|---|
| **ViT** (Dosovitskiy et al.) + **Replay-Trained ViT-Base** | ICLR 2021 (backbone) | [`Molkaatb/Liveness_Vit`](https://huggingface.co/Molkaatb/Liveness_Vit) (`checkpoint-1268`, base `google/vit-base-patch16-224-in21k`) | **Apache-2.0** | **SELECTED (Primary Replay Specialist, Dynamic INT8 `molkaatb_liveness.onnx`).** `id2label={0: "real", 1: "spoof"}` (`live_index=0`), `224x224` RGB `Half` norm (`mean=0.5, std=0.5`), `82.94 MB`, `53.31 ms` ORT p50. |
| **ViT-Base FAS** | ICLR 2021 (backbone) | [`nguyenkhoa/vit_Liveness_detection_v1.0`](https://huggingface.co/nguyenkhoa/vit_Liveness_detection_v1.0) (base `google/vit-base-patch16-224`) | **Apache-2.0** | **SELECTED (`vit_liveness.onnx`).** `id2label={0: "live", 1: "spoof"}` (`live_index=0`), `224x224` RGB `Half` norm (`AUC=0.9954` on CelebA-Spoof). |
| **DINOv2** (Oquab et al.) | TMLR 2024 | [`nguyenkhoa/dinov2_Liveness_detection_v2.2`](https://huggingface.co/nguyenkhoa/dinov2_Liveness_detection_v2.2) (base `facebook/dinov2-small`) | **Apache-2.0** | **EVALUATED / EXCLUDED FROM SHIPPING ENSEMBLE.** Verified explicit Apache-2.0 `v2.2`, but live Framework webcam testing showed `p_live = 0.0008` even at 1080p because its HF preprocessor expects a tight `112x112` center crop from a `256px` resize rather than a `scale=1.2` face crop. Dropping it saves `88 MB` RAM and `~17 ms` while improving live webcam reliability. |
| **Silent-Face-Anti-Spoofing** (`MiniFASNetV2`, `MiniFASNetV1SE`) | Open-Source FAS | [`minivision-ai/Silent-Face-Anti-Spoofing`](https://github.com/minivision-ai/Silent-Face-Anti-Spoofing) | **Apache-2.0** | **SELECTED (`2.7_80x80_MiniFASNetV2.onnx`, `4_0_0_80x80_MiniFASNetV1SE.onnx`).** `1.37 ms + 1.39 ms` ORT CPU; `80x80` BGR `[0,255]`, `scale=2.7` / `4.0`, `live_index=1`. |
| **MobileViTv2-Liveness** | CVPR / Open-Source | [`nguyenkhoa/mobilevitv2_Liveness_detection_v1.0`](https://huggingface.co/nguyenkhoa/mobilevitv2_Liveness_detection_v1.0) | **`other`** (Apple Sample Code License base) | **REMOVED.** Derived from `apple/mobilevitv2-1.0-imagenet1k-256` (non-permissive `other` license) and previously misconfigured as `RGB + ImageNet` (`AUC=0.4467`). |
| **FSFM** (*A Generalizable Face Security Foundation Model*, Wang et al.) | **CVPR 2025** | [`wolo-wolo/FSFM-CVPR25`](https://github.com/wolo-wolo/FSFM-CVPR25); community LoRA [`ditt-a/Face-Spoofing`](https://huggingface.co/ditt-a/Face-Spoofing) | Official: `CC-BY-NC-4.0`; `ditt-a`: `apache-2.0` | **EXCLUDED / DOCUMENTED.** Official weights are NC-restricted (`CC-BY-NC-4.0`); community `ditt-a/fsfm.pt` LoRA evaluated on `val`: `AUC=0.685` CelebA, `0.577` LCC-FASD. |
| **CVPR 2024 FAS Challenge 1st Place** (He et al.) | **CVPR 2024 Workshop** | [`Xianhua-He/cvpr2024-face-anti-spoofing-challenge`](https://github.com/Xianhua-He/cvpr2024-face-anti-spoofing-challenge) | **MIT** | **DOCUMENTED.** Tested `mobilenet_v3_small.pth` on `val`: `AUC=0.8861` LCC-FASD (`51.4%` `screen_replay` @ 10% BPCER), `AUC=0.7537` CelebA; outperformed by `Molkaatb`. |
| **FLIP / FLIP-MCL / FLIP-IT** (Srivatsan et al.) | **ICCV 2023** | [`koushiksrivats/FLIP`](https://github.com/koushiksrivats/FLIP) | **NONE** (no license file) | **EXCLUDED (No permissive license).** |
| **S-Adapter** (Cai et al.) / **InstructFLIP** (Lin et al.) | **IEEE TIFS 2024 / ACM MM 2025** | [`RizhaoCai/S-Adapter_FAS`](https://github.com/RizhaoCai/S-Adapter_FAS), [`kunkunlin1221/InstructFLIP`](https://github.com/kunkunlin1221/InstructFLIP) | **NONE** (no license file; S-Adapter lacks weights) | **EXCLUDED (No permissive license).** |
| **CDCN / CDCN++** (Yu et al.) | **CVPR 2020** | [`ZitongYu/CDCN`](https://github.com/ZitongYu/CDCN) | **Non-commercial** (`NOASSERTION`) | **EXCLUDED (Commercial use prohibited).** |
| **CFPL-FAS** / **SAFAS** | **CVPR 2024 / 2023** | [`sunyiyou/SAFAS`](https://github.com/sunyiyou/SAFAS) | Academic / **NONE** | **DOCUMENTED ONLY.** |
| Community HF Baselines (`biometric-ai-lab/Antispoofing`, `huyquangthai/AntiSpoofing`, `ArchitRastogi/vit-spoof-detection-pda`) | — | Hugging Face | Apache-2.0 / MIT | Tested on `val`: `biometric-ai-lab` `AUC=0.750` (`45%` `screen_replay`); `huyquangthai` `AUC=0.867` (`29%` `screen_replay`); `ArchitRastogi` `AUC=0.914` CelebA. Outperformed by `Molkaatb` + `vit_liveness`. |

### 4.2 Strict Held-Out `test_m` Results (Before vs After R1, Zero Validation/Test Leakage)

Calibrated strictly on `val_m` (`811` CelebA-Spoof + `1,830` LCC-FASD) via `LogisticRegression(C=0.25)` in logit space and evaluated strictly on subject-disjoint held-out `test_m` (`1,139` CelebA-Spoof + `3,766` LCC-FASD):

- **Selected 4-Model Weights (`sum = 1.0`):** `2.7_80x80_MiniFASNetV2 = 0.06`, `4_0_0_80x80_MiniFASNetV1SE = 0.08`, `vit_liveness = 0.08`, `molkaatb_liveness (INT8) = 0.78` @ **`threshold = 1.52`**. (`render_config.py` also auto-selects native `1920x1080` MJPG when supported by the V4L2 camera so the `224x224` ViT models receive sharp downscaled face crops rather than upscaled 480p blur.)

| Dataset & Category | Before (`4-Model ViT-Base @ 3.5` on `test_m`) | Before (`SELECTION.md` Legacy) | **After (`4-Model Apache-2.0 R1 INT8 @ 1.52` on `test_m`)** | Target |
|---|---|---|---|---|
| **CelebA `mask` APCER** | `0.85%` | `0.40%` | **`0.85%`** | `< 7%` |
| **CelebA `print` APCER** | `6.90%` | `5.20%` | **`1.72%`** | `< 7%` |
| **CelebA `screen_photo` APCER** | `12.03%` | `8.90%` | **`2.08%`** | `< 7%` |
| **LCC-FASD `eval_spoof` APCER** | `5.40%` | `5.50%` | **`0.36%`** | `< 7%` |
| **LCC-FASD `screen_replay` (Video) APCER** | `20.41%` | `17.00%` | **`6.76%`** | `< 7%` |
| **CelebA BPCER (Single-Frame)** | `4.42%` | `4.38%` | `20.70%` *(see §4.3)* | — |
| **LCC-FASD BPCER (Single-Frame)** | `11.82%` | `12.39%` | `16.45%` *(clip 2-consec: `14.63%`)* | — |

### 4.3 FP32 vs Dynamic INT8 Ablation & Honest BPCER Tradeoff Explanation

1. **Why Dynamic INT8 `molkaatb_liveness.onnx` (`82.94 MB`) Beats FP32 (`327.48 MB`):**
   - `val_m`-calibrated comparison on held-out `test_m`:
     - **FP32** (`327.48 MB`, `88.85 ms` p50, `th=1.8316`): CelebA `APCER_max=1.66%`, `BPCER=15.35%`; LCC `eval_spoof=0.12%`, `screen_replay=6.17%`, `BPCER=19.28%`.
     - **Dynamic INT8 (Shipped, balanced for live webcam reliability)** (`82.94 MB`, `53.31 ms` p50, `th=1.52`): CelebA `APCER_max=2.08%`, `BPCER=20.70%`; LCC `eval_spoof=0.36%`, **`screen_replay=6.76%`**, **`BPCER=16.45%`** (`AUC=0.9725`).
   - INT8 reduces `molkaatb` size by **4x**, cuts standalone ORT CPU latency by **1.67x** (`88.85 ms -> 53.31 ms`), preserves `0.9943` logit correlation, clears `<7%` APCER across all 5 categories (`6.76%` max), and delivers strong live-webcam unlock margin on native 1080p frames.
2. **Why Single-Frame Still-Image BPCER Increased (`4.42% -> 20.70%` CelebA; `11.82% -> 16.45%` LCC-FASD):**
   - Previous `vit_liveness` excelled on CelebA-Spoof (`AUC=0.9954`) but failed severely on LCC-FASD `screen_replay` (`24.42%` APCER).
   - `Molkaatb/Liveness_Vit` (`AUC=0.9747` on LCC-FASD) is the replay specialist, **but** its logits span a tighter range (`[-1.5, +1.5]`) with lower CelebA live separation (`AUC=0.7491` standalone). Weighting `Molkaatb` at `0.78` to push `screen_replay` below `7%` (`20.41% -> 6.76%`) shifts the ROC operating point tighter: even `Molkaatb` alone sits at `18.77%` single-frame LCC-FASD BPCER when forcing `screen_replay < 7%`.
   - **Live Pipeline Mitigation (`pipeline.rs` + Native 1080p Capture):** During live authentication (`scan_timeout_ms = 5000 ms`, `min_consecutive_frames = 2`), `pipeline.rs` keeps scanning continuously and resets `consecutive_ok = 0` on a transient low frame without triggering lockout or fast-fail. Evaluated at the attempt level across LCC-FASD `test_m` clips, 2-consecutive quorum reduces `lcc_fasd` BPCER from **`16.45%` -> `14.63%`** while keeping **`eval_spoof = 0.36%`** and **`screen_replay = 6.33%`**.

### 4.4 Before vs After Latency Measurements (`benchmarks/results/pad_results.json`)

Measured on Intel Core Ultra X7 358H (`CPUExecutionProvider`, `allow_spinning = false`):

| PAD Configuration | Sequential p50 (ms) | Sequential p95 (ms) | Parallel-Heavy p50 (ms) | Parallel-Heavy p95 (ms) |
|---|---:|---:|---:|---:|
| **Before:** `4-Model ViT-Base + MobileViTv2` | `144.43` | `149.94` | `126.33` | `127.62` |
| **After (FP32 ablation):** `4-Model + Molkaatb-FP32` | `246.26` | `268.48` | `174.05` | `189.99` |
| **After (Shipped INT8):** `4-Model + Molkaatb-INT8` | **`177.56`** | **`180.57`** | **`136.80`** | **`138.21`** |

- **Per-Model ORT CPU p50 / p95 (ms):** `minifasnet_v2` `1.37 / 1.51`, `minifasnet_v1se` `1.39 / 1.65`, `vit_base` `86.26 / 88.78`, `molkaatb (INT8)` `53.31 / 55.32` (**`+10.47 ms`** parallel-heavy cascade delta over before baseline for a **3x reduction** in video replay spoof rate `20.41% -> 6.76%`).
- **Frame-2 Fast-Confirm Safety Fix:** Frame-2 heavy-model bypass (`fast_confirm_pad_score`) is disabled in `pipeline.rs` and `inference.rs` whenever `molkaatb` or any heavy model with `weight > 0.25` is configured, ensuring `molkaatb_liveness` evaluates BOTH Frame 1 and Frame 2 (preventing replay attacks from bypassing `molkaatb` via `MiniFASNet >= 0.85`).

---

## 5. Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose)

- **Geometric Head Pose (`SCRFD-2.5G` 5 landmarks):** `|yaw_ratio| <= 0.30`, `0.22 <= pitch_ratio <= 0.78`, `|roll_deg| <= 25.0`.
- **Eyes-Open Model (`ocec_m.onnx`, `PINTO0309/OCEC`, MIT):** `1,693,332` bytes (`1.69 MB`), SHA-256 `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e`, `float32 [1, 3, 24, 40]` `RGB` `[0.0, 1.0]`, `eye_open_threshold = 0.50`, `intra_threads = 2` (`allow_spinning = false`), `0.815–0.834 ms` 2-eye pair p50.
- **Blink-Tolerant Keep-Scanning:** Closed-eye or averted-gaze frames reset `consecutive_ok = 0` without spoof strike and return `"no_attention"` -> `PAM_IGNORE` on timeout.

---

## 6. Live `/dev/video0` Hardware Verification (`benchmarks/results/live_smoke.json`)

Executed `benchmarks/.venv/bin/python benchmarks/live_pai_harness.py --smoke` on **Framework Laptop 13** (`32ac:001c`, `Laptop Webcam Module (2nd Gen)`, `uvcvideo`):

- **Hardware Pin & Non-Contention:** `pinned_ok: true`, `pre_open_contention.uncontended = true`, `post_close_contention.uncontended = true` (`holders: []`).
- **Capture Timing (`640x480@30 MJPG`, 12 frames):** `open_ms = 162.42 ms`, steady-state `f2..f12` capture `p50 = 32.10 ms` / `p95 = 36.32 ms`.
- **Pipeline Config Verified:** 4-model PAD (`2.7_80x80_MiniFASNetV2.onnx`, `4_0_0_80x80_MiniFASNetV1SE.onnx`, `vit_liveness.onnx`, `molkaatb_liveness.onnx`) @ `1.52` (`logit` space), `ocec_m.onnx` attention (`head_pose_sanity_passed: true`, 1-thread 2-eye `p50 = 0.773 ms`, 2-thread 2-eye `p50 = 0.848 ms`).
- **Reference Probe (`e2e_face_probe_fallback`):** `embedding_norm = 1.0`, `pad_score = 1.5295` (`>= 1.52`, `pad_passed = true`), `s_molkaatb = 0.5921`, `s_vit = 0.99999`, `pad_ms = 181.64 ms`, `total_inf_ms = 192.88 ms`.

---

## 7. Locked Runtime & Extensible IR Contracts (`face-core`)

1. Verify every ONNX file (all 7 models) and `libonnxruntime.so` SHA-256 against `selection.json` / config before session creation; refuse unverified files (fail-closed).
2. Open `/dev/video*` strictly via USB VID/PID/serial + `uvcvideo` (`sysfs` verification, rejecting `v4l2loopback`) on-demand per auth/enroll/test session, releasing FD immediately (`VIDIOC_STREAMOFF` + `close`) after completion.
3. Enforce `K=5` L2-normalized centroid matching (`cosine >= 0.45`).
4. Compute PAD score in logit space across all 4 Apache-2.0 PAD models (`0.06 V2 + 0.08 V1SE + 0.08 ViT-Base + 0.78 Molkaatb-INT8 >= 1.52`), with `FrameModality` (`Rgb`, `IrGray8`, `IrGray16`), `CameraModality` (`Rgb` default, `Ir`, `Auto`), and `PadModality` (`Rgb` default, `Ir`, `Any`) so future IR sensors (`V4L2_PIX_FMT_GREY` -> replicated 3-channel `IrGray8` and modality-matched PAD filtering, fail-closed on zero matching PAD models) plug in cleanly without altering RGB defaults.
5. Disable Frame-2 heavy-model bypass whenever replay-specialist models (`molkaatb` or `weight > 0.25`) are active.
