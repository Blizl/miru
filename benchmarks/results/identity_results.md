# Identity Verification & `FAR <= 1/50,000` Calibration Report

## 1. Preprocessing & 10-Fold Literature Sanity Check

| Model | Verified Channel | Norm | AgeDB-1k (RGB/BGR) | CFP-1k (RGB/BGR) | LFW 10-Fold | AgeDB-30 10-Fold | CFP-FP 10-Fold |
|---|---|---|---|---|---|---|---|
| `w600k_mbf` | RGB | `arcface` | 97.20% / 97.10% | 97.50% / 96.80% | 99.62% | 96.62% | 97.86% |
| `w600k_r50` | RGB | `arcface` | 98.90% / 98.60% | 99.20% / 99.10% | 99.80% | 98.02% | 99.24% |
| `glint360k_r100` | RGB | `arcface` | 99.20% / 99.20% | 99.20% / 99.00% | 99.82% | 98.42% | 99.14% |
| `adaface_ir50_webface4m` | RGB | `adaface` | 98.80% / 98.50% | 98.90% / 98.80% | 99.78% | 97.52% | 98.94% |

## 2. Subject-Disjoint Large-Scale `FAR <= 2.0e-5` (1/50,000) Evaluation

Calibration split (`N_imp = 500,000`) selects minimum `tau` with 95% Clopper-Pearson upper bound `<= 2.0e-5`; evaluated on strictly subject-disjoint Held-Out Test split (`N_imp = 500,000`).

### Dataset: `LFW` (Test subjects: 2874, Genuine: 201805, Imposter: 500000)

| Model | Single `tau` | Held-Out FAR (CP95 upper) | Held-Out FRR | TAR@2e-5 | K=5 Centroid `tau` | K=5 Centroid FAR (CP95) | K=5 Centroid FRR | K=5 Sidak `tau` | K=5 Sidak FAR (CP95) | K=5 Sidak FRR |
|---|---|---|---|---|---|---|---|---|---|---|
| `w600k_mbf` | 0.3334 | 3.20e-05 (4.86e-05) | 0.25% | 99.17% | 0.3659 | 8.00e-06 (1.83e-05) | 0.05% | 0.3707 | 1.60e-05 (2.89e-05) | 0.10% |
| `w600k_r50` | 0.3029 | 3.60e-05 (5.34e-05) | 0.15% | 97.98% | 0.3300 | 2.40e-05 (3.89e-05) | 0.05% | 0.3340 | 3.20e-05 (4.86e-05) | 0.05% |
| `glint360k_r100` | 0.3138 | 3.80e-05 (5.58e-05) | 0.14% | 98.27% | 0.3362 | 3.40e-05 (5.10e-05) | 0.05% | 0.3537 | 3.20e-05 (4.86e-05) | 0.05% |
| `adaface_ir50_webface4m` | 0.3154 | 4.20e-05 (6.05e-05) | 0.15% | 97.67% | 0.3497 | 1.20e-05 (2.37e-05) | 0.05% | 0.3715 | 2.00e-05 (3.39e-05) | 0.05% |

### Dataset: `AGEDB` (Test subjects: 284, Genuine: 25208, Imposter: 500000)

| Model | Single `tau` | Held-Out FAR (CP95 upper) | Held-Out FRR | TAR@2e-5 | K=5 Centroid `tau` | K=5 Centroid FAR (CP95) | K=5 Centroid FRR | K=5 Sidak `tau` | K=5 Sidak FAR (CP95) | K=5 Sidak FRR |
|---|---|---|---|---|---|---|---|---|---|---|
| `w600k_mbf` | 0.3918 | 1.40e-05 (2.63e-05) | 69.22% | 32.45% | 0.4191 | 1.80e-05 (3.14e-05) | 7.43% | 0.4335 | 3.80e-05 (5.58e-05) | 13.76% |
| `w600k_r50` | 0.3792 | 1.40e-05 (2.63e-05) | 34.70% | 69.29% | 0.3804 | 2.60e-05 (4.13e-05) | 2.52% | 0.4366 | 3.40e-05 (5.10e-05) | 4.79% |
| `glint360k_r100` | 0.3806 | 8.00e-06 (1.83e-05) | 19.48% | 85.00% | 0.3769 | 2.60e-05 (4.13e-05) | 2.21% | 0.4879 | 2.80e-05 (4.38e-05) | 5.00% |
| `adaface_ir50_webface4m` | 0.3708 | 2.20e-05 (3.64e-05) | 40.96% | 56.35% | 0.3963 | 1.60e-05 (2.89e-05) | 3.36% | 0.4133 | 4.00e-05 (5.81e-05) | 4.58% |

### Dataset: `CFP` (Test subjects: 250, Genuine: 9950, Imposter: 500000)

| Model | Single `tau` | Held-Out FAR (CP95 upper) | Held-Out FRR | TAR@2e-5 | K=5 Centroid `tau` | K=5 Centroid FAR (CP95) | K=5 Centroid FRR | K=5 Sidak `tau` | K=5 Sidak FAR (CP95) | K=5 Sidak FRR |
|---|---|---|---|---|---|---|---|---|---|---|
| `w600k_mbf` | 0.3534 | 1.20e-05 (2.37e-05) | 34.95% | 68.95% | 0.3602 | 1.40e-05 (2.63e-05) | 4.90% | 0.3778 | 2.40e-05 (3.89e-05) | 6.37% |
| `w600k_r50` | 0.3545 | 8.00e-06 (1.83e-05) | 13.11% | 90.50% | 0.3353 | 8.00e-06 (1.83e-05) | 1.47% | 0.4662 | 8.00e-06 (1.83e-05) | 6.19% |
| `glint360k_r100` | 0.3692 | 4.00e-06 (1.26e-05) | 10.08% | 92.72% | 0.3618 | 8.00e-06 (1.83e-05) | 1.78% | 0.4968 | 6.00e-06 (1.55e-05) | 4.77% |
| `adaface_ir50_webface4m` | 0.3605 | 8.00e-06 (1.83e-05) | 16.87% | 88.19% | 0.3550 | 1.00e-05 (2.10e-05) | 1.92% | 0.3989 | 2.00e-05 (3.39e-05) | 2.67% |

### Unified K=5 Centroid Evaluation (`cosine_threshold = 0.45`)

| Model | Max CP95 Upper | Mean FRR | Passes `<= 2.0e-5` | LFW FAR (CP95) / FRR | AgeDB-30 FAR (CP95) / FRR | CFP-FP FAR (CP95) / FRR |
|---|---|---|---|---|---|---|
| `w600k_mbf` | 1.55e-05 | 7.12% | YES | 0.00e+00 (5.99e-06) / 0.33% | 6.00e-06 (1.55e-05) / 10.69% | 2.00e-06 (9.49e-06) / 10.33% |
| `w600k_r50` | 1.26e-05 | 2.70% | YES | 0.00e+00 (5.99e-06) / 0.05% | 4.00e-06 (1.26e-05) / 4.44% | 2.00e-06 (9.49e-06) / 3.61% |
| `glint360k_r100` | 1.83e-05 | 2.00% | YES | 2.00e-06 (9.49e-06) / 0.05% | 8.00e-06 (1.83e-05) / 3.15% | 2.00e-06 (9.49e-06) / 2.81% |
| `adaface_ir50_webface4m` | 1.83e-05 | 3.38% | YES | 0.00e+00 (5.99e-06) / 0.10% | 8.00e-06 (1.83e-05) / 5.43% | 2.00e-06 (9.49e-06) / 4.63% |

## 3. Inference Latency (`Intel Core Ultra X7 358H`)

OpenVINO exposed devices on host: `['CPU']` (iGPU/NPU system Level Zero & OpenCL ICDs absent).

| Component / Model | ORT CPU p50 (ms) | ORT CPU p95 (ms) | OpenVINO CPU p50 (ms) | OpenVINO CPU p95 (ms) |
|---|---|---|---|---|
| Detector `scrfd_2.5g_bnkps.onnx@640` | 11.40 | 11.77 | 9.42 | 10.04 |
| Detector `scrfd_2.5g_bnkps.onnx@480` | 7.31 | 7.47 | 13.65 | 14.69 |
| Detector `scrfd_2.5g_bnkps.onnx@320` | 4.23 | 4.35 | 6.24 | 7.27 |
| Detector `scrfd_10g_bnkps.onnx@640` | 33.07 | 33.72 | 32.29 | 33.43 |
| Recognizer `w600k_mbf` | 6.87 | 7.18 | 3.60 | 4.82 |
| Recognizer `w600k_r50` | 25.14 | 25.83 | 35.07 | 35.52 |
| Recognizer `glint360k_r100` | 78.48 | 81.14 | 67.05 | 67.62 |
| Recognizer `adaface_ir50_webface4m` | 21.56 | 22.35 | 32.14 | 32.65 |
| Recognizer `adaface_ir101_webface12m` | 87.56 | 89.04 | 60.93 | 61.25 |
