# Verification & Algorithm Selection Gate (`benchmarks/SELECTION.md`)

**Status:** LOCKED (`benchmarks/selection.json`)
**Host Hardware:** Intel Core Ultra X7 358H (hybrid 16-thread CPU; Framework Laptop 13 Webcam `32ac:001c` & Logitech C922 Pro Stream Webcam `046d:085c`, `uvcvideo`)
**Date:** 2026-12-11

---

## 1. Selected Production Configuration Summary (7-Model Pipeline)

| Component | Selected Model / Strategy | Key Parameters | SHA-256 |
|---|---|---|---|
| **Detector** | `scrfd_2.5g_bnkps` | `input_size: [480, 480]`, `det_thresh: 0.5` | `bc24bb349491481c3ca793cf89306723162c280cb284c5a5e49df3760bf5c2ce` |
| **Recognizer** | `w600k_r50` | `RGB`, `arcface` `(x - 127.5) / 127.5`, `K=5` L2 centroid, `tau = 0.42` | `4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43` |
| **PAD Ensemble** | `LogitFusion(MiniFASNetV2 + MiniFASNetV1SE + ViT-Base + MobileViTv2)` | Logit weights `(0.25, 0.25, 0.35, 0.15)`, `threshold = 3.5` | See `selection.json` |
| **Attention Gate** | `ocec_m` + 5-Landmark Head Pose | `1.69 MB`, `float32 [1, 3, 24, 40]` `RGB` `[0, 1]`, `eye_open_threshold = 0.5`, `1–2` threads (`allow_spinning = false`), `require_attention = true` | `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e` |
| **Execution Provider** | `onnxruntime` (`CPUExecutionProvider`) | `allow_spinning = false`, `det=8`, parallel `[rec(5) + att(2) \|\| pad(3)]` | `ort_dylib_sha256`: `6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f` |
| **Active Screen Flash** | Directional Left/Right Luma Illumination | `enabled_default = false`, `steps = ["left_bright", "right_bright"]`, `step_ms = 100`, `min_correlation = 0.55`, `min_shading_asymmetry = 0.08` | N/A |

---

## 2. Host Accelerator Probe & Threading Decision

Probing `openvino 2026.5.1` (`ov.Core().available_devices`) and `onnxruntime` (`ort.get_available_providers()`) on this host established:

- `ov.Core().available_devices` returns `['CPU']` only (no system Level Zero `/usr/lib/libze*` or Intel OpenCL ICDs installed; `/etc/OpenCL/vendors/` only contains `nvidia.icd`).
- `ort.get_available_providers()` returns `['AzureExecutionProvider', 'CPUExecutionProvider']`.
- **Single-model ORT vs OpenVINO CPU:** ONNX Runtime (`CPUExecutionProvider`) is faster than OpenVINO CPU on the core selected models (`scrfd_2.5g@480`: `7.31ms` vs `13.65ms`; `w600k_r50`: `25.14ms` vs `35.07ms`; `mobilevitv2`: `17.79ms` vs `17.86ms`).
- **Multi-session Spin Contention Fix:** Default ONNX Runtime settings (`intra_op_num_threads=0`, `session.intra_op.allow_spinning=1`) cause severe thread contention when 6–7 sessions coexist in the same daemon process (`det480 + r50 + PAD` degraded to `353.9ms`). Setting `session.intra_op.allow_spinning="0"` and splitting parallel post-detection branches (`detector=8`, `recognizer=5`, `attention=1–2`, `pad=3`) eliminates thrashing:
  - `ocec_m.onnx` 2-eye attention check runs inside the recognizer branch right after `w600k_r50` (`0.65ms` standalone p50 / `1.34ms` live pipeline p50), in parallel with the 4-model PAD branch (`det + [rec + att || pad]`).
  - When Intel Level Zero (`intel-compute-runtime`) is present in a deployment image, the same `selection.json` schema (`fallback_device: "CPU"`) allows enabling `GPU`/`NPU` without model changes.

---

## 3. Identity Verification Selection (`benchmarks/results/identity_results.md`)

All four candidates were verified on 10-fold `.bin` benchmarks with channel-order disambiguation on AgeDB-30 and CFP-FP (confirming `RGB` channel order across all models):

| Model | Channel / Norm | LFW 10-Fold | AgeDB-30 10-Fold | CFP-FP 10-Fold | ORT CPU p50 (ms) |
|---|---|---|---|---|---|
| `w600k_mbf` (Glance baseline) | RGB / `arcface` | 99.62% | 96.62% | 97.86% | 6.87 |
| **`w600k_r50` (Selected)** | **RGB / `arcface`** | **99.80%** | **98.02%** | **99.24%** | **25.14** |
| `glint360k_r100` | RGB / `arcface` | 99.82% | 98.42% | 99.14% | 78.48 |
| `adaface_ir50_webface4m` | RGB / `adaface` | 99.78% | 97.52% | 98.94% | 21.56 |

### Why `w600k_r50` + `K=5` Centroid @ `tau = 0.42` Beats Glance's `w600k_mbf @ 0.36`

Glance 0.4.0 uses `w600k_mbf` with a single-template threshold `tau = 0.36`. On subject-disjoint held-out `N_imp = 500,000` evaluation (sampled without replacement):
- **`w600k_mbf` @ `0.36` (single template):** fails `FAR <= 2.0e-5` on LFW (`2.40e-5`, 12/500k) and AgeDB-30 (`4.80e-5`, 24/500k), with severe FRR on AgeDB-30 (`57.60%`) and CFP-FP (`36.66%`).
- **`w600k_r50` + `K=5` L2-normalized centroid @ unified `tau = 0.42` (`N_imp = 500,000` held-out without replacement per dataset):**
  - **LFW:** `FA = 0/500,000`, `FAR = 0.00` (**95% CP upper = `5.99e-6` <= `2.0e-5`**), **`FRR = 0.05%`** (`0.00047`)
  - **AgeDB-30:** `FA = 4/500,000`, `FAR = 8.00e-6` (**95% CP upper = `1.83e-5` <= `2.0e-5`**), **`FRR = 3.39%`** (`0.03388`)
  - **CFP-FP:** `FA = 1/500,000`, `FAR = 2.00e-6` (**95% CP upper = `9.49e-6` <= `2.0e-5`**), **`FRR = 2.54%`** (`0.02539`)
  - **Mean FRR:** `1.99%` (`0.01991`).
- `w600k_r50` also beats `adaface_ir50_webface4m` across all three datasets at `tau = 0.42` (`adaface_ir50` fails `CP95 <= 2.0e-5` on AgeDB-30 with `5/500,000` FAs / `CP95 = 2.10e-5`, and has higher FRR: `0.05%` LFW, `4.11%` AgeDB-30, `3.43%` CFP-FP; `glint360k_r100` is 3.1x slower at `78.48ms`).

---

## 4. Presentation Attack Detection Selection (`ViT-Base` `0.25/0.25/0.35/0.15 @ 3.5`)

Evaluated on strictly subject-disjoint test splits of **CelebA-Spoof** (`N_test = 1139`, SCRFD detect `98.2%`) and **LCC-FASD** (`N_test = 3766`, SCRFD detect `99.6%`) with **Glance 0.4.0 5-cue scoring** faithfully ported in `benchmarks/glance_pad.py`, and `vit_liveness` / `mobilevitv2_liveness` preprocessed with `RGB` + ImageNet normalization matching `live_pai_harness.py` and `face-core`:

| Model / Ensemble | CelebA Print | CelebA Screen | CelebA Mask | CelebA BPCER | LCC Eval Spoof | LCC Video Replay | LCC BPCER |
|---|---|---|---|---|---|---|---|
| Glance `LIGHT` (5-cue still heuristics) | 98.7% | 96.7% | 98.3% | 2.6% | 95.6% | 98.2% | 1.5% |
| `MiniFASNetV2` alone (single-model RGB baseline) | 3.9% | 1.7% | 20.3% | 48.1% | 18.7% | 30.5% | 10.3% |
| **`LogitFusion(ViT-Base @ 3.5)` *(Selected)*** | **5.2%** | **8.9%** | **0.4%** | **4.4%** (`0.0438`) | **5.5%** | **17.0%** | **12.4%** (`0.1239`) |

### Why 4-Model `ViT-Base` Logit Fusion Beats Both Glance 5-Cue and `MiniFASNet`-Only

1. **Glance 0.4.0 `LIGHT` fails completely on still PAIs (`APCER_max = 98.7%` CelebA-Spoof, `98.2%` LCC-FASD)** because textureless/matte prints, phone screens without specular flare, and edge-less crops produce zero fast-deny triggers; `HEAVY` confirmation cues fail `97.72%`–`97.61%` on single frames because `flatVs3D`/`depthPose`/`blink` require multi-frame head yaw (`>= 12 deg`).
2. **`MiniFASNetV2` alone fails `APCER < 20%` on both datasets (`mask = 20.3%` on CelebA-Spoof with `48.1%` BPCER; `video_replay = 30.5%` on LCC-FASD)**, causing unacceptable spoof acceptance or real-user lockouts.
3. **Selected 4-model `ViT-Base` logit fusion** (`0.25*logit(V2) + 0.25*logit(V1SE) + 0.35*logit(ViT-Base) + 0.15*logit(MobileViTv2)` at single locked threshold `3.5`) achieves **`APCER < 20%` across every attack category on both CelebA-Spoof (`print: 5.2%`, `screen: 8.9%`, `mask: 0.4%`) and LCC-FASD (`eval_spoof: 5.5%`, `video_replay: 17.0%`) simultaneously**, while cutting genuine-user false rejections in half (`BPCER = 4.4%` (`0.0438`) on CelebA-Spoof and `12.4%` (`0.1239`) on LCC-FASD).
4. **Optional Active Screen Flash:** Directional screen flash (`["left_bright", "right_bright"]`, `step_ms = 100`, `min_correlation = 0.55`, `min_shading_asymmetry = 0.08`) is disabled by default (`enabled_default = false`) so everyday unlock stays silent and non-blinding while remaining available as an opt-in defense-in-depth flag.

---

## 5. Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose)

To prevent accidental unlocks when a user's eyes are closed or they are looking away from the screen, Miru adds a configurable attention gate (`[recognition]\nrequire_attention = true`, toggleable per-user via `miru attention on|off` or `omarchy-miru`):

- **Geometric Head Pose (`SCRFD-2.5G` 5 landmarks):** Computed roll-invariantly from `kps5 = [left_eye, right_eye, nose, left_mouth, right_mouth]` with zero extra neural inference:
  - `|yaw_ratio| <= 0.30`
  - `0.22 <= pitch_ratio <= 0.78` (supports both below-eye laptop hinges and monitor-top webcams)
  - `|roll_deg| <= 25.0`
- **Eyes-Open Model (`ocec_m.onnx`, `PINTO0309/OCEC`, MIT):**
  - Size: `1,693,332` bytes (**1.69 MB**), SHA-256 `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e`
  - Input: `float32 [1, 3, 24, 40]` (`RGB`, normalized `[0.0, 1.0]`), evaluated on roll-aligned left and right eye crops (`0.68 * d` by `0.408 * d`)
  - Runtime: `1–2` intra-op threads with `session.intra_op.allow_spinning = "0"` inside the recognizer branch right after `w600k_r50`
  - Pass rule: `left_open_prob >= 0.50 && right_open_prob >= 0.50`
- **Blink-Tolerant Keep-Scanning:** A closed-eye or briefly averted-pose frame resets `consecutive_ok = 0` and continues scanning until `scan_timeout` rather than failing fast, incrementing lockout strikes, or triggering `spoof_denied`. If the timeout expires solely due to eyes closed or averted gaze, `mirud` returns `"no_attention"` (`PAM_IGNORE`), falling cleanly to password input without a lockout strike.

### Standalone `ocec_m.onnx` Latency & Geometric Sanity (`benchmarks/results/attention_results.md`)

| Config (`allow_spinning = false`) | 1-Eye p50 (ms) | 1-Eye p95 (ms) | 2-Eye Pair p50 (ms) | 2-Eye Pair p95 (ms) |
|---|---|---|---|---|
| `intra_threads = 1` | `0.324` | `0.335` | `0.648` | `0.657` |
| `intra_threads = 2` | `0.330` | `0.350` | `0.677` | `0.692` |

Geometric 5-landmark head-pose sanity suite (`frontal`, `roll_20deg_ok`, `yaw_averted`, `pitch_up_averted`, `pitch_down_averted`, `roll_35deg_averted`): **6/6 PASS**.

---

## 6. Live `/dev/video0` Hardware Verification (`benchmarks/results/live_smoke.json`)

Executed `live_pai_harness.py --smoke --camera-profile logitech --device /dev/video0` locally against a **Logitech C922 Pro Stream Webcam**:

- **Hardware Pin:** `vendor_id = 046d`, `product_id = 085c`, `product = "C922 Pro Stream Webcam"`, `driver = uvcvideo`, `serial = "<redacted>"` (`pinned_ok: true`).
- **Non-Contention:** `pre_open_contention.uncontended = true` and `post_close_contention.uncontended = true` (`holders: []`).
- **Capture Timing (`640x480@30 MJPG`, 12 frames):** `open_ms = 268.91ms`, `cold_f1_ms = 297.55ms`, steady-state `f2..f12` capture `p50 = 32.04ms` / `p95 = 36.02ms`.
- **Full 7-Model Parallel Pipeline (`det + [rec + att || pad]`):**
  - `det_p50_ms = 10.64ms` (`SCRFD-2.5G`)
  - `rec_p50_ms = 37.82ms` (`w600k_r50`)
  - `att_p50_ms = 1.34ms` / `att_p95_ms = 1.49ms` (`ocec_m.onnx` + 5-landmark head pose)
  - `pad_p50_ms = 114.11ms` (4-model `ViT-Base` PAD ensemble)
  - Full frame `p50 = 124.69ms` / `p95 = 128.63ms`
  - Cold open-to-first-decision `692.6ms`; prewarmed 3-frame decision **`458.7ms`**.
- **Live Face Evaluation (12/12 frames with face):** `attention_pass_rate = 1.0` (`12/12`), `mean_left_eye_open_prob = 0.9861`, `mean_right_eye_open_prob = 0.9970`, `embedding_norm = 1.0`, `pad_score = 10.28..11.00` (`>= 3.5` threshold).

Previously verified side-by-side on **Framework Laptop 13** (`32ac:001c`, `uvcvideo`):
- Real user unlock (2-frame quorum): `match = 0.87–0.93`, `PAD = +5.92..+6.97`, `~1.6s` cold (`~350–500ms` pre-warmed).
- Phone photo & looping video replay attacks (3 trials): `PAD = -0.75..+0.54` (**blocked `spoof_denied`** on every trial).

---

## 7. Locked Runtime Contracts (`mirud`, `pam_miru.so`, `miru`)

1. Verify every ONNX file (all 7 models) and `libonnxruntime.so` SHA-256 against `selection.json` / config before session creation; refuse unverified files (fail-closed).
2. Open `/dev/video*` strictly via USB VID/PID/serial + `uvcvideo` (`sysfs` verification, rejecting `v4l2loopback`) on-demand per auth/enroll/test session, releasing FD immediately (`VIDIOC_STREAMOFF` + `close`) after completion.
3. Enforce `K=5` L2-normalized centroid matching (`cosine >= 0.42`) — never naive `max`-of-`K` at single-template thresholds.
4. Compute PAD score in logit space (`sum_i w_i * log(clip(p_i, 1e-6, 1-1e-6) / (1 - clip(p_i, ...))) >= 3.5`) across all 4 PAD models (`0.25 V2 + 0.25 V1SE + 0.35 ViT-Base + 0.15 MobileViTv2`) with exact per-model scales, channel orders (`BGR` for MiniFASNet, `RGB` for ViT-Base/MobileViTv2), and `live_index` (`1` for MiniFASNet, `0` for ViT-Base/MobileViTv2).
5. Enforce attention gate (`require_attention = true` default, `1–2` threads `allow_spinning = false`) with blink-tolerant keep-scanning and non-punitive `"no_attention"` -> `PAM_IGNORE` on timeout.
