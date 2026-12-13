# Eyes-Open & Attention Gate Benchmark (`ocec_m.onnx`)

- **Model:** `ocec_m.onnx` (1,693,332 bytes, SHA-256 `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e`)
- **Input Tensor:** `float32 [1, 3, 24, 40]` (`RGB`, `unit_0_1`)
- **Head-Pose Tolerances:** `|yaw_ratio| <= 0.3`, `0.22 <= pitch_ratio <= 0.78`, `|roll_deg| <= 25.0 deg`
- **Eye-Open Threshold:** `0.5` (both eyes required, blink-tolerant keep-scanning)

## Standalone `ocec_m.onnx` CPU Latency (`allow_spinning = false`)

| Config | 1-Eye p50 (ms) | 1-Eye p95 (ms) | 2-Eye Pair p50 (ms) | 2-Eye Pair p95 (ms) |
|---|---|---|---|---|
| `intra_threads = 1` | 0.408 | 0.413 | 0.815 | 0.822 |
| `intra_threads = 2` | 0.417 | 0.423 | 0.834 | 0.848 |

## Geometric 5-Landmark Head-Pose Sanity: `PASS`

| Case | Expected | Facing | `yaw_ratio` | `pitch_ratio` | `roll_deg` | Reason |
|---|---|---|---|---|---|---|
| `frontal` | `True` | `True` | 0.0 | 0.5 | 0.0 | `None` |
| `roll_20deg_ok` | `True` | `True` | 0.0 | 0.5 | 20.0 | `None` |
| `yaw_averted` | `False` | `False` | 0.4 | 0.5 | 0.0 | `PoseAverted` |
| `pitch_up_averted` | `False` | `False` | 0.0 | 0.13158 | 0.0 | `PoseAverted` |
| `pitch_down_averted` | `False` | `False` | 0.0 | 0.84211 | 0.0 | `PoseAverted` |
| `roll_35deg_averted` | `False` | `False` | 0.0 | 0.5 | 35.0 | `PoseAverted` |

## Live Webcam Face Evaluation

- `live_faces_detected = 0` during headless automated capture (empty scene in front of camera; detector-only steady-state latency recorded in `live_smoke.json`).

## Reference Face Probe (`det + [rec + att || pad]`)

- **Image:** `assets/datasets/lfw/lfw_funneled/AJ_Cook/AJ_Cook_0001.jpg`
- **Stage ms:** `det=9.81`, `rec=38.34`, `att=1.80`, `pad=184.84`, `total=195.32`
- **PAD Score:** `1.8657` (threshold `1.7461`, passed=`True`)
- **Attention:** `passed=False`, `left_open=0.23784`, `right_open=0.84102`
