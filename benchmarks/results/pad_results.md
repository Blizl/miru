# Offline Anti-Spoofing Benchmark (ISO/IEC 30107-3)

All thresholds and fusion weights calibrated strictly on validation splits (`val_m`, zero test leakage) and evaluated on strictly held-out `test_m` splits (`celeba_spoof` N=1,139; `lcc_fasd` N=3,766).

## Before R1 Baseline (`4-model ViT-Base @ 3.5`)

| Dataset | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `celeba_spoof` | 3.5000 | 12.03% | 4.42% | 8.23% | 0.9888 | mask:0.85%, print:6.90%, screen_photo:12.03% |
| `lcc_fasd` | 3.5000 | 20.41% | 11.82% | 16.12% | 0.9403 | eval_spoof:5.40%, screen_replay:20.41% |

## After R1 Selected Ensemble (`5-model LogitFusion w/ INT8 Molkaatb @ 1.7461`, `score_space = logit`)

Weights: `2.7_80x80_MiniFASNetV2=0.0569`, `4_0_0_80x80_MiniFASNetV1SE=0.024`, `dinov2_liveness=0.0158`, `vit_liveness=0.1178`, `molkaatb_liveness=0.7855`.

| Dataset | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `celeba_spoof` | 1.7461 | 2.49% | 13.49% | 7.99% | 0.9940 | mask:0.00%, print:1.29%, screen_photo:2.49% |
| `lcc_fasd` | 1.7461 | 6.80% | 19.28% | 13.04% | 0.9618 | eval_spoof:0.12%, screen_replay:6.80% |

- **Joint Val-Calibrated Threshold (`val_m` only, zero test leakage):** `threshold = 1.75434`

## Molkaatb FP32 vs Dynamic INT8 Ablation (Strictly `val_m`-Calibrated LogReg C=0.25 -> Held-Out `test_m`)

| Variant | Model Size | Molkaatb ORT p50 | Threshold | CelebA APCER_max | CelebA BPCER | LCC eval_spoof | LCC screen_replay | LCC BPCER |
|---|---|---|---|---|---|---|---|---|
| `molkaatb_fp32` | 327.48 | 87.95 ms | 1.7816 | 2.08% | 15.12% | 0.12% | 6.65% | 19.79% |
| `molkaatb_int8_shipped` | 82.94 | 33.30 ms | 1.7545 | 2.49% | 14.42% | 0.12% | 6.80% | 19.28% |

## Dataset: `celeba_spoof` (Test N=1139, SCRFD detect=98.2%)

| Model / Ensemble | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `MiniFASNetV2` | 0.992 | 20.34% | 48.14% | 34.24% | 0.8518 | mask:20.3%, print:3.9%, screen_photo:1.7% |
| `MiniFASNetV1SE` | 0.992 | 24.15% | 53.49% | 38.82% | 0.8167 | mask:24.2%, print:1.7%, screen_photo:3.3% |
| `MiniFASNetV2+V1SE` | 0.988 | 21.19% | 54.42% | 37.80% | 0.8457 | mask:21.2%, print:1.3%, screen_photo:1.2% |
| `DINOv2-Liveness` | 0.715 | 15.25% | 17.91% | 16.58% | 0.9209 | mask:15.3%, print:12.1%, screen_photo:14.1% |
| `ViT-Base-Liveness` | 1.000 | 15.35% | 0.46% | 7.91% | 0.9954 | mask:0.0%, print:4.3%, screen_photo:15.4% |
| `Molkaatb-ViT-FP32` | 0.779 | 4.31% | 99.07% | 51.69% | 0.7491 | mask:1.3%, print:4.3%, screen_photo:0.0% |
| `Molkaatb-ViT-INT8` | 0.782 | 4.74% | 99.07% | 51.91% | 0.7441 | mask:1.7%, print:4.7%, screen_photo:0.0% |
| `MobileViTv2-Liveness` | 0.962 | 14.83% | 91.40% | 53.11% | 0.4467 | mask:14.8%, print:10.3%, screen_photo:10.4% |
| `LogitFusion(MiniFASNet+MobileViTv2)` | 3.619 | 18.64% | 58.14% | 38.39% | 0.8263 | mask:18.6%, print:0.9%, screen_photo:0.8% |
| `LogitFusion(MiniFASNet+DINOv2)` | 0.739 | 21.61% | 12.56% | 17.08% | 0.9460 | mask:21.6%, print:11.6%, screen_photo:11.6% |
| `LogitFusion(MiniFASNet+ViT-Base)` | 6.846 | 15.77% | 0.23% | 8.00% | 0.9977 | mask:0.0%, print:6.5%, screen_photo:15.8% |
| `LogitFusion(MiniFASNet+Molkaatb-INT8)` | 1.120 | 21.19% | 43.49% | 32.34% | 0.8685 | mask:21.2%, print:6.5%, screen_photo:1.2% |
| `Before(4-Model-ViT-Base@3.5)` | 3.500 | 12.03% | 4.42% | 8.23% | 0.9888 | mask:0.8%, print:6.9%, screen_photo:12.0% |
| `LogitFusion(Selected@1.7461)` | 1.746 | 2.49% | 13.49% | 7.99% | 0.9940 | mask:0.0%, print:1.3%, screen_photo:2.5% |

- **Glance `LIGHT` mode (still-frame DENY cues)**: `APCER_max=98.71%`, `BPCER=2.56%`, `ACER=50.63%` (mask:98.3%, print:98.7%, screen_photo:96.7%)
- **Glance `HEAVY` mode (still-frame)**: `cue_unavailable_rate=97.72%` (confirm cues `flatVs3D`, `depthPose`, `blink` require temporal video window / >=12 deg yaw)

## Dataset: `lcc_fasd` (Test N=3766, SCRFD detect=99.6%)

| Model / Ensemble | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `MiniFASNetV2` | 0.852 | 30.51% | 10.28% | 20.40% | 0.9027 | eval_spoof:18.7%, screen_replay:30.5% |
| `MiniFASNetV1SE` | 0.814 | 26.86% | 10.03% | 18.44% | 0.9197 | eval_spoof:16.7%, screen_replay:26.9% |
| `MiniFASNetV2+V1SE` | 0.741 | 33.07% | 7.97% | 20.52% | 0.9214 | eval_spoof:19.2%, screen_replay:33.1% |
| `DINOv2-Liveness` | 0.799 | 30.71% | 33.42% | 32.07% | 0.7583 | eval_spoof:13.3%, screen_replay:30.7% |
| `ViT-Base-Liveness` | 0.999 | 24.42% | 22.88% | 23.65% | 0.8739 | eval_spoof:7.3%, screen_replay:24.4% |
| `Molkaatb-ViT-FP32` | 0.572 | 13.02% | 8.23% | 10.62% | 0.9747 | eval_spoof:1.0%, screen_replay:13.0% |
| `Molkaatb-ViT-INT8` | 0.579 | 13.64% | 8.23% | 10.94% | 0.9735 | eval_spoof:1.0%, screen_replay:13.6% |
| `MobileViTv2-Liveness` | 0.952 | 11.17% | 57.58% | 34.38% | 0.7890 | eval_spoof:9.5%, screen_replay:11.2% |
| `LogitFusion(MiniFASNet+MobileViTv2)` | 1.280 | 29.02% | 9.25% | 19.14% | 0.9380 | eval_spoof:15.0%, screen_replay:29.0% |
| `LogitFusion(MiniFASNet+DINOv2)` | 0.554 | 34.53% | 11.05% | 22.79% | 0.9087 | eval_spoof:15.8%, screen_replay:34.5% |
| `LogitFusion(MiniFASNet+ViT-Base)` | 1.485 | 37.59% | 1.80% | 19.70% | 0.9408 | eval_spoof:13.5%, screen_replay:37.6% |
| `LogitFusion(MiniFASNet+Molkaatb-INT8)` | 0.128 | 26.62% | 1.03% | 13.83% | 0.9769 | eval_spoof:7.4%, screen_replay:26.6% |
| `Before(4-Model-ViT-Base@3.5)` | 3.500 | 20.41% | 11.82% | 16.12% | 0.9403 | eval_spoof:5.4%, screen_replay:20.4% |
| `LogitFusion(Selected@1.7461)` | 1.746 | 6.80% | 19.28% | 13.04% | 0.9618 | eval_spoof:0.1%, screen_replay:6.8% |

- **Glance `LIGHT` mode (still-frame DENY cues)**: `APCER_max=98.15%`, `BPCER=1.54%`, `ACER=49.85%` (eval_spoof:95.6%, screen_replay:98.2%)
- **Glance `HEAVY` mode (still-frame)**: `cue_unavailable_rate=97.61%` (confirm cues `flatVs3D`, `depthPose`, `blink` require temporal video window / >=12 deg yaw)

## Per-Frame Latency Summary (ORT CPU vs OpenVINO CPU)

| Model | ORT CPU p50 (ms) | ORT CPU p95 (ms) | OV CPU p50 (ms) | OV CPU p95 (ms) |
|---|---|---|---|---|
| `minifasnet_v2` | 1.32 | 1.34 | 0.45 | 0.62 |
| `minifasnet_v1se` | 1.35 | 1.41 | 0.48 | 0.60 |
| `mobilevitv2` | 16.76 | 17.67 | 18.05 | 18.55 |
| `dinov2` | 17.15 | 18.41 | 11.09 | 11.85 |
| `vit_base` | 84.97 | 87.81 | 108.93 | 111.77 |
| `molkaatb_fp32` | 87.95 | 88.71 | 109.22 | 113.37 |
| `molkaatb` | 33.30 | 34.20 | 126.17 | 144.72 |
| `glance_5cue_still` | 8.73 | 9.02 | N/A | N/A |

## Cascade Latency Before vs After (ORT CPU, `allow_spinning = false`)

| Cascade Configuration | p50 (ms) | p95 (ms) | Mean (ms) |
|---|---|---|---|
| `before_4model_sequential` | 113.18 | 114.05 | 113.19 |
| `before_4model_parallel_heavy` | 103.32 | 104.49 | 103.42 |
| `after_5model_fp32_sequential` | 242.65 | 245.08 | 239.31 |
| `after_5model_fp32_parallel_heavy` | 167.34 | 170.08 | 162.40 |
| `after_5model_int8_sequential` | 173.01 | 177.94 | 173.43 |
| `after_5model_int8_parallel_heavy` | 124.76 | 137.59 | 126.46 |
