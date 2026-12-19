use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::attention::AttentionRejectReason;
use crate::capture::{
    CameraSession, CaptureError, CapturedFrame, FrameModality, is_ir_frame_emitter_off,
};
use crate::config::FaceConfig;
use crate::inference::{
    Frame2DinoCarry, FrameInference, InferenceEngine, InferenceError, ScanFrameOutcome,
    cosine_similarity,
};
use crate::liveness_flash::{
    FlashChallenge, FlashObservation, FlashVerifyOutcome, extract_face_rois, generate_challenge,
    verify_flash_response,
};
use crate::store::StoredTemplatePayload;

const SUBJECT_MIN_IOU: f32 = 0.30;
const SUBJECT_MIN_COSINE: f32 = 0.50;

pub fn bbox_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let xx1 = a[0].max(b[0]);
    let yy1 = a[1].max(b[1]);
    let xx2 = a[2].min(b[2]);
    let yy2 = a[3].min(b[3]);
    let w = (xx2 - xx1).max(0.0);
    let h = (yy2 - yy1).max(0.0);
    let inter = w * h;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let area_b = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    let denom = (area_a + area_b - inter).max(1e-6);
    inter / denom
}

/// Tracks a consistent face subject across consecutive scan frames (`IoU >= 0.3`, `cosine >= 0.5`).
#[derive(Debug, Default, Clone)]
pub struct SubjectTracker {
    anchor_bbox: Option<[f32; 4]>,
    anchor_emb: Option<[f32; 512]>,
}

impl SubjectTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, bbox_xyxy: [f32; 4], embedding: &[f32; 512]) -> bool {
        match (self.anchor_bbox, self.anchor_emb.as_ref()) {
            (None, None) => {
                self.anchor_bbox = Some(bbox_xyxy);
                self.anchor_emb = Some(*embedding);
                true
            }
            (Some(prev_box), Some(prev_emb)) => {
                let iou = bbox_iou(prev_box, bbox_xyxy);
                let sim = cosine_similarity(prev_emb, embedding);
                if iou >= SUBJECT_MIN_IOU && sim >= SUBJECT_MIN_COSINE {
                    self.anchor_bbox = Some(bbox_xyxy);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub fn reset(&mut self) {
        self.anchor_bbox = None;
        self.anchor_emb = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanProgress {
    Verifying,
    EyesClosed,
    LookAtScreen,
}

impl ScanProgress {
    pub fn detail_str(self) -> &'static str {
        match self {
            Self::Verifying => "verifying",
            Self::EyesClosed => "eyes_closed",
            Self::LookAtScreen => "look_at_screen",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ScanDecision {
    Unlocked {
        similarity: f32,
        pad_score: f32,
        flash_verified: bool,
        frames: usize,
    },
    NoMatch {
        best_similarity: f32,
        pad_score: f32,
        frames: usize,
    },
    SpoofDenied {
        pad_score: f32,
        frames: usize,
    },
    AttentionFailed {
        reason: String,
        frames: usize,
    },
    FlashFailed {
        reason: String,
        frames: usize,
    },
    NoFace {
        frames: usize,
    },
    IrEmitterOff {
        frames: usize,
    },
    ModalityMismatch {
        template_modality: String,
        active_modality: String,
        frames: usize,
    },
    TimedOut {
        frames: usize,
    },
    Cancelled {
        frames: usize,
    },
}

/// Callback invoked when the passive recognition+PAD quorum succeeds and active screen-flash is enabled.
///
/// `start_challenge` dispatches `flash_challenge` to the UI immediately without blocking, and
/// `poll_acks` returns newly received `(step_idx, t_ack_mono_ns)` timestamps while camera frames
/// are captured concurrently during the active illumination sequence.
pub trait FlashCoordinator {
    fn start_challenge(&mut self, challenge: &FlashChallenge) -> Result<(), String>;
    fn poll_acks(&mut self) -> Result<Vec<(usize, u64)>, String>;
}

pub struct NoopFlashCoordinator;
impl FlashCoordinator for NoopFlashCoordinator {
    fn start_challenge(&mut self, _challenge: &FlashChallenge) -> Result<(), String> {
        Err("no flash coordinator attached".to_string())
    }
    fn poll_acks(&mut self) -> Result<Vec<(usize, u64)>, String> {
        Err("no flash coordinator attached".to_string())
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ScanTiming {
    pub f1_cap_ms: u64,
    pub total_cap_ms: u64,
    pub total_inf_ms: u64,
    pub fast_confirm_used: bool,
    pub stale_dropped: usize,
    pub att_short_circuits: usize,
    pub pad_short_circuits: usize,
    pub modality: Option<FrameModality>,
}

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("camera capture failed: {0}")]
    Capture(#[from] CaptureError),
    #[error("inference failed: {0}")]
    Inference(#[from] InferenceError),
}

/// Evaluates a live/replay camera scan against `template`, passive PAD, subject binding,
/// and optional active screen-flash liveness.
#[allow(clippy::too_many_arguments)]
pub fn run_verification_scan(
    camera: &mut CameraSession,
    engine: &InferenceEngine,
    config: &FaceConfig,
    template: &StoredTemplatePayload,
    challenge_id: u64,
    flash_active: bool,
    flash_coord: Option<&mut dyn FlashCoordinator>,
    cancel_flag: Option<&AtomicBool>,
    require_attention_override: Option<bool>,
    on_progress: Option<&mut dyn FnMut(ScanProgress)>,
) -> Result<ScanDecision, PipelineError> {
    let mut timing = ScanTiming::default();
    run_verification_scan_timed(
        camera,
        engine,
        config,
        template,
        challenge_id,
        flash_active,
        flash_coord,
        cancel_flag,
        require_attention_override,
        on_progress,
        &mut timing,
    )
}

/// Same as `run_verification_scan`, populating `timing` with per-stage capture/inference durations.
#[allow(clippy::too_many_arguments)]
pub fn run_verification_scan_timed(
    camera: &mut CameraSession,
    engine: &InferenceEngine,
    config: &FaceConfig,
    template: &StoredTemplatePayload,
    challenge_id: u64,
    flash_active: bool,
    mut flash_coord: Option<&mut dyn FlashCoordinator>,
    cancel_flag: Option<&AtomicBool>,
    require_attention_override: Option<bool>,
    mut on_progress: Option<&mut dyn FnMut(ScanProgress)>,
    timing: &mut ScanTiming,
) -> Result<ScanDecision, PipelineError> {
    let t_drain = Instant::now();
    let _ = camera.drain_stale()?;
    let drain_ms = t_drain.elapsed().as_millis() as u64;

    let scan_start = Instant::now();
    let scan_timeout = Duration::from_millis(config.recognition.scan_timeout_ms);
    let no_face_timeout = Duration::from_millis(config.recognition.no_face_timeout_ms);
    let required_consecutive = config.recognition.min_consecutive_frames.max(1);
    let require_attention =
        require_attention_override.unwrap_or(config.recognition.require_attention);

    let mut tracker = SubjectTracker::new();
    let mut consecutive_ok = 0usize;
    let mut frames_seen = 0usize;
    let mut any_face_seen = false;
    let mut best_sim = f32::NEG_INFINITY;
    let mut last_pad_score = 0.0f32;
    let mut spoof_seen = false;
    let mut attention_blocked = false;
    let mut last_attention_reason: Option<AttentionRejectReason> = None;
    let mut last_progress: Option<(ScanProgress, Instant)> = None;
    let mut baseline_obs: Vec<FlashObservation> = Vec::new();
    let mut last_inf: Option<FrameInference> = None;
    let mut last_frame: Option<CapturedFrame> = None;
    let mut fast_confirm_pad_score: Option<f32> = None;
    let mut frame2_dino_carry: Option<Frame2DinoCarry> = None;
    let mut att_verified_bbox: Option<[f32; 4]> = None;
    let mut last_frame_modality = FrameModality::Rgb;
    let mut ir_emitter_off_frames = 0usize;
    let mut saw_lit_ir_frame = false;

    let mut emit_progress = |prog: ScanProgress| {
        let Some(cb) = on_progress.as_deref_mut() else {
            return;
        };
        let now = Instant::now();
        let should_emit = match last_progress {
            None => true,
            Some((prev_prog, prev_at)) => {
                prev_prog != prog || now.duration_since(prev_at) >= Duration::from_millis(250)
            }
        };
        if should_emit {
            cb(prog);
            last_progress = Some((prog, now));
        }
    };

    while scan_start.elapsed() < scan_timeout {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return Ok(ScanDecision::Cancelled {
                frames: frames_seen,
            });
        }
        if !any_face_seen && scan_start.elapsed() >= no_face_timeout {
            return Ok(ScanDecision::NoFace {
                frames: frames_seen,
            });
        }

        let poll_ms = if frames_seen == 0 { 1500 } else { 1000 };
        let t_cap = Instant::now();
        let (frame, dropped) = match camera.next_latest_frame_counted(poll_ms) {
            Ok(res) => res,
            Err(CaptureError::Timeout(_)) => {
                timing.total_cap_ms = timing
                    .total_cap_ms
                    .saturating_add(t_cap.elapsed().as_millis() as u64);
                if !any_face_seen && scan_start.elapsed() >= no_face_timeout {
                    return Ok(ScanDecision::NoFace {
                        frames: frames_seen,
                    });
                }
                continue;
            }
            Err(CaptureError::EndOfStream) => break,
            Err(e) => return Err(PipelineError::Capture(e)),
        };
        let cap_ms = t_cap.elapsed().as_millis() as u64;
        if frames_seen == 0 {
            timing.f1_cap_ms = drain_ms.saturating_add(cap_ms);
        }
        timing.total_cap_ms = timing.total_cap_ms.saturating_add(cap_ms);
        timing.stale_dropped = timing.stale_dropped.saturating_add(dropped);
        frames_seen += 1;
        last_frame_modality = frame.modality;
        timing.modality = Some(frame.modality);

        if frame.modality.is_ir() {
            if is_ir_frame_emitter_off(&frame.rgb) {
                ir_emitter_off_frames += 1;
                if !saw_lit_ir_frame && ir_emitter_off_frames >= 3 {
                    return Ok(ScanDecision::IrEmitterOff {
                        frames: frames_seen,
                    });
                }
                continue;
            }
            saw_lit_ir_frame = true;
            ir_emitter_off_frames = 0;
        }

        let tmpl_mod = template.normalized_modality();
        let active_mod = frame.modality.as_str();
        if tmpl_mod != active_mod {
            return Ok(ScanDecision::ModalityMismatch {
                template_modality: tmpl_mod.to_string(),
                active_modality: active_mod.to_string(),
                frames: frames_seen,
            });
        }

        let t_inf = Instant::now();
        let is_final_confirm_frame = !frame.modality.is_ir()
            && consecutive_ok >= 1
            && consecutive_ok + 1 >= required_consecutive;
        let carry_pad = fast_confirm_pad_score.filter(|_| is_final_confirm_frame);
        let carry_dino = frame2_dino_carry.filter(|_| is_final_confirm_frame);
        if carry_pad.is_some() || carry_dino.is_some() {
            timing.fast_confirm_used = true;
        }
        let outcome = engine.infer_frame_for_scan_fast_with_carry(
            &frame.rgb,
            frame.width,
            frame.height,
            frame.modality,
            require_attention,
            carry_pad,
            carry_dino,
            att_verified_bbox,
        )?;
        timing.total_inf_ms = timing
            .total_inf_ms
            .saturating_add(t_inf.elapsed().as_millis() as u64);

        let inf = match outcome {
            ScanFrameOutcome::NoFace => {
                consecutive_ok = 0;
                fast_confirm_pad_score = None;
                frame2_dino_carry = None;
                continue;
            }
            ScanFrameOutcome::AttentionRejectedFast {
                detection,
                attention,
                ..
            } => {
                // Continuous face already confirmed as enrolled user earlier in this scan;
                // skip ArcFace + PAD (~9ms total) and keep polling for open eyes / frontal pose.
                any_face_seen = true;
                att_verified_bbox = Some(detection.bbox_xyxy);
                consecutive_ok = 0;
                fast_confirm_pad_score = None;
                frame2_dino_carry = None;
                attention_blocked = true;
                timing.att_short_circuits = timing.att_short_circuits.saturating_add(1);
                let reason = attention.reason;
                last_attention_reason = reason;
                let prog = match reason {
                    Some(AttentionRejectReason::EyesClosed) => ScanProgress::EyesClosed,
                    Some(AttentionRejectReason::PoseAverted)
                    | Some(AttentionRejectReason::DegenerateLandmarks)
                    | None => ScanProgress::LookAtScreen,
                };
                emit_progress(prog);
                continue;
            }
            ScanFrameOutcome::Evaluated(inf) => *inf,
        };

        any_face_seen = true;
        if !tracker.observe(inf.detection.bbox_xyxy, &inf.embedding) {
            // Subject jumped or changed mid-scan: reset quorum to new subject.
            tracker.reset();
            tracker.observe(inf.detection.bbox_xyxy, &inf.embedding);
            baseline_obs.clear();
            consecutive_ok = 0;
            fast_confirm_pad_score = None;
            frame2_dino_carry = None;
            attention_blocked = false;
            last_attention_reason = None;
        }

        let sim = template.score_probe(&inf.embedding, config.recognition.match_strategy);
        best_sim = best_sim.max(sim);
        last_pad_score = inf.pad_score;

        if flash_active
            && let Some(rois) =
                extract_face_rois(&frame.rgb, frame.width, frame.height, &inf.detection.kps5)
        {
            baseline_obs.push(FlashObservation {
                timestamp_mono_ns: frame.timestamp_mono_ns,
                rois,
            });
            if baseline_obs.len() > 4 {
                baseline_obs.remove(0);
            }
        }

        let cos_threshold = config.recognition.effective_cosine_threshold(frame.modality);
        let pad_threshold = config.pad.effective_threshold(frame.modality);
        let id_ok = sim >= cos_threshold;
        let pad_ok = inf.pad_score >= pad_threshold;
        if pad_ok {
            // Clear stale spoof flag from an early dark/blurry warmup frame once live PAD passes.
            spoof_seen = false;
        } else {
            spoof_seen = true;
            if inf.pad_model_probs.len() < engine.pad_model_count_for_modality(frame.modality) {
                timing.pad_short_circuits = timing.pad_short_circuits.saturating_add(1);
            }
        }
        let att_ok = if !require_attention {
            true
        } else {
            inf.attention.as_ref().is_some_and(|a| a.passed)
        };

        if id_ok && pad_ok && att_ok {
            att_verified_bbox = Some(inf.detection.bbox_xyxy);
            if !frame.modality.is_ir() && consecutive_ok == 0 {
                // Never bypass replay-specialist heavy PAD models (`molkaatb` or weight > 0.25)
                // on Frame 2 via MiniFASNet fast-confirm.
                let has_replay_specialist = config.pad.models.iter().any(|m| {
                    m.weight > 0.25 || m.name.to_ascii_lowercase().contains("molkaatb")
                });
                let strong_sim = sim >= (cos_threshold + 0.13).max(0.55);
                let strong_pad = inf.pad_score >= pad_threshold + 1.0;
                fast_confirm_pad_score = if !has_replay_specialist && strong_sim && strong_pad {
                    Some(inf.pad_score)
                } else {
                    None
                };
                frame2_dino_carry = if strong_sim && inf.pad_score >= pad_threshold + 0.5 {
                    inf.pad_model_probs
                        .iter()
                        .find(|(n, _)| n.to_ascii_lowercase().contains("dinov2"))
                        .map(|(_, p)| Frame2DinoCarry {
                            prev_bbox_xyxy: inf.detection.bbox_xyxy,
                            dinov2_prob: *p,
                        })
                } else {
                    None
                };
            }
            consecutive_ok += 1;
            last_inf = Some(inf);
            last_frame = Some(frame);
            emit_progress(ScanProgress::Verifying);
            if consecutive_ok >= required_consecutive {
                break;
            }
        } else if id_ok && pad_ok && !att_ok {
            // Blink tolerance: closed-eye or temporarily averted-pose frames keep scanning
            // without fast rejection, spoof flag, or lockout strike.
            att_verified_bbox = Some(inf.detection.bbox_xyxy);
            timing.att_short_circuits = timing.att_short_circuits.saturating_add(1);
            consecutive_ok = 0;
            fast_confirm_pad_score = None;
            frame2_dino_carry = None;
            attention_blocked = true;
            let reason = inf.attention.as_ref().and_then(|a| a.reason);
            last_attention_reason = reason;
            let prog = match reason {
                Some(AttentionRejectReason::EyesClosed) => ScanProgress::EyesClosed,
                Some(AttentionRejectReason::PoseAverted)
                | Some(AttentionRejectReason::DegenerateLandmarks)
                | None => ScanProgress::LookAtScreen,
            };
            emit_progress(prog);
        } else {
            att_verified_bbox = None;
            consecutive_ok = 0;
            fast_confirm_pad_score = None;
            frame2_dino_carry = None;
        }
    }

    if consecutive_ok < required_consecutive {
        if !any_face_seen {
            if ir_emitter_off_frames > 0 && !saw_lit_ir_frame {
                return Ok(ScanDecision::IrEmitterOff {
                    frames: frames_seen,
                });
            }
            return Ok(ScanDecision::NoFace {
                frames: frames_seen,
            });
        }
        let eff_cos_threshold = config
            .recognition
            .effective_cosine_threshold(last_frame_modality);
        if spoof_seen && best_sim >= eff_cos_threshold {
            return Ok(ScanDecision::SpoofDenied {
                pad_score: last_pad_score,
                frames: frames_seen,
            });
        }
        if best_sim < eff_cos_threshold {
            return Ok(ScanDecision::NoMatch {
                best_similarity: best_sim,
                pad_score: last_pad_score,
                frames: frames_seen,
            });
        }
        if attention_blocked {
            let reason = last_attention_reason
                .map(|r| r.as_str().to_string())
                .unwrap_or_else(|| "attention_failed".to_string());
            return Ok(ScanDecision::AttentionFailed {
                reason,
                frames: frames_seen,
            });
        }
        return Ok(ScanDecision::TimedOut {
            frames: frames_seen,
        });
    }

    let matched_inf = last_inf
        .as_ref()
        .expect("last_inf populated when consecutive_ok >= 1");
    let matched_sim = template.score_probe(&matched_inf.embedding, config.recognition.match_strategy);

    // Screens emit visible light, not near-infrared; skip active screen-flash challenge on IR scans.
    let is_ir_scan = last_frame.as_ref().is_some_and(|f| f.modality.is_ir());
    if !flash_active || is_ir_scan {
        return Ok(ScanDecision::Unlocked {
            similarity: matched_sim,
            pad_score: matched_inf.pad_score,
            flash_verified: false,
            frames: frames_seen,
        });
    }

    let Some(coord) = flash_coord.as_deref_mut() else {
        return Ok(ScanDecision::FlashFailed {
            reason: "flash required/active without UI flash coordinator".to_string(),
            frames: frames_seen,
        });
    };

    let challenge = generate_challenge(challenge_id, &config.flash);
    if let Err(reason) = coord.start_challenge(&challenge) {
        return Ok(ScanDecision::FlashFailed {
            reason,
            frames: frames_seen,
        });
    }

    let n_steps = challenge.steps.len();
    let mut ack_slots: Vec<Option<u64>> = vec![None; n_steps];
    let total_flash_window_ms: u64 = challenge.steps.iter().map(|s| s.duration_ms).sum::<u64>()
        + config.flash.exposure_tail_ms
        + 350;
    let flash_deadline = Instant::now() + Duration::from_millis(total_flash_window_ms);

    let mut flash_obs = Vec::new();
    let kps_ref = last_inf
        .as_ref()
        .map(|i| i.detection.kps5)
        .unwrap_or([[0.0; 2]; 5]);
    let _ = last_frame;

    while Instant::now() < flash_deadline {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return Ok(ScanDecision::Cancelled {
                frames: frames_seen,
            });
        }
        match coord.poll_acks() {
            Ok(new_acks) => {
                for (step_idx, ts_ns) in new_acks {
                    if step_idx < n_steps && ack_slots[step_idx].is_none() {
                        ack_slots[step_idx] = Some(ts_ns);
                    }
                }
            }
            Err(reason) => {
                return Ok(ScanDecision::FlashFailed {
                    reason,
                    frames: frames_seen,
                });
            }
        }

        match camera.next_frame(120) {
            Ok(frm) => {
                frames_seen += 1;
                let kps = match engine.detect_primary(&frm.rgb, frm.width, frm.height)? {
                    Some(det) => det.kps5,
                    None => kps_ref,
                };
                if let Some(rois) = extract_face_rois(&frm.rgb, frm.width, frm.height, &kps) {
                    flash_obs.push(FlashObservation {
                        timestamp_mono_ns: frm.timestamp_mono_ns,
                        rois,
                    });
                }
                if ack_slots.iter().all(Option::is_some) {
                    let last_ack_end_ns = ack_slots
                        .last()
                        .and_then(|o| *o)
                        .unwrap_or(0)
                        .saturating_add(
                            challenge
                                .steps
                                .last()
                                .map(|s| s.duration_ms)
                                .unwrap_or(config.flash.step_ms)
                                .saturating_mul(1_000_000),
                        )
                        .saturating_add(config.flash.exposure_tail_ms.saturating_mul(1_000_000));
                    if frm.timestamp_mono_ns >= last_ack_end_ns {
                        break;
                    }
                }
            }
            Err(CaptureError::Timeout(_)) => {
                if ack_slots.iter().all(Option::is_some) {
                    let settle_ns = config.flash.exposure_settle_ms.saturating_mul(1_000_000);
                    if let Some(last_ack_mono_ns) = ack_slots.last().and_then(|o| *o)
                        && flash_obs.iter().any(|obs| {
                            obs.timestamp_mono_ns >= last_ack_mono_ns.saturating_add(settle_ns)
                        })
                    {
                        break;
                    }
                }
                continue;
            }
            Err(CaptureError::EndOfStream) => break,
            Err(e) => return Err(PipelineError::Capture(e)),
        }
    }

    if let Ok(new_acks) = coord.poll_acks() {
        for (step_idx, ts_ns) in new_acks {
            if step_idx < n_steps && ack_slots[step_idx].is_none() {
                ack_slots[step_idx] = Some(ts_ns);
            }
        }
    }

    let t_ack_mono_ns: Vec<u64> = match ack_slots.into_iter().collect::<Option<Vec<u64>>>() {
        Some(v) => v,
        None => {
            return Ok(ScanDecision::FlashFailed {
                reason: "timed out waiting for flash_ack from UI".to_string(),
                frames: frames_seen,
            });
        }
    };

    let flash_outcome: FlashVerifyOutcome = verify_flash_response(
        &challenge,
        &baseline_obs,
        &flash_obs,
        &t_ack_mono_ns,
        &config.flash,
    );
    if flash_outcome.verified {
        Ok(ScanDecision::Unlocked {
            similarity: matched_sim,
            pad_score: matched_inf.pad_score,
            flash_verified: true,
            frames: frames_seen,
        })
    } else {
        Ok(ScanDecision::FlashFailed {
            reason: flash_outcome
                .reason
                .unwrap_or_else(|| "flash liveness verification failed".to_string()),
            frames: frames_seen,
        })
    }
}

/// Helper to capture `K` face embeddings for enrollment using an open `CameraSession`.
#[derive(Debug, Clone)]
pub struct EnrollmentCaptureDiag {
    pub embeddings: Vec<[f32; 512]>,
    pub faces_seen: usize,
    pub pad_passed: usize,
    pub best_pad_score: Option<f32>,
    pub pad_threshold: f32,
    pub modality: FrameModality,
    pub ir_emitter_off: bool,
}

pub fn capture_enrollment_embeddings_with_diag(
    camera: &mut CameraSession,
    engine: &InferenceEngine,
    captures: usize,
    timeout_ms: u64,
) -> Result<EnrollmentCaptureDiag, PipelineError> {
    let _ = camera.drain_stale()?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut pad_threshold = engine.pad_threshold();
    let mut modality = if camera.is_ir() {
        FrameModality::IrGray8
    } else {
        FrameModality::Rgb
    };
    let mut embeddings = Vec::with_capacity(captures);
    let mut faces_seen = 0usize;
    let mut pad_passed = 0usize;
    let mut best_pad_score: Option<f32> = None;
    let mut ir_emitter_off_frames = 0usize;
    let mut saw_lit_ir = false;

    while embeddings.len() < captures && Instant::now() < deadline {
        match camera.next_latest_frame(1000) {
            Ok(frame) => {
                modality = frame.modality;
                pad_threshold = engine.pad_threshold_for_modality(frame.modality);
                if frame.modality.is_ir() {
                    if is_ir_frame_emitter_off(&frame.rgb) {
                        ir_emitter_off_frames += 1;
                        if !saw_lit_ir && ir_emitter_off_frames >= 3 {
                            return Ok(EnrollmentCaptureDiag {
                                embeddings,
                                faces_seen,
                                pad_passed,
                                best_pad_score,
                                pad_threshold,
                                modality,
                                ir_emitter_off: true,
                            });
                        }
                        continue;
                    }
                    saw_lit_ir = true;
                    ir_emitter_off_frames = 0;
                }
                if let Some(inf) = engine.infer_frame_with_attention_and_modality(
                    &frame.rgb,
                    frame.width,
                    frame.height,
                    frame.modality,
                    false,
                )? {
                    faces_seen += 1;
                    best_pad_score = Some(match best_pad_score {
                        Some(prev) => prev.max(inf.pad_score),
                        None => inf.pad_score,
                    });
                    if inf.pad_score >= pad_threshold {
                        pad_passed += 1;
                        embeddings.push(inf.embedding);
                    }
                }
            }
            Err(CaptureError::Timeout(_)) => continue,
            Err(CaptureError::EndOfStream) => break,
            Err(e) => return Err(PipelineError::Capture(e)),
        }
    }
    let ir_emitter_off = faces_seen == 0 && ir_emitter_off_frames > 0 && !saw_lit_ir;
    Ok(EnrollmentCaptureDiag {
        embeddings,
        faces_seen,
        pad_passed,
        best_pad_score,
        pad_threshold,
        modality,
        ir_emitter_off,
    })
}

pub fn capture_enrollment_embeddings(
    camera: &mut CameraSession,
    engine: &InferenceEngine,
    captures: usize,
    timeout_ms: u64,
) -> Result<Vec<[f32; 512]>, PipelineError> {
    capture_enrollment_embeddings_with_diag(camera, engine, captures, timeout_ms)
        .map(|d| d.embeddings)
}

pub type SharedInferenceEngine = Arc<InferenceEngine>;
