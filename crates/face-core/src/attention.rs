use std::sync::Mutex;
use std::time::Instant;

use ndarray::Array4;
use ort::session::Session;
use ort::value::TensorRef;

use crate::config::AttentionConfig;
use crate::inference::{InferenceError, validate_rgb_buffer};

pub const OCEC_INPUT_W: usize = 40;
pub const OCEC_INPUT_H: usize = 24;
const MIN_LANDMARK_SPAN_PX: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionRejectReason {
    PoseAverted,
    EyesClosed,
    DegenerateLandmarks,
}

impl AttentionRejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PoseAverted => "pose_averted",
            Self::EyesClosed => "eyes_closed",
            Self::DegenerateLandmarks => "degenerate_landmarks",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HeadPoseMetrics {
    pub yaw_ratio: f32,
    pub pitch_ratio: f32,
    pub roll_deg: f32,
    pub inter_ocular_px: f32,
    pub facing_screen: bool,
}

#[derive(Debug, Clone)]
pub struct AttentionOutcome {
    pub pose: HeadPoseMetrics,
    pub left_eye_open_prob: f32,
    pub right_eye_open_prob: f32,
    pub eyes_open: bool,
    pub passed: bool,
    pub reason: Option<AttentionRejectReason>,
    pub attention_ms: f64,
}

/// Derives roll-invariant geometric head pose metrics from SCRFD 5 landmarks:
/// `kps5 = [left_eye, right_eye, nose, left_mouth, right_mouth]`.
pub fn check_head_pose(
    kps5: &[[f32; 2]; 5],
    cfg: &AttentionConfig,
) -> Result<HeadPoseMetrics, AttentionRejectReason> {
    if !kps5
        .iter()
        .all(|pt| pt[0].is_finite() && pt[1].is_finite())
    {
        return Err(AttentionRejectReason::DegenerateLandmarks);
    }

    let le = kps5[0];
    let re = kps5[1];
    let nose = kps5[2];
    let lm = kps5[3];
    let rm = kps5[4];

    let dx = re[0] - le[0];
    let dy = re[1] - le[1];
    let inter_ocular = dx.hypot(dy);
    if !inter_ocular.is_finite() || inter_ocular < MIN_LANDMARK_SPAN_PX {
        return Err(AttentionRejectReason::DegenerateLandmarks);
    }

    let u_x = [dx / inter_ocular, dy / inter_ocular];
    let u_y = [-u_x[1], u_x[0]];
    let roll_deg = dy.atan2(dx).to_degrees();

    let eye_mid = [(le[0] + re[0]) * 0.5, (le[1] + re[1]) * 0.5];
    let mouth_mid = [(lm[0] + rm[0]) * 0.5, (lm[1] + rm[1]) * 0.5];

    let eye_to_mouth =
        (mouth_mid[0] - eye_mid[0]) * u_y[0] + (mouth_mid[1] - eye_mid[1]) * u_y[1];
    if !eye_to_mouth.is_finite() || eye_to_mouth < MIN_LANDMARK_SPAN_PX {
        return Err(AttentionRejectReason::DegenerateLandmarks);
    }

    let nose_dx = nose[0] - eye_mid[0];
    let nose_dy = nose[1] - eye_mid[1];

    let yaw_ratio = (nose_dx * u_x[0] + nose_dy * u_x[1]) / inter_ocular;
    let pitch_ratio = (nose_dx * u_y[0] + nose_dy * u_y[1]) / eye_to_mouth;

    if !yaw_ratio.is_finite() || !pitch_ratio.is_finite() || !roll_deg.is_finite() {
        return Err(AttentionRejectReason::DegenerateLandmarks);
    }

    let facing_screen = yaw_ratio.abs() <= cfg.max_yaw_ratio
        && pitch_ratio >= cfg.min_pitch_ratio
        && pitch_ratio <= cfg.max_pitch_ratio
        && roll_deg.abs() <= cfg.max_roll_deg;

    Ok(HeadPoseMetrics {
        yaw_ratio,
        pitch_ratio,
        roll_deg,
        inter_ocular_px: inter_ocular,
        facing_screen,
    })
}

/// Extracts a roll-invariant `[1, 3, 24, 40]` RGB `[0.0, 1.0]` NCHW eye crop
/// centered on `kps5[eye_idx]` (`0` = left eye, `1` = right eye).
pub fn extract_eye_crop_nchw_rgb(
    rgb: &[u8],
    img_w: usize,
    img_h: usize,
    kps5: &[[f32; 2]; 5],
    eye_idx: usize,
) -> Result<Option<Array4<f32>>, InferenceError> {
    validate_rgb_buffer(rgb, img_w, img_h)?;
    if eye_idx > 1 {
        return Err(InferenceError::InvalidInput(format!(
            "invalid eye_idx {eye_idx} (expected 0 or 1)"
        )));
    }
    let le = kps5[0];
    let re = kps5[1];
    if !le[0].is_finite() || !le[1].is_finite() || !re[0].is_finite() || !re[1].is_finite() {
        return Ok(None);
    }
    let dx = re[0] - le[0];
    let dy = re[1] - le[1];
    let d = dx.hypot(dy);
    if !d.is_finite() || d < MIN_LANDMARK_SPAN_PX {
        return Ok(None);
    }

    let ux = [dx / d, dy / d];
    let uy = [-ux[1], ux[0]];
    // 0.40×d × 0.18×d matches the tight eye-opening (palpebral fissure) boxes
    // OCEC-M was trained on (DEIMv2 Wholebody34 ~22×11px, excluding the eyebrow).
    // Wider crops pull in the eyebrow/brow shadow, simultaneously depressing
    // relaxed open-eye scores and raising closed-eye false accepts.
    let crop_w = 0.40 * d;
    let crop_h = 0.18 * d;
    let center = kps5[eye_idx];
    if !center[0].is_finite() || !center[1].is_finite() {
        return Ok(None);
    }

    let max_x = (img_w - 1) as f32;
    let max_y = (img_h - 1) as f32;
    let mut blob = Array4::<f32>::zeros((1, 3, OCEC_INPUT_H, OCEC_INPUT_W));

    for py in 0..OCEC_INPUT_H {
        let ny = (py as f32 + 0.5) / (OCEC_INPUT_H as f32) - 0.5;
        let off_y = ny * crop_h;
        for px in 0..OCEC_INPUT_W {
            let nx = (px as f32 + 0.5) / (OCEC_INPUT_W as f32) - 0.5;
            let off_x = nx * crop_w;

            let sx = (center[0] + ux[0] * off_x + uy[0] * off_y).clamp(0.0, max_x);
            let sy = (center[1] + ux[1] * off_x + uy[1] * off_y).clamp(0.0, max_y);

            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let x1 = (x0 + 1).min(img_w - 1);
            let y1 = (y0 + 1).min(img_h - 1);
            let wx = sx - x0 as f32;
            let wy = sy - y0 as f32;

            let i00 = (y0 * img_w + x0) * 3;
            let i10 = (y0 * img_w + x1) * 3;
            let i01 = (y1 * img_w + x0) * 3;
            let i11 = (y1 * img_w + x1) * 3;

            let w00 = (1.0 - wx) * (1.0 - wy);
            let w10 = wx * (1.0 - wy);
            let w01 = (1.0 - wx) * wy;
            let w11 = wx * wy;

            for c in 0..3 {
                let v = rgb[i00 + c] as f32 * w00
                    + rgb[i10 + c] as f32 * w10
                    + rgb[i01 + c] as f32 * w01
                    + rgb[i11 + c] as f32 * w11;
                blob[[0, c, py, px]] = (v / 255.0).clamp(0.0, 1.0);
            }
        }
    }

    Ok(Some(blob))
}

/// Parses scalar `prob_open` from `ocec_m.onnx` output tensor (`[1]` or `[1, 1]`).
pub fn parse_eye_open_prob(dims: &[i64], slice: &[f32]) -> Result<f32, InferenceError> {
    let shape_ok = match dims {
        [1] | [1, 1] => true,
        [] => slice.len() == 1,
        _ => false,
    };
    if !shape_ok || slice.len() != 1 {
        return Err(InferenceError::InvalidOutput(format!(
            "unexpected ocec_m output shape {dims:?} (len={})",
            slice.len()
        )));
    }
    let val = slice[0];
    if !val.is_finite() {
        return Err(InferenceError::InvalidOutput(
            "non-finite ocec_m output".to_string(),
        ));
    }
    Ok(val.clamp(0.0, 1.0))
}

pub struct AttentionRunner {
    session: Mutex<Session>,
    config: AttentionConfig,
}

impl AttentionRunner {
    pub fn new(session: Session, config: AttentionConfig) -> Self {
        Self {
            session: Mutex::new(session),
            config,
        }
    }

    pub fn config(&self) -> &AttentionConfig {
        &self.config
    }

    pub fn warmup(&self) -> Result<(), InferenceError> {
        let dummy = Array4::<f32>::zeros((1, 3, OCEC_INPUT_H, OCEC_INPUT_W));
        let mut sess = self.session.lock().expect("attention mutex poisoned");
        let _ = sess.run(ort::inputs![TensorRef::from_array_view(&dummy)?])?;
        Ok(())
    }

    fn run_eye(&self, blob: &Array4<f32>) -> Result<f32, InferenceError> {
        let mut sess = self.session.lock().expect("attention mutex poisoned");
        let outputs = sess.run(ort::inputs![TensorRef::from_array_view(blob)?])?;
        let (shape, slice) = outputs[0].try_extract_tensor::<f32>()?;
        let dims: Vec<i64> = shape.iter().copied().collect();
        parse_eye_open_prob(&dims, slice)
    }

    pub fn evaluate(
        &self,
        rgb: &[u8],
        img_w: usize,
        img_h: usize,
        kps5: &[[f32; 2]; 5],
    ) -> Result<AttentionOutcome, InferenceError> {
        let t0 = Instant::now();
        validate_rgb_buffer(rgb, img_w, img_h)?;

        let pose = match check_head_pose(kps5, &self.config) {
            Ok(p) => p,
            Err(reason) => {
                return Ok(AttentionOutcome {
                    pose: HeadPoseMetrics {
                        yaw_ratio: 0.0,
                        pitch_ratio: 0.0,
                        roll_deg: 0.0,
                        inter_ocular_px: 0.0,
                        facing_screen: false,
                    },
                    left_eye_open_prob: 0.0,
                    right_eye_open_prob: 0.0,
                    eyes_open: false,
                    passed: false,
                    reason: Some(reason),
                    attention_ms: t0.elapsed().as_secs_f64() * 1000.0,
                });
            }
        };

        if !pose.facing_screen {
            return Ok(AttentionOutcome {
                pose,
                left_eye_open_prob: 0.0,
                right_eye_open_prob: 0.0,
                eyes_open: false,
                passed: false,
                reason: Some(AttentionRejectReason::PoseAverted),
                attention_ms: t0.elapsed().as_secs_f64() * 1000.0,
            });
        }

        let Some(left_blob) = extract_eye_crop_nchw_rgb(rgb, img_w, img_h, kps5, 0)? else {
            return Ok(AttentionOutcome {
                pose,
                left_eye_open_prob: 0.0,
                right_eye_open_prob: 0.0,
                eyes_open: false,
                passed: false,
                reason: Some(AttentionRejectReason::DegenerateLandmarks),
                attention_ms: t0.elapsed().as_secs_f64() * 1000.0,
            });
        };
        let Some(right_blob) = extract_eye_crop_nchw_rgb(rgb, img_w, img_h, kps5, 1)? else {
            return Ok(AttentionOutcome {
                pose,
                left_eye_open_prob: 0.0,
                right_eye_open_prob: 0.0,
                eyes_open: false,
                passed: false,
                reason: Some(AttentionRejectReason::DegenerateLandmarks),
                attention_ms: t0.elapsed().as_secs_f64() * 1000.0,
            });
        };

        let left_prob = self.run_eye(&left_blob)?;
        let right_prob = self.run_eye(&right_blob)?;
        let thr = self.config.eye_open_threshold;
        let eyes_open = left_prob >= thr && right_prob >= thr;
        let reason = if eyes_open {
            None
        } else {
            Some(AttentionRejectReason::EyesClosed)
        };

        Ok(AttentionOutcome {
            pose,
            left_eye_open_prob: left_prob,
            right_eye_open_prob: right_prob,
            eyes_open,
            passed: eyes_open,
            reason,
            attention_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical_kps() -> [[f32; 2]; 5] {
        // Centered frontal face with inter_ocular = 60px, eye_to_mouth = 60px, nose at 0.48
        [
            [170.0, 100.0], // left eye
            [230.0, 100.0], // right eye
            [200.0, 129.0], // nose
            [180.0, 160.0], // left mouth
            [220.0, 160.0], // right mouth
        ]
    }

    fn rotate_kps(kps: &[[f32; 2]; 5], cx: f32, cy: f32, deg: f32) -> [[f32; 2]; 5] {
        let rad = deg.to_radians();
        let (s, c) = rad.sin_cos();
        let mut out = [[0.0; 2]; 5];
        for (i, pt) in kps.iter().enumerate() {
            let dx = pt[0] - cx;
            let dy = pt[1] - cy;
            out[i] = [cx + dx * c - dy * s, cy + dx * s + dy * c];
        }
        out
    }

    #[test]
    fn frontal_and_tilted_pose_metrics_are_roll_invariant() {
        let cfg = AttentionConfig::default();
        let base = canonical_kps();
        let m0 = check_head_pose(&base, &cfg).expect("frontal pose");
        assert!(m0.facing_screen);
        assert!(m0.yaw_ratio.abs() < 1e-4);
        assert!((m0.pitch_ratio - 29.0 / 60.0).abs() < 1e-4);
        assert!(m0.roll_deg.abs() < 1e-4);

        // Rotate by 15 deg (within max_roll_deg=25): yaw_ratio and pitch_ratio must stay invariant
        let tilted = rotate_kps(&base, 200.0, 120.0, 15.0);
        let m15 = check_head_pose(&tilted, &cfg).expect("15 deg tilt");
        assert!(m15.facing_screen);
        assert!((m15.yaw_ratio - m0.yaw_ratio).abs() < 1e-4);
        assert!((m15.pitch_ratio - m0.pitch_ratio).abs() < 1e-4);
        assert!((m15.roll_deg - 15.0).abs() < 1e-3);

        // Rotate by 35 deg (exceeds max_roll_deg=25): facing_screen = false
        let too_tilted = rotate_kps(&base, 200.0, 120.0, 35.0);
        let m35 = check_head_pose(&too_tilted, &cfg).expect("35 deg tilt");
        assert!(!m35.facing_screen);
    }

    #[test]
    fn averted_yaw_pitch_and_degenerate_landmarks_rejected() {
        let cfg = AttentionConfig::default();
        let mut averted_yaw = canonical_kps();
        averted_yaw[2][0] += 22.0; // 22/60 = 0.366 > 0.30
        let my = check_head_pose(&averted_yaw, &cfg).unwrap();
        assert!(!my.facing_screen);

        let mut averted_pitch_low = canonical_kps();
        averted_pitch_low[2][1] = 108.0; // 8/60 = 0.133 < 0.22
        assert!(!check_head_pose(&averted_pitch_low, &cfg).unwrap().facing_screen);

        let mut averted_pitch_high = canonical_kps();
        averted_pitch_high[2][1] = 152.0; // 52/60 = 0.866 > 0.78
        assert!(!check_head_pose(&averted_pitch_high, &cfg).unwrap().facing_screen);

        // Degenerate inter-ocular < 12px
        let tiny = [
            [100.0, 100.0],
            [105.0, 100.0],
            [102.5, 110.0],
            [100.0, 120.0],
            [105.0, 120.0],
        ];
        assert_eq!(
            check_head_pose(&tiny, &cfg).unwrap_err(),
            AttentionRejectReason::DegenerateLandmarks
        );

        // NaN landmark
        let mut nan_kps = canonical_kps();
        nan_kps[2][0] = f32::NAN;
        assert_eq!(
            check_head_pose(&nan_kps, &cfg).unwrap_err(),
            AttentionRejectReason::DegenerateLandmarks
        );
    }

    #[test]
    fn eye_crop_geometry_and_output_parser() {
        let w = 320usize;
        let h = 240usize;
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 3;
                rgb[idx] = (x % 255) as u8;
                rgb[idx + 1] = (y % 255) as u8;
                rgb[idx + 2] = 128;
            }
        }
        let kps = canonical_kps();
        let left = extract_eye_crop_nchw_rgb(&rgb, w, h, &kps, 0)
            .unwrap()
            .expect("left eye crop");
        assert_eq!(left.shape(), &[1, 3, 24, 40]);
        assert!(left.iter().all(|&v| (0.0..=1.0).contains(&v)));

        assert!((parse_eye_open_prob(&[1], &[0.85]).unwrap() - 0.85).abs() < 1e-6);
        assert!((parse_eye_open_prob(&[1, 1], &[0.12]).unwrap() - 0.12).abs() < 1e-6);
        assert!((parse_eye_open_prob(&[1], &[1.25]).unwrap() - 1.0).abs() < 1e-6);
        assert!(parse_eye_open_prob(&[1, 2], &[0.4, 0.6]).is_err());
        assert!(parse_eye_open_prob(&[1], &[f32::NAN]).is_err());
    }
}
