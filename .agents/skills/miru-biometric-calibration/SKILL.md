---
name: miru-biometric-calibration
description: >-
  Diagnose, calibrate, benchmark, and verify changes to Miru's biometric pipeline
  (eyes-open attention gate ocec_m.onnx, RGB/IR PAD ensemble, face/eye crops,
  thresholds, and webcam exposure/backlighting controls). Use whenever tuning
  biometric thresholds, crops, preprocessing, or models, or when diagnosing
  false rejects, false accepts, or lighting-induced unlock failures in Miru.
---

# Miru Biometric Calibration & Verification Protocol

Follow this end-to-end procedure for any change to crops, preprocessing, model weights, camera controls, or decision thresholds in `face-core` or `benchmarks/`.

## 1. Diagnose with Raw Telemetry & Per-Model Breakdowns

1. Inspect recent daemon decisions in `journalctl -u mirud.service` first to isolate which gate failed:
   - `outcome=no_attention` / high `att_short_circuits` → attention / eyes-open gate (`crates/face-core/src/attention.rs`).
   - `authentication spoof_denied` → PAD gate (`crates/face-core/src/inference.rs`, `pad.threshold`).
   - Low `similarity` → ArcFace recognition (`w600k_r50.onnx`).
2. When diagnosing PAD failures, capture live frames with `benchmarks/.venv/bin/python` and log **both**:
   - Per-model probabilities, logits, and weighted contributions (`MiniFASNetV2`, `MiniFASNetV1SE`, `convnext_tiny_liveness`, `dinov2_small_liveness`).
   - `face_luma` vs whole-frame `frame_luma` and `v4l2-ctl -d /dev/video0 --list-ctrls-menus` — strong backlighting shows low `face_luma` alongside bright `frame_luma` (`~2×` ratio) even in a brightly lit room.

## 2. Check Upstream Training & Preprocessing Parity First

Before tuning any threshold or weight, verify exact parity with the upstream model's training/inference code:

- **Attention (`ocec_m.onnx`, `PINTO0309/OCEC`):** `RGB`, `[0.0, 1.0]`, `[1, 3, 24, 40]`, tight eye-opening (palpebral fissure) box `0.40×d × 0.18×d` excluding eyebrow/brow shadow.
- **RGB PAD (`convnext_tiny_liveness`, `dinov2_small_liveness`, `MiniFASNet*`):** exact `silent_face_crop` parity (`scale=1.2` at `224×224` `RGB` `norm="half"` for heavy models; `scale=2.7`/`4.0` at `80×80` `BGR` `raw_0_255` for MiniFASNet). Always filter out `modality == "ir"` models when evaluating RGB frames.

## 3. Measure Exact Benchmark Deltas Before Accepting Any Change

Every biometric change MUST report quantitative before/after benchmark deltas on local datasets in `benchmarks/assets/datasets/` (and explicitly state whether PAD APCER/BPCER or identity FAR/FRR changed):

- **Attention crop/threshold changes:** sweep across `LCC-FASD` live (webcam resolution, `d ≈ 134 px`), `CelebA-Spoof` live (`d ≈ 58 px`), and the reference probe `lfw/lfw_funneled/AJ_Cook/AJ_Cook_0001.jpg`. Do not optimize for tiny `LFW` thumbnails (`d ≈ 35 px`) at the expense of real webcam resolution.
- **PAD model/weight/threshold/preprocessing changes:** NEVER lower locked thresholds (`+2.09` RGB / `+0.34` IR) or drop `dinov2_small_liveness` weight (`0.40`) without full 4-dataset evaluation (`CelebA-Spoof`, `LCC-FASD`, unseen `CASIA-FASD`, unseen `NUAA`) via `benchmarks/eval_cross_pad.py` confirming all `test_m` species APCER `< 7%` (`screen_replay <= 5.54%`) and `BPCER < 5%`. Remember `dinov2_small_liveness` is what catches tight close-up phone OLED video replays when MiniFASNet and ConvNeXt are fooled.

## 4. Verify Paired Positive & Negative Live E2E on `mirud`

Unit tests alone are never sufficient for biometric changes. Always test both positive acceptance and negative rejection live against the real daemon:

1. Build release binary (`cargo build --release --bin mirud`), install to `/usr/bin/mirud`, and restart `mirud.service`.
2. **Positive E2E:** run 3+ consecutive `miru verify --user "$USER"` scans in normal relaxed posture and inspect `journalctl -u mirud.service` (`att_short_circuits`, `pad_score`, `frames`, `latency_ms`).
3. **Negative E2E:** run a paired rejection test (e.g., closed-eye `miru verify` expecting `outcome=no_attention (eyes_closed)` across all frames, or PAI spoof check expecting `spoof_denied`).
4. **Audible cues for hands-free / eyes-closed tests:** whenever asking the user to close their eyes or hold a pose, synthesize loud WAV tones via Python `wave` and play them with `pw-play` (e.g., 2 mid `660 Hz` beeps + `1.0 s` settle delay to start, 3 high `880 Hz` beeps when finished). Do not rely on quiet desktop notification sounds.

## 5. Keep Code, Harnesses, Benchmark Artifacts, and Docs in Lockstep

Before committing and pushing:

1. Sync crop/scoring logic across all 3 implementations:
   - `crates/face-core/src/attention.rs` (or `crates/face-core/src/inference.rs`)
   - `benchmarks/live_pai_harness.py`
   - `benchmarks/bench_ir.py`
2. Refresh benchmark artifacts and documentation:
   - Run `cd benchmarks && .venv/bin/python live_pai_harness.py --smoke --camera-profile framework` to regenerate `benchmarks/results/attention_results.{json,md}` and `benchmarks/results/live_smoke.json`.
   - Update `benchmarks/SELECTION.md` (and `benchmarks/HISTORY.md` if PAD changed) with the measured before/after tables.
3. Run verification gates before pushing:
   - `cargo check --workspace`
   - `cargo test --workspace --lib --features test-camera`
   - `cargo test -p face-core --test snapdragon_camera --features test-camera`
   - `cargo test -p face-core --test e2e_core --features test-camera attention_config_validation_and_pose_invariants`
   - `python3 -m py_compile benchmarks/bench_ir.py benchmarks/live_pai_harness.py`
   - Run `test_benchmarks_and_doc_sync` from `tests/acceptance_miru_updates.py`.
4. After `git push`, watch all triggered GitHub Actions workflows with `gh run list --commit "$(git rev-parse HEAD)"` and `gh run watch <id> --exit-status` (always pass the full 40-char SHA to `--commit`).
