# Third-Party Notices & Model Licenses

The source code in this repository is licensed under the **MIT License** (see [LICENSE](LICENSE)).

## Third-Party Source Components

- **ChromeOS Lock Screen Integration (`packaging/chromeos-lock/`)**:
  Derived from `ivancorrea/omarchy-chromeos-lock` (MIT License):
  - Copyright (c) 2026 Ivan Correa
  - Copyright (c) David Heinemeier Hansson (Omarchy lock screen)
- **Glance Benchmark Baseline (`benchmarks/glance_pad.py`)**:
  Clean-room port of the 5-cue heuristic scoring baseline from Glance (`glanced` 0.4.0, MIT License):
  - Copyright (c) 2026 Ayan De
- **Qt 6 (`onboarding/faceunlock-enroll`)**:
  Dynamically linked against system Qt 6 libraries (LGPL-3.0). No Qt libraries are vendored in this repository.
- **Rust Dependencies (`Cargo.toml` / `Cargo.lock`)**:
  All Rust crate dependencies use permissive licenses (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `0BSD`, `Unlicense`).

## Pretrained Model Weights (Downloaded Separately)

This repository **does not bundle** pretrained `.onnx` model weights. Model weights are fetched separately during setup and verified against pinned SHA-256 checksums in `benchmarks/selection.json`. Each model remains subject to its upstream license:

| Model | Upstream Source | License Notes |
|---|---|---|
| `scrfd_2.5g_bnkps.onnx` | InsightFace (`buffalo_l`) | InsightFace code is MIT; pretrained weights are **non-commercial research only**. |
| `w600k_r50.onnx` | InsightFace (`buffalo_l`) | InsightFace code is MIT; pretrained weights are **non-commercial research only**. |
| `2.7_80x80_MiniFASNetV2.onnx` | Minivision Silent-Face-Anti-Spoofing | **Apache-2.0**. |
| `4_0_0_80x80_MiniFASNetV1SE.onnx` | Minivision Silent-Face-Anti-Spoofing | **Apache-2.0**. |
| `vit_liveness.onnx` | Hugging Face (`nguyenkhoa/vit_Liveness_detection_v1.0`) | Fine-tuned ViT-Base checkpoint; subject to upstream Hugging Face repo & ViT (Apache-2.0) terms. |
| `mobilevitv2_liveness.onnx` | Hugging Face (`nguyenkhoa/mobilevitv2_Liveness_detection_v1.0`) | Fine-tuned MobileViTv2 checkpoint; subject to upstream Hugging Face repo & Apple Sample Code License terms. |
| `ocec_m.onnx` | GitHub ([`PINTO0309/OCEC`](https://github.com/PINTO0309/OCEC)) | **MIT License**. |
