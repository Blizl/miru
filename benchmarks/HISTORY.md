# Miru PAD Evolution & Benchmark History

This document records the complete Presentation Attack Detection (PAD) evolution across Miru releases and experimental branches, including dataset methodology, zero-leakage validation rules, 4-dataset offline benchmarks (2 held-out in-domain + 2 unseen cross-dataset), single-model ablations, CPU latencies, and live hardware checks.

---

## 1. Architecture Progression

| Era / Branch | PAD Models (Weights, Logit Space) | Threshold | Total Size (MiB) | Desktop ORT CPU p50 / p95* | Key Change & Motivation |
|---|---|---:|---:|---:|---|
| **A. `v0.1.2 / v0.1.3` Release** | `MiniFASNetV2` (`0.25`) + `MiniFASNetV1SE` (`0.25`) + `vit_liveness` (`0.35`) + `mobilevitv2_liveness` (`0.15`) | `+3.50` | `348.9` | `90.8 / 99.5 ms` *(Framework 13: `126.3 ms`)* | Initial 4-model ensemble. Good BPCER on CelebA (`4.42%`) and strong on wide-crop print attacks, but weak on tight phone replays (`20.41%` LCC `screen_replay`, `12.03%` CelebA `screen_photo`), large (`349 MiB`), and included non-permissive `mobilevitv2` (`apple-ascl`, `0.37–0.43` cross-dataset AUC). |
| **B. `feat/class3-pad-tpm2`** | `MiniFASNetV2` (`0.06`) + `MiniFASNetV1SE` (`0.08`) + `vit_liveness` (`0.08`) + `molkaatb_liveness` INT8 (`0.78`) | `+1.52` | `413.7` | `122.0 / 128.3 ms` *(Framework 13: `136.8 ms`)* | Replaced `mobilevitv2` with off-the-shelf `Molkaatb/Liveness_Vit` INT8 (Apache-2.0) and disabled Frame-2 bypass for `weight > 0.25`. Cut `screen_replay` APCER `20.41% -> 6.88%`, **but caused a severe BPCER regression** (`20.23%` CelebA, `16.20%` LCC, `63.28%` CASIA, `55.84%` NUAA) and compressed live webcam confidence (`s_molkaatb ~ 0.59`, `pad_score = +1.5295` vs `+1.52` threshold). |
| **C. `feat/pad-convnext-dinov2` (Selected)** | `MiniFASNetV2` (`0.10`) + `MiniFASNetV1SE` (`0.10`) + `convnext_tiny_liveness` INT8 (`0.40`) + `dinov2_small_liveness` INT8 (`0.40`) | `+2.09` | **`59.6`** | **`38.8 / 41.7 ms`** | Jointly fine-tuned compact **CNN (`ConvNeXt-Tiny`, MIT)** + **ViT (`DINOv2-Small`, Apache-2.0)** with exact `silent_face_crop(1.2x, 224)` parity and webcam realism augmentations, paired with tiny `MiniFASNetV2+V1SE` (`3.3 MiB`) for wide `2.7x/4.0x` context. **3.1x faster, 6.9x smaller**, clears all 5 `test_m` APCERs `< 7%` (`max 5.54%`) AND both `test_m` BPCERs `< 8%` (`3.95% / 4.88%`). |
| *D. Runner-up Evaluated (`Conv+Molkaatb+MFN`)* | `MiniFASNetV2` (`0.075`) + `MiniFASNetV1SE` (`0.075`) + `convnext_tiny_liveness` INT8 (`0.35`) + `molkaatb_ft` INT8 (`0.50`) | `+1.88` | `119.3` | `73.2 / 80.8 ms` | Lowest in-domain BPCER (`2.79% / 1.54%`), but 2x larger/slower (`119.3 MiB > 90 MiB`, `73.2 ms > 60 ms`) and weaker unseen cross-dataset generalization than C on both CASIA (`0.9446` vs `0.9692` AUC) and NUAA (`32.92%` vs `25.78%` BPCER). |

*\*Desktop ORT CPU cascade latency measured via `eval_cross_pad.py` on identical hardware (`intra_threads=4`, `allow_spinning=False`, fast MiniFASNet sequential + 2 heavy models parallel via `ThreadPoolExecutor(max_workers=2)`).*

---

## 2. Evaluation Datasets & Zero-Leakage Protocol

All new models were trained strictly on the disjoint training splits of CelebA-Spoof and LCC-FASD via [`benchmarks/train_pad.py`](train_pad.py) (`24,791` context crops; hard assertions verified `0` overlapping filenames and `0` overlapping subject IDs against both `val_m` and `test_m`).

- **Calibration split (`val_m` only):** All model checkpoints, fusion weights, and global logit thresholds were chosen strictly on `val_m` (`celeba_spoof` 40% unseen test subjects + `lcc_fasd` official `val` split) targeting `max(APCER) <= 5.5–6.0%`.
- **Single locked threshold across all 4 test sets:** No per-dataset threshold retuning was performed on `test_m` or on the two unseen cross-datasets.

| # | Dataset | Split & Role | Total N | Live N | Attack Species | SCRFD Detect Rate | Seen in Training? |
|---|---|---|---:|---:|---|---:|---|
| 1 | **CelebA-Spoof** | Held-out `test_m` (60% unseen subjects) | `1,139` | `430` | `mask`, `print`, `screen_photo` | `97.1%` | Disjoint train subjects only |
| 2 | **LCC-FASD** | Official held-out `test` | `3,766` | `389` | `eval_spoof`, `screen_replay` | `99.6%` | Disjoint train subjects only |
| 3 | **CASIA-FASD** (`akahana/anti-spoofing-casiafasd`) | Official `test` color frames (100% of split) | `2,408` | `591` | `cut_print`, `warped_print`, `video_replay` | `100.0%` | **Never seen (100% zero-shot)** |
| 4 | **NUAA** (`akahana/anti-spoofing-nuaaaa`) | Official `test` lists (`client_test_raw.txt` + `imposter_test_raw.txt`, deterministic stride 3) | `3,042` | `1,121` | `print` (2010 blurry 640×480 webcam) | `100.0%` | **Never seen (100% zero-shot)** |

---

## 3. Training & Export Recipe (`benchmarks/train_pad.py`)

Trained on a single NVIDIA GeForce RTX 4070 SUPER (12 GB VRAM):

- **Exact train/inference crop parity:** `common_vision.silent_face_crop(image_bgr, scrfd_bbox_xywh, scale=1.2, out_size=224)`, RGB channel order, `norm="half"` (`(x / 255 - 0.5) / 0.5`), `live_index = 0`, `spoof_index = 1`.
- **Webcam realism augmentations** (applied on `2.2x` context crops before final `1.2x` crop):
  - Perspective / affine pitch (`±25°`) and yaw/roll (`±15°`) simulating acute/obtuse laptop lid angles.
  - Random JPEG recompression (`quality 55–95`), downscale-then-upscale (`140–350 px` face widths), gamma/exposure jitter (`0.55–1.5`), mild sensor noise.
  - Guardrails: never add synthetic moiré to live samples; never apply heavy blur to `screen_replay` / `screen_photo` samples.
- **Loss & sampling:** Class-balanced `WeightedRandomSampler` (`16,000` samples/epoch) + hard-replay focal BCE loss (`screen_replay` upweighted `2x`, label smoothing `0.05`, cosine LR schedule).
- **ONNX export & INT8 quantization:**
  - Single-file FP32 ONNX (opset 18, dynamic batch), verified against PyTorch (`max abs diff <= 1.13e-6`).
  - `dinov2_small_liveness.onnx` (`facebook/dinov2-small`, 22.1M params, Apache-2.0): standard dynamic `QUInt8` -> **`24.00 MiB`**, **`21.75 ms`** ORT CPU p50 (`22.93 ms` p95).
  - `convnext_tiny_liveness.onnx` (`timm convnext_tiny.fb_in22k_ft_in1k`, 27.8M params, MIT): dynamic `QUInt8` on `op_types_to_quantize=["MatMul", "Gemm"]` (quantizes >95% of weights while keeping `7×7` depthwise `Conv` in fast AVX2 FP32 instead of slow `ConvInteger`) -> **`32.25 MiB`**, **`13.97 ms`** ORT CPU p50 (`16.74 ms` p95) vs `39.63 ms` for full Conv+MatMul INT8.

---

## 4. Full 4-Dataset Benchmark Results

Full machine-readable results are stored in [`benchmarks/results/cross_eval_report.json`](results/cross_eval_report.json).

### 4.1 Attack Acceptance Rate — APCER by Species *(lower is better; target `< 7%` on all 5 `test_m` categories)*

| System | CelebA `mask` | CelebA `print` | CelebA `screen_photo` | LCC `eval_spoof` | LCC `screen_replay` | Unseen CASIA `cut_print` | Unseen CASIA `warped_print` | Unseen CASIA `video_replay` | Unseen NUAA `print` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **A. `v0.1.2 / v0.1.3`** (`@ +3.50`) | `0.85%` | `6.90%` | `12.03%` | `5.40%` | `20.41%` | **`0.00%`** | **`0.00%`** | **`0.00%`** | `0.10%` |
| **B. `feat/class3-pad-tpm2`** (`@ +1.52`) | `0.85%` | `1.72%` | **`2.07%`** | `0.36%` | `6.88%` | **`0.00%`** | **`0.00%`** | **`0.00%`** | **`0.00%`** |
| **C. `Conv0.4 + Dino0.4 + MFN0.2`** (`@ +2.09`) | **`0.42%`** | **`0.43%`** | `4.56%` | **`0.00%`** | `5.54%` | `0.93%` | `1.54%` | `0.70%` | `0.05%` |
| **D. `Conv0.35 + Molk0.5 + MFN0.15`** (`@ +1.88`) | `0.85%` | **`0.43%`** | `6.64%` | **`0.00%`** | **`5.39%`** | `4.10%` | `3.23%` | `1.05%` | `0.05%` |

### 4.2 False Rejections (BPCER), Balanced Error (ACER, EER) & AUC *(lower is better except AUC; target `< 8%` BPCER on `test_m`)*

| System | CelebA BPCER / ACER / EER / AUC | LCC BPCER / ACER / EER / AUC | Unseen CASIA BPCER / ACER / EER / AUC | Unseen NUAA BPCER / ACER / EER / AUC |
|---|---|---|---|---|
| **A. `v0.1.2 / v0.1.3`** | `4.42%` / `8.22%` / `5.64%` / `0.9888` | `11.83%` / `16.12%` / `14.66%` / `0.9403` | `35.87%` / `17.94%` / `4.46%` / `0.9936` | `0.27%` / `0.18%` / `0.10%` / `1.0000` |
| **B. `feat/class3-pad-tpm2`** | `20.23%` / `11.15%` / `5.64%` / `0.9872` | `16.20%` / `11.54%` / `10.01%` / `0.9725` | `63.28%` / `31.64%` / `7.26%` / `0.9810` | `55.84%` / `27.92%` / `0.05%` / `1.0000` |
| **C. `Conv0.4 + Dino0.4 + MFN0.2`** | `3.95%` / `4.26%` / `2.54%` / `0.9967` | `4.88%` / `5.21%` / `4.38%` / `0.9900` | `38.92%` / `20.23%` / `9.52%` / `0.9692` | `25.78%` / `12.92%` / `0.21%` / `0.9998` |
| **D. `Conv0.35 + Molk0.5 + MFN0.15`** | `2.79%` / `4.72%` / `3.10%` / `0.9973` | `1.54%` / `3.47%` / `3.46%` / `0.9920` | `34.86%` / `19.48%` / `15.52%` / `0.9446` | `32.92%` / `16.48%` / `0.36%` / `0.9997` |

### 4.3 Individual Model Zero-Shot Cross-Dataset Generalization & CPU Latency

| Model | Size (MiB) | ORT CPU p50 / p95 (4t) | Unseen CASIA AUC *(live / spoof med `p`)* | Unseen NUAA AUC *(live / spoof med `p`)* |
|---|---:|---:|---|---|
| `2.7_80x80_MiniFASNetV2.onnx` | `1.66` | `1.09 / 1.29 ms` | `0.9832` (`0.957 / 0.002`) | `0.9999` (`0.998 / 0.000`) |
| `4_0_0_80x80_MiniFASNetV1SE.onnx` | `1.66` | `1.09 / 1.20 ms` | `0.9844` (`0.983 / 0.003`) | `0.9997` (`0.989 / 0.000`) |
| `vit_liveness.onnx` *(v0.1.2 / R1)* | `327.48` | `63.20 / 65.11 ms` | `0.9510` (`0.999 / 0.004`) | `0.9988` (`1.000 / 0.551`) |
| `mobilevitv2_liveness.onnx` *(v0.1.2)* | `18.13` | `9.28 / 9.55 ms` | `0.4344` (`0.924 / 0.944`) | `0.3731` (`0.556 / 0.805`) |
| `molkaatb_liveness.onnx` *(old R1)* | `82.94` | `42.92 / 44.86 ms` | `0.7613` (`0.522 / 0.408`) | `0.8000` (`0.463 / 0.376`) |
| `molkaatb_ft` INT8 *(ours)* | `83.70` | `47.05 / 54.79 ms` | `0.8322` (`0.915 / 0.108`) | `0.9792` (`0.842 / 0.052`) |
| **`dinov2_small_liveness.onnx`** *(ours)* | **`24.00`** | **`21.75 / 22.93 ms`** | **`0.8611`** (`0.860 / 0.089`) | **`0.9908`** (`0.852 / 0.023`) |
| **`convnext_tiny_liveness.onnx`** *(ours)* | **`32.25`** | **`13.97 / 16.74 ms`** | **`0.9207`** (`0.974 / 0.176`) | **`0.9885`** (`0.944 / 0.067`) |

### 4.4 Standalone Single-Model Ablations *(strictly `val_m`-calibrated threshold)*

| Standalone Model | Size / CPU p50 | CelebA `test_m` AP / BP / AUC | LCC `test_m` AP / BP / AUC | Unseen CASIA AP / BP / AUC | Unseen NUAA AP / BP / AUC |
|---|---:|---|---|---|---|
| `molkaatb_ft` INT8 (`@ +2.73`) | `83.7 MiB` / `47.0 ms` | `7.05%` / `4.88%` / `0.9944` | `1.06%` / `9.00%` / `0.9967` | `11.94%` / `54.65%` / `0.8322` | `0.00%` / `77.16%` / `0.9792` |
| `dinov2_small_ft` INT8 (`@ +3.07`) | `24.0 MiB` / `21.8 ms` | `3.73%` / `9.07%` / `0.9941` | `2.40%` / `9.77%` / `0.9904` | `2.80%` / `58.04%` / `0.8611` | `0.00%` / `70.92%` / `0.9908` |
| `convnext_tiny_ft` INT8 (`@ +1.32`) | `32.2 MiB` / `14.0 ms` | `13.28%` / `2.79%` / `0.9963` | `11.76%` / `6.68%` / `0.9755` | `24.78%` / `17.09%` / `0.9207` | `1.51%` / `19.27%` / `0.9885` |

### 4.5 Why Unseen NUAA BPCER Differs Between `v0.1.2` (`0.27%`) and Option C (`25.78%`) Despite `0.9998` AUC

On unseen NUAA (a 2010 blurry `640×480` webcam dataset), Option C achieves **`AUC = 0.9998` and `EER = 0.21%`**, with a **2.43-logit completely empty gap** between spoofs (`p99 = -1.40`, median `-5.08`) and live faces (`p5 = +1.03`, median `+2.81`). The `25.78%` BPCER is purely a threshold shift from blurry 2010 webcam optics shifting live logits from `+5.25` (modern CelebA/LCC cameras) down toward `+2.07` (`p25`) against the locked `+2.09` threshold. Conversely, `v0.1.2` got `0.27%` NUAA BPCER because `vit_base` outputs large positive logits (`+10..+13`) on almost all inputs — the exact same positive bias that caused `v0.1.2` to fail on modern screen replays (`20.41%` LCC `screen_replay`, `12.03%` CelebA `screen_photo`).

---

## 5. Live Hardware E2E Verification (Logitech C922, 1920×1080 MJPG)

Verified via [`benchmarks/probe_pad_webcam.py`](probe_pad_webcam.py) with Ensemble C (`@ +2.09`, `intra_threads=4`, `allow_spinning=False`) and confirmed in Rust release mode via `cargo test --release -p face-core --test e2e_core`:

| Live Test Scenario | Frames | Decision | Fused Logit Median *(min / max)* | `p_conv` med | `p_dino` med | PAD CPU p50 | Notes |
|---|---:|---|---:|---:|---:|---:|---|
| **Real live face (normal)** | `12` | **`12 / 12 LIVE`** | **`+5.632`** (`+4.726` / `+6.563`) | `0.9884` | `0.9873` | `34.02 ms` | `+3.54` logit margin above `+2.09` threshold (`p_eff = 0.9964`); zero score compression. |
| **Phone OLED video replay** | `15` | **`14 / 15 SPOOF`** (`0/14` 2-frame pairs) | **`-1.677`** (`-4.619` / `+2.586`) | `0.1321` | **`0.0229`** | `33.62 ms` | On tight close-up frames (9–14), `MiniFASNet` (`0.95–0.99`) and standalone `ConvNeXt` (`0.84–0.97`) were fooled, while **`DINOv2-Small` caught them (`0.077–0.353`)** and kept all 2-frame unlock pairs blocked. |
| **Printed photo #1 (fill-frame close-up)** | `12` | **`12 / 12 SPOOF`** | **`-1.589`** (`-2.157` / `-1.272`) | **`0.0799`** | `0.2798` | `35.75 ms` | Complementary to phone replay: **`ConvNeXt-Tiny` caught paper micro-texture (`0.060–0.140`)** on every frame even when `DINOv2-Small` drifted to `0.45–0.58`. |
| **Printed photo #2 (normal desk distance)** | `12` | **`12 / 12 SPOOF`** | **`-3.340`** (`-3.899` / `-2.046`) | `0.0730` | `0.0483` | `34.61 ms` | All 4 models rejected unanimously (`4.1–6.0` logits below threshold). |

### Rust Parity & Safety Verification
- **Rust vs Python parity (`celeba_spoof/test/live/9760_526108.png`):** Rust `+2.8991` (`v2=0.8273, v1=0.7962, conv=0.9509, dino=0.9721`) vs Python `+2.8636` (`v2=0.8246, v1=0.7845, conv=0.9483, dino=0.9718`).
- **Frame-2 non-bypass:** Confirmed in `e2e_core.rs` that `run_pad_with_fast_confirm` executes all 4 models on Frame 2 (both `convnext_tiny_liveness` and `dinov2_small_liveness` have `weight = 0.40 > 0.25`, preventing single-frame replay blips from bypassing PAD).
- **Completed hardware check (Framework Laptop 13, `32ac:001c`, Core Ultra X7 358H, `1920x1080` MJPG):**
  - `probe_pad_webcam.py` live face: **`6 / 6 LIVE`**, fused logit med **`+3.684`** (`+3.503` / `+4.221`), `p_conv = 0.9415`, `p_dino = 0.8288`, PAD CPU p50 = **`45.66 ms`** (standalone parallel-heavy bench: **`43.48 ms` p50 / `45.56 ms` p95**).
  - `probe_pad_webcam.py` phone OLED video replay held up: **`16 / 16 SPOOF`**, fused logit med **`-3.812`** (`-7.151` / `-3.034`), `p_conv = 0.0166`, `p_dino = 0.0072`, PAD CPU p50 = **`43.29 ms`**.
  - Live `mirud.service` lock-screen E2E (`journalctl`): phone video, phone photo, and printed photograph all **`spoof_denied`** (`-8.95`, `-7.38`, `-4.10`); 7 repeated lid-open & tilted-angle unlocks **`7 / 7 unlocked`** (`+2.27` to `+5.62`), **`1.15 s` avg** pre-warmed lid open (`831 ms` fastest, `262–554 ms` total AI inference), peak daemon RAM **`608.7 MB`** (down from `1.4 GB`).

---

## 6. Experimental IR / 850nm NIR PAD & Identity Benchmarks

Added **Experimental IR** support (`modality = "auto"` with automatic RGB fallback and a zero-sudo `miru ir on/off` toggle). When an IR camera (`GREY`, `Y16`/`Y10`/`Y12`, or `libcamera` monochrome IR) is active, Miru runs pure IR with a dedicated MIT-licensed **`convnext_tiny_ir_liveness.onnx`** INT8 PAD model (`32.25 MiB`, **`13.88 ms` p50 / `14.05 ms` p95** desktop CPU, `intra_threads=4`, `val`-calibrated `ir_threshold = +0.33779`, trained via [`benchmarks/train_ir_pad.py`](train_ir_pad.py) with strict zero-leakage splits). Full structured metrics live in [`benchmarks/results/ir_eval_report.json`](results/ir_eval_report.json).

### 6.1 Real 850nm NIR Baseline (`EricJaebeom/CBSR-NIR-Face`, 197 subjects, disjoint 118/39/40 split)

| Component | Real 850nm NIR Result (Held-Out Val+Test / Test) | Takeaway |
|---|---|---|
| **SCRFD-2.5G (`480×480`)** | **`100.00%`** detect rate (`1,580/1,580` val+test, `800/800` test) | Works natively on 850nm NIR without retraining. |
| **ArcFace `w600k_r50` (`@ τ = 0.45`)** | **`AUC = 1.0000`**, 5-frame centroid **`0.00%` FRR / `0.00%` FAR** (1:1 `0.013%` FRR / `0.00016%` FAR) | Keep `ir_cosine_threshold = 0.45` (parity with RGB). |
| **OCEC-M Attention Gate (`@ 0.50`)** | `71.84%` single-frame eyes-open pass (`73.12%` test; `92.63%` glasses, `67.26%` no glasses) | Multi-frame unlock absorbs single-frame misses; users can toggle eyes-open if needed on dark-pupil IR sensors. |
| **BEFORE: 4-Model RGB PAD (`@ +2.09`)** | **`52.02%` BPCER** (`45.88%` test; `MiniFASNetV2` median `p = 0.031`) | RGB PAD rejects ~half of real IR faces — dedicated IR PAD is mandatory. |
| **AFTER: `convnext_tiny_ir_liveness.onnx` (`@ +0.33779`)** | **`0.00%` BPCER** (`0/800` test, `0/780` val; test logit med **`+8.579`**, min **`+6.129`**) | Clean separation with >5.7-logit safety margin on real 850nm NIR faces. |

### 6.2 Held-Out IR PAD Spoof Evaluation (`@ +0.33779`, Zero Test Leakage)

| Held-Out Test Set | Category | APCER / BPCER | Notes |
|---|---|---:|---|
| **Real 850nm NIR Live** (`CBSR-NIR-Face` test, 800 imgs) | Live (`BPCER`) | **`0.00%`** | 40 unseen subjects (`logit med +8.579`, `min +6.129`). |
| **Pitch-Black NIR Screens** (400 imgs, 0–18 intensity + glare) | Screen Spoof (`APCER`) | **`0.00%`** | Real OLED/LCD screens emit ~0 850nm IR (`logit med -5.751`, `max -4.169`). |
| **Monochrome `CelebA-Spoof test_m`** (`AUC = 0.9915`) | 3D Mask (`APCER`) | **`0.42%`** | Worst-case residual-contrast monochrome spoof stress test. |
| **Monochrome `CelebA-Spoof test_m`** | Printed Photo (`APCER`) | **`3.45%`** | Catches IR-reflective paper prints where IR-only unlockers like Howdy have zero check. |
| **Monochrome `CelebA-Spoof test_m`** | Screen Photo (`APCER`) / Live (`BPCER`) | `4.98%` / `4.88%` | Even hypothetical reflective monochrome screen photos are blocked >95% single-frame. |
| **Monochrome `LCC-FASD test_m`** (`AUC = 0.9745`) | Eval Spoof (`APCER`) / Live (`BPCER`) | **`0.12%`** / `7.97%` | Hypothetical residual-contrast monochrome replay: `10.62%` single-frame (`~1.1%` over 2 frames). |

> **Experimental Caveat:** Public non-gated physical 850nm spoof datasets do not exist; live BPCER was measured on real 850nm studio NIR (`CBSR-NIR-Face`), while print/mask/replay APCER was measured on held-out monochrome spoofs plus pitch-black NIR screen simulation. IR remains marked **Experimental** until validated on physical laptop/tablet IR hardware (e.g., Surface Pro 11 `aarch64` & ThinkPad/Dell USB IR cameras).
