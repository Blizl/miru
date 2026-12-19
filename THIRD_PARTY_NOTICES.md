# Third-Party Notices & Model Licenses

The source code in this repository is licensed under the **MIT License** (see [LICENSE](LICENSE)).

## Third-Party Source & Runtime Components

- **ChromeOS Lock Screen Integration (`packaging/chromeos-lock/`)**:
  Derived from `ivancorrea/omarchy-chromeos-lock` (MIT License):
  - Copyright (c) 2026 Ivan Correa
  - Copyright (c) David Heinemeier Hansson (Omarchy lock screen)
- **Glance Benchmark Baseline (`benchmarks/glance_pad.py`)**:
  Clean-room port of the 5-cue heuristic scoring baseline from Glance (`glanced` 0.4.0, MIT License):
  - Copyright (c) 2026 Ayan De
- **Qt 6 (`onboarding/`)**:
  Dynamically linked against system Qt 6 libraries (LGPL-3.0). No Qt libraries are vendored in this repository.
- **TPM 2.0 Software Stack (`tpm2-tss`)**:
  Optionally loaded dynamically at runtime via `dlopen` (`libtss2-esys.so.0`, `libtss2-tctildr.so.0`, `libtss2-mu.so.0`, BSD-2-Clause License) when `/dev/tpmrm0` is accessible; falls back cleanly when absent.
- **Rust Dependencies (`Cargo.toml` / `Cargo.lock`)**:
  All Rust crate dependencies use permissive licenses (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `0BSD`, `Unlicense`).

## Shipping Pretrained Model Weights (Downloaded Separately)

This repository **does not bundle** pretrained `.onnx` model weights. Model weights are fetched separately during setup and verified against pinned SHA-256 checksums in `benchmarks/selection.json`. All 4 shipping Presentation Attack Detection (PAD) models are **MIT / Apache-2.0** licensed:

| Model | Role | Upstream Source & Base Model | SHA-256 | License |
|---|---|---|---|---|
| `2.7_80x80_MiniFASNetV2.onnx` | PAD (Wide-Context CNN, 80×80) | [`minivision-ai/Silent-Face-Anti-Spoofing`](https://github.com/minivision-ai/Silent-Face-Anti-Spoofing) | `ef8d885eec8c0799ca856e051bedbd9c551ad58620dc1f856f9463e73c560fc8` | **Apache-2.0** |
| `4_0_0_80x80_MiniFASNetV1SE.onnx` | PAD (Wide-Context CNN, 80×80) | [`minivision-ai/Silent-Face-Anti-Spoofing`](https://github.com/minivision-ai/Silent-Face-Anti-Spoofing) | `4ec7ec93d9f8f90dff596fe56456226b01e38f91d3bf5d1f538a3dd86d1e7008` | **Apache-2.0** |
| `convnext_tiny_liveness.onnx` | PAD (Local Micro-Texture CNN INT8, 224×224) | `timm` [`convnext_tiny.fb_in22k_ft_in1k`](https://huggingface.co/timm/convnext_tiny.fb_in22k_ft_in1k) (Liu et al., CVPR 2022), fine-tuned symmetrically with `benchmarks/train_pad.py --backlit-aug --backlit-prob 0.15 --sidelight-aug --sidelight-prob 0.15` | `a02172040534b0af250f2dd819379b4236dc1ea0d412b56576b9180b8ff6450e` | **MIT** |
| `dinov2_small_liveness.onnx` | PAD (Global Structure ViT INT8, 224×224) | [`facebook/dinov2-small`](https://huggingface.co/facebook/dinov2-small) (Oquab et al., TMLR 2024), fine-tuned symmetrically with `benchmarks/train_pad.py --freeze-early-blocks 3 --backlit-aug --backlit-prob 0.15 --sidelight-aug --sidelight-prob 0.15` | `77d3644c688460ca1a186a1238b9f074fa894517c0bfc2d3938092eb42533c68` | **Apache-2.0** |
| `scrfd_2.5g_bnkps.onnx` | Face Detector | InsightFace (`buffalo_l`, Guo et al., ICLR 2022) | `bc24bb349491481c3ca793cf89306723162c280cb284c5a5e49df3760bf5c2ce` | InsightFace code is MIT; pretrained weights are **non-commercial research only**. |
| `w600k_r50.onnx` | Face Recognizer | InsightFace (`buffalo_l`, Deng et al., CVPR 2019) | `4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43` | InsightFace code is MIT; pretrained weights are **non-commercial research only**. |
| `ocec_m.onnx` | Attention / Eyes-Open Gate | GitHub ([`PINTO0309/OCEC`](https://github.com/PINTO0309/OCEC)) | `810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e` | **MIT License** |

### Removed / Evaluated-Only Models

- **`mobilevitv2_liveness.onnx`** ([`nguyenkhoa/mobilevitv2_Liveness_detection_v1.0`](https://huggingface.co/nguyenkhoa/mobilevitv2_Liveness_detection_v1.0)): **Removed** in the R1 upgrade. Derived from `apple/mobilevitv2-1.0-imagenet1k-256` under the non-permissive Apple Sample Code License (`apple-ascl` / `other`), and previously misconfigured in RGB/ImageNet preprocessing (`AUC=0.4467`).
- **`dinov2_liveness.onnx`** ([`nguyenkhoa/dinov2_Liveness_detection_v2.2`](https://huggingface.co/nguyenkhoa/dinov2_Liveness_detection_v2.2), Apache-2.0): **Evaluated only** (excluded from shipping ensemble). Live Framework webcam testing showed severe false rejection (`p_live = 0.0008` even at 1080p) due to its `256px -> 112x112` center-crop preprocessor mismatch with `scale=1.2` face crops.

## Research Papers Surveyed & Excluded Non-Permissive Checkpoints

- **ViT (Vision Transformer):** Dosovitskiy et al., *"An Image is Worth 16x16 Words: Transformers for Image Recognition at Scale"* (ICLR 2021 — [arXiv:2010.11929](https://arxiv.org/abs/2010.11929)). Apache-2.0 backbone used by `Molkaatb/Liveness_Vit` and `nguyenkhoa/vit_Liveness_detection_v1.0`.
- **DINOv2:** Oquab et al., *"DINOv2: Learning Robust Visual Features without Supervision"* (TMLR 2024 — [arXiv:2304.07193](https://arxiv.org/abs/2304.07193)). Apache-2.0 `facebook/dinov2-small` backbone used by `nguyenkhoa/dinov2_Liveness_detection_v2.2`.
- **FSFM:** Wang et al., *"A Generalizable Face Security Foundation Model"* (CVPR 2025 — [`wolo-wolo/FSFM-CVPR25`](https://github.com/wolo-wolo/FSFM-CVPR25)). **Excluded:** official pretrained weights are `CC-BY-NC-4.0` (non-commercial); community Apache-2.0 LoRA [`ditt-a/Face-Spoofing`](https://huggingface.co/ditt-a/Face-Spoofing) (`fsfm.pt`) scored `AUC=0.685` on CelebA-Spoof and `AUC=0.577` on LCC-FASD validation splits.
- **CVPR 2024 FAS Challenge 1st Place:** He et al., *"Joint Physical-Digital Facial Attack Detection Via Simulating Spoofing Clues"* (CVPR 2024 Workshop — [`Xianhua-He/cvpr2024-face-anti-spoofing-challenge`](https://github.com/Xianhua-He/cvpr2024-face-anti-spoofing-challenge)). **MIT License** (evaluated only): `mobilenet_v3_small.pth` scored `AUC=0.8861` (`51.4%` `screen_replay` @ 10% BPCER) on LCC-FASD and `AUC=0.7537` on CelebA-Spoof validation, outperformed by `Molkaatb/Liveness_Vit`.
- **CFPL-FAS & SAFAS:** Liu et al. (CVPR 2024) and Sun et al., *"Rethinking Domain Generalization for Face Anti-spoofing: Separability and Alignment"* (CVPR 2023 — [`sunyiyou/SAFAS`](https://github.com/sunyiyou/SAFAS)). Documented for cross-domain generalization research (no permissive license).
- **FLIP / FLIP-MCL / FLIP-IT:** Srivatsan et al. (ICCV 2023 — [`koushiksrivats/FLIP`](https://github.com/koushiksrivats/FLIP)). **Excluded:** repository has no license file.
- **S-Adapter & InstructFLIP:** Cai et al. (IEEE TIFS 2024 — [`RizhaoCai/S-Adapter_FAS`](https://github.com/RizhaoCai/S-Adapter_FAS)) and Lin et al. (ACM MM 2025 — [`kunkunlin1221/InstructFLIP`](https://github.com/kunkunlin1221/InstructFLIP)). **Excluded:** repositories lack permissive licenses (and S-Adapter lacks public weights).
- **CDCN / CDCN++:** Yu et al. (CVPR 2020 — [`ZitongYu/CDCN`](https://github.com/ZitongYu/CDCN)). **Excluded:** non-commercial license clause (`NOASSERTION`).
