# Offline Anti-Spoofing Benchmark (ISO/IEC 30107-3)

All thresholds and fusion weights calibrated strictly on validation splits (zero test leakage).

## Locked Production Ensemble Cross-Evaluation (`threshold = 3.2653`, `score_space = logit`)

Weights: `2.7_80x80_MiniFASNetV2=0.2`, `4_0_0_80x80_MiniFASNetV1SE=0.2`, `dinov2_liveness=0.3`, `mobilevitv2_liveness=0.3` (`RGB` + ImageNet norm).

| Dataset | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `celeba_spoof` | 3.2653 | 9.54% | 9.30% | 9.42% | 0.9825 | mask:3.39%, print:0.00%, screen_photo:9.54% |
| `lcc_fasd` | 3.2653 | 15.69% | 20.31% | 18.00% | 0.9197 | eval_spoof:2.40%, screen_replay:15.69% |

- **Joint Val-Calibrated Threshold (`celeba_spoof` val + `lcc_fasd` val, zero test leakage):** `threshold = 2.77197`

## Dataset: `celeba_spoof` (Test N=1139, SCRFD detect=98.2%)

| Model / Ensemble | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `MiniFASNetV2` | 0.992 | 20.34% | 48.14% | 34.24% | 0.8518 | mask:20.3%, print:3.9%, screen_photo:1.7% |
| `MiniFASNetV1SE` | 0.992 | 24.15% | 53.49% | 38.82% | 0.8167 | mask:24.2%, print:1.7%, screen_photo:3.3% |
| `MiniFASNetV2+V1SE` | 0.988 | 21.19% | 54.42% | 37.80% | 0.8457 | mask:21.2%, print:1.3%, screen_photo:1.2% |
| `MobileViTv2-Liveness` | 0.962 | 14.83% | 91.40% | 53.11% | 0.4467 | mask:14.8%, print:10.3%, screen_photo:10.4% |
| `DINOv2-Liveness` | 0.998 | 16.60% | 5.12% | 10.86% | 0.9850 | mask:3.0%, print:1.3%, screen_photo:16.6% |
| `ViT-Base-Liveness` | 1.000 | 15.35% | 0.46% | 7.91% | 0.9954 | mask:0.0%, print:4.3%, screen_photo:15.4% |
| `LogitFusion(MiniFASNet+MobileViTv2)` | 3.619 | 18.64% | 58.14% | 38.39% | 0.8263 | mask:18.6%, print:0.9%, screen_photo:0.8% |
| `LogitFusion(MiniFASNet+DINOv2)` | 1.781 | 13.28% | 4.42% | 8.85% | 0.9842 | mask:11.9%, print:3.4%, screen_photo:13.3% |
| `LogitFusion(MiniFASNet+ViT-Base)` | 5.831 | 16.18% | 0.23% | 8.21% | 0.9974 | mask:0.0%, print:6.5%, screen_photo:16.2% |
| `LogitFusion(MiniFASNetV2+V1SE+DINOv2+MobileViTv2)` | 2.760 | 11.62% | 7.44% | 9.53% | 0.9825 | mask:4.2%, print:0.0%, screen_photo:11.6% |
| `LogitFusion(Selected@3.2653)` | 3.265 | 9.54% | 9.30% | 9.42% | 0.9825 | mask:3.4%, print:0.0%, screen_photo:9.5% |
| `Cascade(MiniFASNet->DINOv2)` | 0.740 | 19.49% | 8.37% | 13.93% | 0.9181 | mask:19.5%, print:3.0%, screen_photo:12.9% |
| `Cascade(MiniFASNet->MobileViTv2)` | 0.940 | 18.64% | 54.42% | 36.53% | 0.8036 | mask:18.6%, print:1.3%, screen_photo:1.7% |

- **Glance `LIGHT` mode (still-frame DENY cues)**: `APCER_max=98.71%`, `BPCER=2.56%`, `ACER=50.63%` (mask:98.3%, print:98.7%, screen_photo:96.7%)
- **Glance `HEAVY` mode (still-frame)**: `cue_unavailable_rate=97.72%` (confirm cues `flatVs3D`, `depthPose`, `blink` require temporal video window / >=12 deg yaw)

## Dataset: `lcc_fasd` (Test N=3766, SCRFD detect=99.6%)

| Model / Ensemble | Threshold | APCER_max | BPCER | ACER | AUC | APCER by Species |
|---|---|---|---|---|---|---|
| `MiniFASNetV2` | 0.852 | 30.51% | 10.28% | 20.40% | 0.9027 | eval_spoof:18.7%, screen_replay:30.5% |
| `MiniFASNetV1SE` | 0.814 | 26.86% | 10.03% | 18.44% | 0.9197 | eval_spoof:16.7%, screen_replay:26.9% |
| `MiniFASNetV2+V1SE` | 0.741 | 33.07% | 7.97% | 20.52% | 0.9214 | eval_spoof:19.2%, screen_replay:33.1% |
| `MobileViTv2-Liveness` | 0.952 | 11.17% | 57.58% | 34.38% | 0.7890 | eval_spoof:9.5%, screen_replay:11.2% |
| `DINOv2-Liveness` | 0.991 | 22.30% | 22.62% | 22.46% | 0.8630 | eval_spoof:6.8%, screen_replay:22.3% |
| `ViT-Base-Liveness` | 0.999 | 24.42% | 22.88% | 23.65% | 0.8739 | eval_spoof:7.3%, screen_replay:24.4% |
| `LogitFusion(MiniFASNet+MobileViTv2)` | 1.280 | 29.02% | 9.25% | 19.14% | 0.9380 | eval_spoof:15.0%, screen_replay:29.0% |
| `LogitFusion(MiniFASNet+DINOv2)` | 1.276 | 28.31% | 13.63% | 20.97% | 0.9104 | eval_spoof:9.4%, screen_replay:28.3% |
| `LogitFusion(MiniFASNet+ViT-Base)` | 1.485 | 37.59% | 1.80% | 19.70% | 0.9408 | eval_spoof:13.5%, screen_replay:37.6% |
| `LogitFusion(MiniFASNetV2+V1SE+DINOv2+MobileViTv2)` | 1.589 | 24.10% | 12.34% | 18.22% | 0.9197 | eval_spoof:7.6%, screen_replay:24.1% |
| `LogitFusion(Selected@3.2653)` | 3.265 | 15.69% | 20.31% | 18.00% | 0.9197 | eval_spoof:2.4%, screen_replay:15.7% |
| `Cascade(MiniFASNet->DINOv2)` | 0.880 | 16.20% | 20.31% | 18.25% | 0.9247 | eval_spoof:4.8%, screen_replay:16.2% |
| `Cascade(MiniFASNet->MobileViTv2)` | 0.760 | 28.47% | 8.74% | 18.61% | 0.9335 | eval_spoof:13.8%, screen_replay:28.5% |

- **Glance `LIGHT` mode (still-frame DENY cues)**: `APCER_max=98.15%`, `BPCER=1.54%`, `ACER=49.85%` (eval_spoof:95.6%, screen_replay:98.2%)
- **Glance `HEAVY` mode (still-frame)**: `cue_unavailable_rate=97.61%` (confirm cues `flatVs3D`, `depthPose`, `blink` require temporal video window / >=12 deg yaw)

## Per-Frame Latency Summary (ORT CPU vs OpenVINO CPU)

| Model | ORT CPU p50 (ms) | ORT CPU p95 (ms) | OV CPU p50 (ms) | OV CPU p95 (ms) |
|---|---|---|---|---|
| `minifasnet_v2` | 1.32 | 1.37 | 0.54 | 0.60 |
| `minifasnet_v1se` | 1.34 | 1.51 | 0.60 | 0.69 |
| `mobilevitv2` | 17.79 | 18.53 | 17.86 | 18.24 |
| `dinov2` | 17.38 | 18.68 | 10.76 | 11.87 |
| `vit_base` | 83.78 | 85.36 | 108.33 | 112.88 |
| `glance_5cue_still` | 8.79 | 8.96 | N/A | N/A |
