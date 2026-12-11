# Phase 1 Verification & Algorithm Selection Gate (`benchmarks/SELECTION.md`)

**Status:** LOCKED (`benchmarks/selection.json`)
**Host Hardware:** Intel Core Ultra X7 358H (hybrid 16-thread CPU; USB Framework Laptop 13 Webcam `32ac:001c`, `uvcvideo`, serial `<redacted>`)
**Date:** 2026-12-10

---

## 1. Selected Production Configuration Summary

| Component | Selected Model / Strategy | Key Parameters | SHA-256 |
|---|---|---|---|
| **Detector** | `scrfd_2.5g_bnkps` | `input_size: [480, 480]`, `det_thresh: 0.5` | `bc24bb349491481c3ca793cf89306723162c280cb284c5a5e49df3760bf5c2ce` |
| **Recognizer** | `w600k_r50` | `RGB`, `arcface` `(x - 127.5) / 127.5`, `K=5` L2 centroid, `tau = 0.42` | `4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43` |
| **PAD Ensemble** | `LogitFusion(MiniFASNetV2 + MiniFASNetV1SE + DINOv2 + MobileViTv2)` | Logit weights `(0.2, 0.2, 0.3, 0.3)`, `threshold = 3.2653` | See `selection.json` |
| **Execution Provider** | `onnxruntime` (`CPUExecutionProvider`) | `allow_spinning = false`, `det=8`, parallel `[rec(5) \|\| pad(3)]` | `ort_dylib_sha256`: `6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f` |
| **Active Screen Flash** | Directional Left/Right Luma Illumination | `steps = ["left_bright", "right_bright"]`, `step_ms = 100`, `min_correlation = 0.55`, `min_shading_asymmetry = 0.08` | N/A |

---

## 2. Host Accelerator Probe & Threading Decision

Probing `openvino 2026.5.1` (`ov.Core().available_devices`) and `onnxruntime` (`ort.get_available_providers()`) on this host established:

- `ov.Core().available_devices` returns `['CPU']` only (no system Level Zero `/usr/lib/libze*` or Intel OpenCL ICDs installed; `/etc/OpenCL/vendors/` only contains `nvidia.icd`).
- `ort.get_available_providers()` returns `['AzureExecutionProvider', 'CPUExecutionProvider']`.
- **Single-model ORT vs OpenVINO CPU:** ONNX Runtime (`CPUExecutionProvider`) is faster than OpenVINO CPU on the core selected models (`scrfd_2.5g@480`: `7.31ms` vs `13.65ms`; `w600k_r50`: `25.14ms` vs `35.07ms`; `mobilevitv2`: `17.79ms` vs `17.86ms`).
- **Multi-session Spin Contention Fix:** Default ONNX Runtime settings (`intra_op_num_threads=0`, `session.intra_op.allow_spinning=1`) cause severe thread contention when 6–7 sessions coexist in the same daemon process (`det480 + r50 + PAD` degraded to `353.9ms`). Setting `session.intra_op.allow_spinning="0"` and splitting parallel post-detection branches (`detector=8`, `recognizer=5`, `pad=3`) eliminates thrashing:
  - Unconditional 4-model PAD ensemble (`MiniFASNetV2+V1SE` on 8 threads, then `DINOv2 || MobileViTv2` on 4+4 threads; `pad_p95_ms` / `cascade_p95_ms`): **24.47ms p50 / 24.94ms p95**.
  - Full parallel pipeline (`scrfd_2.5g@480` + `[w600k_r50 || 4-model PAD]`): **62.29ms p50 / 63.45ms p95**.
  - Note: Pure CPU inference exceeds the hardware-accelerated `~15-30ms/frame` target because iGPU/NPU OpenVINO runtime libraries are absent on the host; when Intel Level Zero (`intel-compute-runtime`) is present in the deployment image, the same `selection.json` schema (`fallback_device: "CPU"`) allows enabling `GPU`/`NPU` without model changes.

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

## 4. Presentation Attack Detection Selection (`benchmarks/results/pad_results.md`)

Evaluated on strictly subject-disjoint test splits of **CelebA-Spoof** (`N_test = 1139`, SCRFD detect `98.2%`) and **LCC-FASD** (`N_test = 3766`, SCRFD detect `99.6%`) with **Glance 0.4.0 5-cue scoring** faithfully ported in `benchmarks/glance_pad.py`, and `mobilevitv2_liveness` preprocessed with `RGB` + ImageNet normalization matching `live_pai_harness.py` and `face-core`:

| Model / Ensemble | CelebA APCER_print | CelebA APCER_screen | CelebA APCER_mask | CelebA BPCER | CelebA AUC | LCC APCER_print/cut | LCC APCER_replay | LCC BPCER | LCC AUC |
|---|---|---|---|---|---|---|---|---|---|
| Glance `LIGHT` (5-cue still) | 98.71% | 96.68% | 98.31% | 2.56% | 0.4914 | 95.56% | 98.15% | 1.54% | 0.5089 |
| `MiniFASNetV2+V1SE` | 1.29% | 1.25% | 21.19% | 54.42% | 0.8457 | 19.19% | 33.07% | 7.97% | 0.9214 |
| `DINOv2-Liveness` | 1.29% | 16.60% | 2.97% | 5.12% | 0.9850 | 6.84% | 22.30% | 22.62% | 0.8630 |
| **`LogitFusion(Selected@3.2653)`** | **0.00%** | **9.54%** | **3.39%** | **9.30%** | **0.9825** | **2.40%** | **15.69%** | **20.31%** | **0.9197** |

### Why 4-Model Logit Fusion Beats Both Glance 5-Cue and `MiniFASNet`-Only

1. **Glance 0.4.0 `LIGHT` fails completely on still PAIs (`APCER_max = 98.71%` CelebA-Spoof, `98.15%` LCC-FASD)** because textureless/matte prints, phone screens without specular flare, and edge-less crops produce zero fast-deny triggers; `HEAVY` confirmation cues fail `97.72%`–`97.61%` on single frames because `flatVs3D`/`depthPose`/`blink` require multi-frame head yaw (`>= 12 deg`).
2. **`MiniFASNetV2+V1SE` alone fails `APCER < 20%` on both datasets (`mask = 21.19%` on CelebA-Spoof with `54.42%` BPCER; `screen_replay = 33.07%` on LCC-FASD)**, causing unacceptable spoof acceptance or real-user lockouts.
3. **Selected 4-model logit fusion** (`0.2*logit(V2) + 0.2*logit(V1SE) + 0.3*logit(DINOv2) + 0.3*logit(MobileViTv2)` at single locked threshold `3.2653`) achieves **`APCER < 20%` across every attack category on both CelebA-Spoof (`print: 0.00%`, `screen_photo: 9.54%`, `mask: 3.39%`) and LCC-FASD (`eval_spoof: 2.40%`, `screen_replay: 15.69%`) simultaneously**, with `BPCER = 9.30%` on CelebA-Spoof (`AUC = 0.9825`) and `20.31%` on LCC-FASD (`AUC = 0.9197`). (A joint validation-split threshold `2.77197` also clears `< 20%` on all categories with `11.62%` CelebA / `18.48%` LCC `APCER_max` and `7.44%` / `18.51%` BPCER.)
4. **Defense-in-Depth Active Screen Flash:** Because dark-room OLED phone replays can still challenge passive RGB models, active directional screen flash (`["left_bright", "right_bright"]`, `step_ms = 100`, `min_correlation = 0.55`, `min_shading_asymmetry = 0.08`) remains enabled by default (optional override for zero-flash environments) in Phase 2 (`faced`).

---

## 5. Live `/dev/video0` Smoke Verification (`benchmarks/results/live_smoke.json`)

Executed `live_pai_harness.py --smoke` directly against `/dev/video0`:
- **Hardware Pin:** `vendor_id = 32ac`, `product_id = 001c`, `driver = uvcvideo`, `serial = <redacted>` (`pinned_ok: true`).
- **Non-Contention:** `pre_open_contention.uncontended = true` and `post_close_contention.uncontended = true` (`holders: []`).
- **Capture Timing (`640x480@30 MJPG`):** `open_ms = 203.99ms`, `cold_f1_ms = 1331.26ms`, steady-state `f2..f12` capture `p50 = 100.02ms` / `p95 = 104.13ms` (10 Hz dark-room auto-exposure).
- **E2E Inference Probe (full `selection.json` 6-model pipeline on face sample):** `det_ms = 9.58ms`, `rec_ms = 39.97ms`, `pad_ms = 55.35ms` (concurrent), `total_inf_ms = 65.91ms` (single probe; `62.29ms p50 / 63.45ms p95` warmed loop), `embedding_norm = 1.0`, `pad_score = 5.2652` (`>= 3.2653` threshold).

---

## 6. Locked Contracts for Phase 2 (`faced`, `pam_face_unlock.so`, CLI)

1. Verify every ONNX file SHA-256 against `selection.json` before session creation; refuse unverified models.
2. Open `/dev/video0` strictly via USB `32ac:001c` / `uvcvideo` (`sysfs` verification) on-demand per auth/enroll/test session, releasing FD immediately after completion (zero `glanced` contention).
3. Enforce `K=5` L2-normalized centroid matching (`cosine >= 0.42`) — never naive `max`-of-`K` at single-template thresholds.
4. Compute PAD score in logit space (`sum_i w_i * log(clip(p_i, 1e-6, 1-1e-6) / (1 - clip(p_i, ...))) >= 3.2653`) across all 4 PAD models with exact per-model scales, channel orders (`BGR` for MiniFASNet, `RGB` for DINOv2/MobileViTv2), and `live_index` (`1` for MiniFASNet, `0` for DINOv2/MobileViTv2).
