use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use face_core::capture::{
    CameraSession, CaptureError, FrameModality, IrStrobeAction, IrStrobeTracker,
    camera_config_for_auto_ir_probe, detect_ir_camera_available, is_fail_closed_pin_error,
};
use face_core::config::CameraModality;
use face_core::inference::{DetectedFace, InferenceEngine, cosine_similarity};
use face_core::store::{build_enrolled_template_with_modality, save_template, validate_username};
use image::codecs::jpeg::JpegEncoder;
use image::{ImageBuffer, Rgb, imageops};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::state::DaemonState;

const SECTOR_COUNT: usize = 12;
const ALL_SECTORS_MASK: u32 = (1u32 << SECTOR_COUNT) - 1;
const PREVIEW_SIZE: u32 = 240;
const JPEG_QUALITY: u8 = 82;
const SESSION_TIMEOUT: Duration = Duration::from_secs(180);

/// Comfortable head-turn calibration scales in normalized 5-point landmark units
/// (tuned for effortless ~9–10° iPhone-like circular head rolls on laptop webcams).
const YAW_RING_SCALE: f32 = 0.105;
const PITCH_UP_SCALE: f32 = 0.052;
const PITCH_DOWN_SCALE: f32 = 0.058;

#[derive(Debug, Deserialize)]
pub struct GuidedEnrollPayload {
    pub user: String,
    #[serde(default = "default_passes")]
    pub passes: u8,
}

fn default_passes() -> u8 {
    2
}

#[derive(Debug, Deserialize)]
struct ClientCmd {
    cmd: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlSignal {
    Continue,
    Finish,
    Cancel,
}

struct CropTracker {
    initialized: bool,
    cx: f32,
    cy: f32,
    side: f32,
}

impl CropTracker {
    fn new() -> Self {
        Self {
            initialized: false,
            cx: 0.0,
            cy: 0.0,
            side: 0.0,
        }
    }

    fn update(&mut self, frame_w: u32, frame_h: u32, det: Option<&DetectedFace>) -> (u32, u32, u32) {
        let fw = frame_w as f32;
        let fh = frame_h as f32;
        let min_dim = fw.min(fh);

        let (target_cx, target_cy, target_side) = if let Some(d) = det {
            let [x1, y1, x2, y2] = d.bbox_xyxy;
            let bw = (x2 - x1).max(16.0);
            let bh = (y2 - y1).max(16.0);
            let side = (bw.max(bh) * 2.15).clamp(min_dim * 0.45, min_dim);
            ((x1 + x2) * 0.5, (y1 + y2) * 0.5, side)
        } else {
            (fw * 0.5, fh * 0.5, min_dim)
        };

        if !self.initialized {
            self.cx = target_cx;
            self.cy = target_cy;
            self.side = target_side;
            self.initialized = true;
        } else {
            let alpha = if det.is_some() { 0.22 } else { 0.08 };
            self.cx += (target_cx - self.cx) * alpha;
            self.cy += (target_cy - self.cy) * alpha;
            self.side += (target_side - self.side) * alpha;
        }

        let side = self.side.clamp(64.0, min_dim);
        let half = side * 0.5;
        let cx = self.cx.clamp(half, fw - half);
        let cy = self.cy.clamp(half, fh - half);
        let x0 = (cx - half).max(0.0) as u32;
        let y0 = (cy - half).max(0.0) as u32;
        let side_u = (side as u32).min(frame_w - x0).min(frame_h - y0).max(1);
        (x0, y0, side_u)
    }
}

fn encode_mirrored_preview_jpeg_b64(
    rgb: &[u8],
    frame_w: u32,
    frame_h: u32,
    crop: (u32, u32, u32),
) -> Option<String> {
    let (x0, y0, side) = crop;
    let fw = frame_w as usize;
    let side_u = side as usize;
    if side_u == 0 || (y0 + side) > frame_h || (x0 + side) > frame_w {
        return None;
    }

    let mut cropped = vec![0u8; side_u * side_u * 3];
    for dy in 0..side_u {
        let src_y = (y0 as usize) + dy;
        let dst_row = dy * side_u * 3;
        for dx in 0..side_u {
            // Mirror horizontally so the preview moves naturally like a mirror / Face ID.
            let src_x = (x0 as usize) + (side_u - 1 - dx);
            let src_idx = (src_y * fw + src_x) * 3;
            let dst_idx = dst_row + dx * 3;
            cropped[dst_idx] = rgb[src_idx];
            cropped[dst_idx + 1] = rgb[src_idx + 1];
            cropped[dst_idx + 2] = rgb[src_idx + 2];
        }
    }

    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_raw(side, side, cropped)?;
    let resized = if side != PREVIEW_SIZE {
        imageops::resize(&img, PREVIEW_SIZE, PREVIEW_SIZE, imageops::FilterType::Triangle)
    } else {
        img
    };

    let mut jpeg_buf = Vec::with_capacity(14_000);
    let mut encoder = JpegEncoder::new_with_quality(Cursor::new(&mut jpeg_buf), JPEG_QUALITY);
    encoder
        .encode(
            resized.as_raw(),
            PREVIEW_SIZE,
            PREVIEW_SIZE,
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(base64_encode(&jpeg_buf))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Computes raw normalized yaw and pitch ratios from SCRFD 5-point landmarks:
/// `[left_eye, right_eye, nose, left_mouth, right_mouth]`.
fn raw_yaw_pitch(kps5: &[[f32; 2]; 5]) -> Option<(f32, f32)> {
    let le = kps5[0];
    let re = kps5[1];
    let nose = kps5[2];
    let lm = kps5[3];
    let rm = kps5[4];

    let eye_mid_x = (le[0] + re[0]) * 0.5;
    let eye_mid_y = (le[1] + re[1]) * 0.5;
    let mouth_mid_y = (lm[1] + rm[1]) * 0.5;

    let inter_ocular = (re[0] - le[0]).hypot(re[1] - le[1]);
    let eye_to_mouth = mouth_mid_y - eye_mid_y;
    if inter_ocular < 12.0 || eye_to_mouth < 12.0 {
        return None;
    }

    let yaw_raw = (nose[0] - eye_mid_x) / inter_ocular;
    let pitch_raw = (nose[1] - eye_mid_y) / eye_to_mouth;
    if !yaw_raw.is_finite() || !pitch_raw.is_finite() {
        return None;
    }
    Some((yaw_raw, pitch_raw))
}

fn angle_to_sector(angle_deg: f32) -> usize {
    let wrapped = (angle_deg + 15.0).rem_euclid(360.0);
    ((wrapped / 30.0).floor() as usize) % SECTOR_COUNT
}

fn shortest_angle_delta(from_deg: f32, to_deg: f32) -> f32 {
    let mut d = (to_deg - from_deg).rem_euclid(360.0);
    if d > 180.0 {
        d -= 360.0;
    }
    d
}

fn positioning_hint(det: Option<&DetectedFace>, fw: u32, fh: u32) -> (&'static str, bool) {
    let Some(d) = det else {
        return ("Position your face within the frame", false);
    };
    let [x1, y1, x2, y2] = d.bbox_xyxy;
    let bw = x2 - x1;
    let bh = y2 - y1;
    let h_ratio = bh / (fh as f32);
    let cx_ratio = ((x1 + x2) * 0.5) / (fw as f32);
    let cy_ratio = ((y1 + y2) * 0.5) / (fh as f32);

    if h_ratio < 0.16 || bw < 40.0 {
        return ("Move closer", false);
    }
    if h_ratio > 0.80 {
        return ("Move a little further away", false);
    }
    if (cx_ratio - 0.5).abs() > 0.25 || (cy_ratio - 0.5).abs() > 0.25 {
        return ("Center your face in the frame", false);
    }
    ("Hold still…", true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Positioning,
    Scanning,
    Pass1Complete,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Stage::Positioning => "positioning",
            Stage::Scanning => "scanning",
            Stage::Pass1Complete => "pass1_complete",
        }
    }
}

pub async fn handle_enroll_guided(
    stream: UnixStream,
    state: Arc<DaemonState>,
    payload: GuidedEnrollPayload,
) {
    let (read_half, mut write_half) = stream.into_split();

    let send_err = |msg: &str| {
        serde_json::json!({
            "type": "error",
            "error": msg,
        })
        .to_string()
    };

    if validate_username(&payload.user).is_err() {
        let _ = write_line(&mut write_half, &send_err("invalid_username")).await;
        return;
    }

    let total_passes = payload.passes.clamp(1, 2);
    let env = state.env();
    let master_key = env.master_key.clone();

    let _scan_guard = state.scan_lock.lock().await;
    let eff_modality = state.effective_camera_modality(
        &env.config.paths.templates_dir,
        Some(&payload.user),
        env.config.camera.modality,
    );
    let ir_avail = detect_ir_camera_available(&env.config.camera);
    let mut attempt_cfgs: Vec<face_core::config::CameraConfig> = Vec::with_capacity(2);
    match eff_modality {
        CameraModality::Rgb => {
            let mut rgb_cfg = env.config.camera.clone();
            rgb_cfg.modality = CameraModality::Rgb;
            attempt_cfgs.push(rgb_cfg);
        }
        CameraModality::Ir => {
            let mut ir_cfg = env.config.camera.clone();
            ir_cfg.modality = CameraModality::Ir;
            attempt_cfgs.push(ir_cfg);
        }
        CameraModality::Auto => {
            if ir_avail && env.engine.has_ir_pad_models() {
                attempt_cfgs.push(camera_config_for_auto_ir_probe(&env.config.camera));
            }
            let mut rgb_cfg = env.config.camera.clone();
            rgb_cfg.modality = CameraModality::Rgb;
            attempt_cfgs.push(rgb_cfg);
        }
    }

    // Spawn client command reader (continue / finish / cancel / disconnect).
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ControlSignal>(16);
    let cmd_task = tokio::spawn(async move {
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => {
                    let _ = cmd_tx.send(ControlSignal::Cancel).await;
                    break;
                }
                Ok(_) => {
                    if let Ok(parsed) = serde_json::from_str::<ClientCmd>(line.trim()) {
                        let sig = match parsed.cmd.as_str() {
                            "continue" => Some(ControlSignal::Continue),
                            "finish" => Some(ControlSignal::Finish),
                            "cancel" => Some(ControlSignal::Cancel),
                            _ => None,
                        };
                        if let Some(s) = sig {
                            let is_cancel = s == ControlSignal::Cancel;
                            if cmd_tx.send(s).await.is_err() || is_cancel {
                                break;
                            }
                        }
                    }
                }
                Err(_) => {
                    let _ = cmd_tx.send(ControlSignal::Cancel).await;
                    break;
                }
            }
        }
    });

    let (out_tx, mut out_rx) = mpsc::channel::<String>(8);

    let engine: Arc<InferenceEngine> = env.engine.clone();
    let templates_dir = env.config.paths.templates_dir.clone();
    let model_sha256 = env.config.recognition.model_sha256.clone();
    let user = payload.user.clone();

    let writer_task = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            if write_line(&mut write_half, &line).await.is_err() {
                break;
            }
        }
    });

    let mut last_open_err: Option<String> = None;
    for (attempt_idx, cam_cfg) in attempt_cfgs.iter().enumerate() {
        let has_fallback = attempt_idx + 1 < attempt_cfgs.len();
        let (cam, _) = match state.acquire_camera_for_scan(cam_cfg).await {
            Ok(c) => c,
            Err(e) => {
                if has_fallback && !is_fail_closed_pin_error(&e) {
                    warn!(error = %e, "guided enroll auto IR camera open failed; falling back to RGB");
                    last_open_err = Some(format!("device_error: {e}"));
                    continue;
                }
                let _ = out_tx.send(send_err(&format!("device_error: {e}"))).await;
                last_open_err = None;
                break;
            }
        };
        let _cleanup = crate::ScanCleanupGuard {
            state: state.clone(),
        };

        let engine_c = engine.clone();
        let templates_dir_c = templates_dir.clone();
        let model_sha256_c = model_sha256.clone();
        let master_key_c = master_key.clone();
        let user_c = user.clone();
        let out_tx_c = out_tx.clone();
        let state_c = state.clone();

        let (loop_res, returned_rx) = tokio::task::spawn_blocking(move || {
            let res = run_guided_loop(
                cam,
                &engine_c,
                &user_c,
                &templates_dir_c,
                &model_sha256_c,
                &master_key_c,
                total_passes,
                has_fallback,
                &mut cmd_rx,
                &out_tx_c,
            );
            (res, cmd_rx)
        })
        .await
        .expect("guided enroll worker panicked");
        cmd_rx = returned_rx;
        drop(_cleanup);

        match loop_res {
            GuidedLoopOutcome::Finished => {
                last_open_err = None;
                break;
            }
            GuidedLoopOutcome::IrEmitterOffFallback => {
                state_c.set_ir_emitter_off(true);
                warn!(
                    user = %user,
                    "guided enroll IR frames pitch black (emitter off); falling back to RGB"
                );
                continue;
            }
        }
    }

    if let Some(err) = last_open_err {
        let _ = out_tx.send(send_err(&err)).await;
    }
    drop(out_tx);
    cmd_task.abort();
    let _ = writer_task.await;
    info!(user = %payload.user, "guided enrollment session closed");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuidedLoopOutcome {
    Finished,
    IrEmitterOffFallback,
}

async fn write_line(write_half: &mut tokio::net::unix::OwnedWriteHalf, line: &str) -> std::io::Result<()> {
    write_half.write_all(line.as_bytes()).await?;
    write_half.write_all(b"\n").await?;
    write_half.flush().await
}

#[allow(clippy::too_many_arguments)]
fn run_guided_loop(
    mut cam: CameraSession,
    engine: &InferenceEngine,
    user: &str,
    templates_dir: &std::path::Path,
    model_sha256: &str,
    master_key: &[u8; 32],
    total_passes: u8,
    allow_ir_fallback: bool,
    cmd_rx: &mut mpsc::Receiver<ControlSignal>,
    out_tx: &mpsc::Sender<String>,
) -> GuidedLoopOutcome {
    let _ = cam.drain_stale();
    let started = Instant::now();
    let mut crop_tracker = CropTracker::new();

    let mut stage = Stage::Positioning;
    let mut pass: u8 = 1;
    let mut steady_count: usize = 0;
    let mut missed_pos_frames: usize = 0;
    let mut yaw_samples: Vec<f32> = Vec::with_capacity(8);
    let mut pitch_samples: Vec<f32> = Vec::with_capacity(8);
    let mut baseline_yaw: f32 = 0.0;
    let mut baseline_pitch: f32 = 0.48;
    let mut ref_emb: Option<[f32; 512]> = None;
    let mut all_embeddings: Vec<[f32; 512]> = Vec::with_capacity(32);
    let mut baseline_pad_passed: bool = false;
    let mut last_baseline_pad: Option<f32> = None;
    let mut active_modality = if cam.is_ir() {
        FrameModality::IrGray8
    } else {
        FrameModality::Rgb
    };
    let mut ir_strobe = IrStrobeTracker::new(10);

    let mut sectors_mask: u32 = 0;
    let mut smooth_dx: f32 = 0.0;
    let mut smooth_dy: f32 = 0.0;
    let mut prev_active_angle: Option<f32> = None;
    let mut last_sector_capture = Instant::now();
    let mut last_embed_time = Instant::now() - Duration::from_secs(1);
    let mut got_first_frame = false;
    let mut last_frame_ok = Instant::now();

    let emit = |val: serde_json::Value| -> bool { out_tx.blocking_send(val.to_string()).is_ok() };

    loop {
        // Check non-blocking client commands first.
        while let Ok(sig) = cmd_rx.try_recv() {
            match sig {
                ControlSignal::Cancel => {
                    cam.close();
                    return GuidedLoopOutcome::Finished;
                }
                ControlSignal::Continue => {
                    if stage == Stage::Pass1Complete {
                        pass = 2;
                        sectors_mask = 0;
                        prev_active_angle = None;
                        last_sector_capture = Instant::now();
                        stage = Stage::Scanning;
                    }
                }
                ControlSignal::Finish => {
                    if stage == Stage::Pass1Complete {
                        cam.close();
                        finalize_and_emit(
                            user,
                            templates_dir,
                            model_sha256,
                            master_key,
                            &all_embeddings,
                            active_modality.as_str(),
                            pass,
                            total_passes,
                            &emit,
                        );
                        return GuidedLoopOutcome::Finished;
                    }
                }
            }
        }

        if started.elapsed() > SESSION_TIMEOUT {
            cam.close();
            let _ = emit(serde_json::json!({
                "type": "error",
                "error": "enrollment_timeout",
            }));
            return GuidedLoopOutcome::Finished;
        }

        if got_first_frame {
            let _ = cam.drain_stale();
        }
        let poll_timeout_ms = if got_first_frame { 500 } else { 4000 };
        let frame = match cam.next_frame(poll_timeout_ms) {
            Ok(f) => {
                got_first_frame = true;
                last_frame_ok = Instant::now();
                f
            }
            Err(CaptureError::Timeout(_)) => {
                if last_frame_ok.elapsed() > Duration::from_secs(6) {
                    warn!("camera stalled for >6s during guided enroll");
                    cam.close();
                    let _ = emit(serde_json::json!({
                        "type": "error",
                        "error": "device_error: camera timed out waiting for frames",
                    }));
                    return GuidedLoopOutcome::Finished;
                }
                continue;
            }
            Err(CaptureError::EndOfStream) => {
                cam.close();
                if active_modality.is_ir() && ir_strobe.emitter_never_lit() {
                    if allow_ir_fallback {
                        return GuidedLoopOutcome::IrEmitterOffFallback;
                    }
                    let _ = emit(serde_json::json!({
                        "type": "error",
                        "error": "ir_emitter_off: IR camera frames are dark — enable IR emitter (e.g. linux-enable-ir-emitter) or run `miru ir off`",
                    }));
                } else {
                    let _ = emit(serde_json::json!({
                        "type": "error",
                        "error": "device_error: camera stream ended unexpectedly",
                    }));
                }
                return GuidedLoopOutcome::Finished;
            }
            Err(e) => {
                warn!(error = %e, "camera frame read failed during guided enroll");
                cam.close();
                let _ = emit(serde_json::json!({
                    "type": "error",
                    "error": format!("device_error: {e}"),
                }));
                return GuidedLoopOutcome::Finished;
            }
        };

        active_modality = frame.modality;
        let pad_threshold = engine.pad_threshold_for_modality(frame.modality);
        if frame.modality.is_ir() {
            match ir_strobe.observe(&frame.rgb) {
                IrStrobeAction::Process => {}
                IrStrobeAction::SkipDarkFrame => {
                    // Skip strobed IR emitter-off frames so the preview never flashes black
                    // and Positioning does not bounce between "Position your face" and "Hold still…".
                    continue;
                }
                IrStrobeAction::EmitterOffAbort => {
                    warn!("IR frames appear all-black during guided enroll (emitter off)");
                    cam.close();
                    if allow_ir_fallback {
                        return GuidedLoopOutcome::IrEmitterOffFallback;
                    }
                    let _ = emit(serde_json::json!({
                        "type": "error",
                        "error": "ir_emitter_off: IR camera frames are dark — enable IR emitter (e.g. linux-enable-ir-emitter) or run `miru ir off`",
                    }));
                    return GuidedLoopOutcome::Finished;
                }
            }
        }

        let det = match engine.detect_primary(&frame.rgb, frame.width, frame.height) {
            Ok(d) => d,
            Err(e) => {
                warn!(error = %e, "detector error during guided enroll");
                None
            }
        };

        let crop = crop_tracker.update(frame.width, frame.height, det.as_ref());
        let preview_b64 = encode_mirrored_preview_jpeg_b64(&frame.rgb, frame.width, frame.height, crop)
            .unwrap_or_default();

        let mut hint = String::from("Move your head slowly to complete the circle");
        let mut angle_deg: f32 = 0.0;
        let mut radius: f32 = 0.0;
        let mut captured_sector: i32 = -1;

        match stage {
            Stage::Positioning => {
                let (pos_hint, good) = positioning_hint(det.as_ref(), frame.width, frame.height);
                hint = pos_hint.to_string();
                if good && let Some(d) = det.as_ref() {
                    missed_pos_frames = 0;
                    if let Some((yr, pr)) = raw_yaw_pitch(&d.kps5) {
                        steady_count += 1;
                        yaw_samples.push(yr);
                        pitch_samples.push(pr);

                        // Capture frontal baseline embeddings and verify PAD liveness before
                        // allowing enrollment to advance (prevents enrolling under dim/backlit
                        // conditions that would fail every subsequent unlock with spoof_denied).
                        let should_probe_pad = (steady_count == 2 || steady_count == 4)
                            || (steady_count > 4 && !baseline_pad_passed && steady_count % 2 == 0);
                        if should_probe_pad
                            && let Ok(Some(inf)) = engine.infer_frame_with_attention_and_modality(
                                &frame.rgb,
                                frame.width,
                                frame.height,
                                frame.modality,
                                true,
                            )
                        {
                            last_baseline_pad = Some(inf.pad_score);
                            let passed = inf.pad_score >= pad_threshold;
                            info!(
                                user = %user,
                                pad_score = inf.pad_score,
                                pad_threshold,
                                pad_passed = passed,
                                models = ?inf.pad_model_probs,
                                "guided enroll baseline frame diagnostics"
                            );
                            if passed {
                                baseline_pad_passed = true;
                                if ref_emb.is_none() {
                                    ref_emb = Some(inf.embedding);
                                }
                                all_embeddings.push(inf.embedding);
                            }
                        }

                        if !baseline_pad_passed
                            && let Some(score) = last_baseline_pad
                            && score < pad_threshold
                        {
                            hint = format!(
                                "Lighting looks dim or backlit (liveness {score:.2} < {pad_threshold:.2}) — add light in front of you"
                            );
                        }

                        if steady_count >= 4 && baseline_pad_passed && ref_emb.is_some() {
                            baseline_yaw =
                                yaw_samples.iter().sum::<f32>() / (yaw_samples.len() as f32);
                            baseline_pitch =
                                pitch_samples.iter().sum::<f32>() / (pitch_samples.len() as f32);
                            info!(
                                user = %user,
                                baseline_yaw = baseline_yaw,
                                baseline_pitch = baseline_pitch,
                                "guided enroll calibrated baseline; entering 360° scan"
                            );
                            stage = Stage::Scanning;
                            last_sector_capture = Instant::now();
                            hint = "Move your head slowly to complete the circle".to_string();
                        }
                    }
                } else {
                    missed_pos_frames += 1;
                    if missed_pos_frames >= 3 {
                        steady_count = 0;
                        yaw_samples.clear();
                        pitch_samples.clear();
                        if !baseline_pad_passed {
                            last_baseline_pad = None;
                        }
                    } else if steady_count > 0 {
                        // Keep prompt stable across a single transient dropped frame.
                        hint = "Hold still…".to_string();
                    }
                }
            }
            Stage::Scanning => {
                if let Some(d) = det.as_ref() {
                    if let Some((yr, pr)) = raw_yaw_pitch(&d.kps5) {
                        // Mirrored screen space: turning left -> -dx (9 o'clock), right -> +dx (3 o'clock).
                        let raw_dx = -(yr - baseline_yaw) / YAW_RING_SCALE;
                        let dp = pr - baseline_pitch;
                        let raw_dy = if dp < 0.0 {
                            dp / PITCH_UP_SCALE
                        } else {
                            dp / PITCH_DOWN_SCALE
                        };
                        smooth_dx += (raw_dx - smooth_dx) * 0.48;
                        smooth_dy += (raw_dy - smooth_dy) * 0.48;

                        radius = smooth_dx.hypot(smooth_dy);
                        angle_deg = smooth_dx.atan2(-smooth_dy).to_degrees().rem_euclid(360.0);

                        let filled_count = sectors_mask.count_ones();
                        let stalled = filled_count >= 9
                            && last_sector_capture.elapsed() > Duration::from_secs(5);
                        let min_radius = if stalled { 0.40 } else { 0.52 };

                        if (min_radius..=4.2).contains(&radius) {
                            let primary_sec = angle_to_sector(angle_deg);
                            let mut sectors_to_mark = vec![primary_sec];

                            // Bridge smoothly across 1 intermediate sector if the user swept briskly.
                            if let Some(prev_ang) = prev_active_angle {
                                let delta = shortest_angle_delta(prev_ang, angle_deg);
                                if delta.abs() > 20.0 && delta.abs() <= 75.0 {
                                    let mid_ang = (prev_ang + delta * 0.5).rem_euclid(360.0);
                                    let mid_sec = angle_to_sector(mid_ang);
                                    if mid_sec != primary_sec {
                                        sectors_to_mark.push(mid_sec);
                                    }
                                }
                            }
                            prev_active_angle = Some(angle_deg);

                            let any_new = sectors_to_mark
                                .iter()
                                .any(|&s| (sectors_mask & (1u32 << s)) == 0);

                            if any_new {
                                let mut accept = true;
                                if last_embed_time.elapsed() >= Duration::from_millis(120) {
                                    if let Ok((emb, _)) = engine.run_recognizer(
                                        &frame.rgb,
                                        frame.width,
                                        frame.height,
                                        &d.kps5,
                                    ) {
                                        last_embed_time = Instant::now();
                                        if let Some(ref_v) = ref_emb.as_ref() {
                                            let sim = cosine_similarity(ref_v, &emb);
                                            if sim >= 0.38 {
                                                if sim >= 0.58 {
                                                    all_embeddings.push(emb);
                                                }
                                            } else {
                                                accept = false;
                                                hint = "Keep your face visible while turning".to_string();
                                            }
                                        }
                                    }
                                }

                                if accept {
                                    for &s in &sectors_to_mark {
                                        if (sectors_mask & (1u32 << s)) == 0 {
                                            sectors_mask |= 1u32 << s;
                                            captured_sector = s as i32;
                                            last_sector_capture = Instant::now();
                                        }
                                    }
                                }
                            }
                        } else if radius < 0.40 {
                            prev_active_angle = None;
                        }

                        if sectors_mask == ALL_SECTORS_MASK {
                            if pass < total_passes {
                                stage = Stage::Pass1Complete;
                                hint = "First Face ID scan complete.".to_string();
                            } else {
                                // Emit one final 100% frame before finalizing.
                                let _ = emit(serde_json::json!({
                                    "type": "frame",
                                    "stage": "scanning",
                                    "pass": pass,
                                    "total_passes": total_passes,
                                    "hint": "Finishing setup…",
                                    "face_detected": true,
                                    "angle_deg": angle_deg,
                                    "radius": radius,
                                    "sectors_mask": sectors_mask,
                                    "sectors_count": SECTOR_COUNT,
                                    "sectors_filled": SECTOR_COUNT,
                                    "captured_sector": captured_sector,
                                    "jpeg_b64": preview_b64,
                                }));
                                cam.close();
                                finalize_and_emit(
                                    user,
                                    templates_dir,
                                    model_sha256,
                                    master_key,
                                    &all_embeddings,
                                    active_modality.as_str(),
                                    pass,
                                    total_passes,
                                    &emit,
                                );
                                return GuidedLoopOutcome::Finished;
                            }
                        }
                    }
                } else {
                    hint = "Position your face within the frame".to_string();
                    prev_active_angle = None;
                }
            }
            Stage::Pass1Complete => {
                hint = "First Face ID scan complete.".to_string();
            }
        }

        let msg = serde_json::json!({
            "type": "frame",
            "stage": stage.as_str(),
            "pass": pass,
            "total_passes": total_passes,
            "hint": hint,
            "face_detected": det.is_some(),
            "angle_deg": angle_deg,
            "radius": radius,
            "sectors_mask": sectors_mask,
            "sectors_count": SECTOR_COUNT,
            "sectors_filled": sectors_mask.count_ones(),
            "captured_sector": captured_sector,
            "jpeg_b64": preview_b64,
        });
        if !emit(msg) {
            cam.close();
            return GuidedLoopOutcome::Finished;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_and_emit<F>(
    user: &str,
    templates_dir: &std::path::Path,
    model_sha256: &str,
    master_key: &[u8; 32],
    embeddings: &[[f32; 512]],
    modality: &str,
    pass: u8,
    total_passes: u8,
    emit: &F,
) where
    F: Fn(serde_json::Value) -> bool,
{
    match build_enrolled_template_with_modality(user, model_sha256, embeddings, modality)
        .map_err(|e| format!("enrollment_quality: {e}"))
        .and_then(|tmpl| {
            let kept = tmpl.embeddings.len();
            let mod_str = tmpl.normalized_modality().to_string();
            let path = save_template(templates_dir, master_key, &tmpl)
                .map_err(|e| format!("store_error: {e}"))?;
            Ok((kept, path, mod_str))
        }) {
        Ok((kept, path, mod_str)) => {
            let _ = emit(serde_json::json!({
                "type": "complete",
                "stage": "complete",
                "pass": pass,
                "total_passes": total_passes,
                "hint": "Face ID is now set up.",
                "user": user,
                "captures": kept,
                "modality": mod_str,
                "path": path.display().to_string(),
            }));
        }
        Err(err) => {
            let _ = emit(serde_json::json!({
                "type": "error",
                "error": err,
            }));
        }
    }
}
