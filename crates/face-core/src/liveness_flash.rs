use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::config::FlashConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlashPattern {
    LeftBright,
    RightBright,
}

impl FlashPattern {
    pub fn signal_sign(self) -> f32 {
        match self {
            Self::LeftBright => 1.0,
            Self::RightBright => -1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlashStep {
    pub pattern: FlashPattern,
    pub duration_ms: u64,
    pub opacity: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlashChallenge {
    pub challenge_id: u64,
    pub steps: Vec<FlashStep>,
}

pub fn generate_challenge(challenge_id: u64, cfg: &FlashConfig) -> FlashChallenge {
    let first_left = rand::thread_rng().gen_bool(0.5);
    let order = if first_left {
        [FlashPattern::LeftBright, FlashPattern::RightBright]
    } else {
        [FlashPattern::RightBright, FlashPattern::LeftBright]
    };
    FlashChallenge {
        challenge_id,
        steps: order
            .into_iter()
            .map(|pattern| FlashStep {
                pattern,
                duration_ms: cfg.step_ms,
                opacity: cfg.opacity,
            })
            .collect(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FaceRois {
    pub left_cheek_mean: f32,
    pub right_cheek_mean: f32,
    pub nose_left_mean: f32,
    pub nose_right_mean: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct FlashObservation {
    pub timestamp_mono_ns: u64,
    pub rois: FaceRois,
}

#[derive(Debug, Clone)]
pub struct FlashVerifyOutcome {
    pub verified: bool,
    pub correlation: f32,
    pub shading_asymmetry: f32,
    pub mean_delta_lr_left_bright: f32,
    pub mean_delta_lr_right_bright: f32,
    pub nose_flip_diff: f32,
    pub reason: Option<String>,
}

fn mean_luma_rect(
    rgb: &[u8],
    width: usize,
    height: usize,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
) -> Option<f32> {
    if width == 0 || height == 0 || rgb.len() < width * height * 3 {
        return None;
    }
    let ix1 = (x1.floor() as isize).clamp(0, (width - 1) as isize) as usize;
    let iy1 = (y1.floor() as isize).clamp(0, (height - 1) as isize) as usize;
    let ix2 = (x2.ceil() as isize).clamp(0, (width - 1) as isize) as usize;
    let iy2 = (y2.ceil() as isize).clamp(0, (height - 1) as isize) as usize;
    if ix2 < ix1 || iy2 < iy1 {
        return None;
    }
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for y in iy1..=iy2 {
        for x in ix1..=ix2 {
            let idx = (y * width + x) * 3;
            let luma = (0.299 * rgb[idx] as f64
                + 0.587 * rgb[idx + 1] as f64
                + 0.114 * rgb[idx + 2] as f64)
                / 255.0;
            sum += luma;
            count += 1;
        }
    }
    if count == 0 {
        None
    } else {
        Some((sum / count as f64) as f32)
    }
}

/// Extracts left-cheek, right-cheek, and nose-bridge left/right ROIs from SCRFD 5 keypoints.
pub fn extract_face_rois(
    rgb: &[u8],
    width: u32,
    height: u32,
    kps5: &[[f32; 2]; 5],
) -> Option<FaceRois> {
    let w = width as usize;
    let h = height as usize;
    let [eye_l, eye_r, nose, mouth_l, mouth_r] = *kps5;
    let dx = eye_r[0] - eye_l[0];
    let dy = eye_r[1] - eye_l[1];
    let d = (dx * dx + dy * dy).sqrt().max(12.0);

    let r_cheek = (0.22 * d).clamp(4.0, 32.0);
    let lc_x = (eye_l[0] + mouth_l[0]) * 0.5 - 0.15 * d;
    let lc_y = (eye_l[1] + nose[1]) * 0.5 + 0.10 * d;
    let rc_x = (eye_r[0] + mouth_r[0]) * 0.5 + 0.15 * d;
    let rc_y = (eye_r[1] + nose[1]) * 0.5 + 0.10 * d;

    let left_cheek_mean =
        mean_luma_rect(rgb, w, h, lc_x - r_cheek, lc_y - r_cheek, lc_x + r_cheek, lc_y + r_cheek)?;
    let right_cheek_mean =
        mean_luma_rect(rgb, w, h, rc_x - r_cheek, rc_y - r_cheek, rc_x + r_cheek, rc_y + r_cheek)?;

    let bridge_x = ((eye_l[0] + eye_r[0]) * 0.5 + nose[0]) * 0.5;
    let bridge_y = (eye_l[1] + eye_r[1]) * 0.25 + nose[1] * 0.75;
    let nr_h = (0.15 * d).clamp(3.0, 20.0);
    let nr_w_in = (0.02 * d).max(1.0);
    let nr_w_out = (0.18 * d).clamp(4.0, 24.0);

    let nose_left_mean = mean_luma_rect(
        rgb,
        w,
        h,
        bridge_x - nr_w_out,
        bridge_y - nr_h,
        bridge_x - nr_w_in,
        bridge_y + nr_h,
    )?;
    let nose_right_mean = mean_luma_rect(
        rgb,
        w,
        h,
        bridge_x + nr_w_in,
        bridge_y - nr_h,
        bridge_x + nr_w_out,
        bridge_y + nr_h,
    )?;

    Some(FaceRois {
        left_cheek_mean,
        right_cheek_mean,
        nose_left_mean,
        nose_right_mean,
    })
}

fn pearson_corr(x: &[f32], y: &[f32]) -> f32 {
    if x.len() != y.len() || x.len() < 2 {
        return 0.0;
    }
    let n = x.len() as f64;
    let mx = x.iter().map(|&v| v as f64).sum::<f64>() / n;
    let my = y.iter().map(|&v| v as f64).sum::<f64>() / n;
    let mut num = 0.0f64;
    let mut vx = 0.0f64;
    let mut vy = 0.0f64;
    for (&xi, &yi) in x.iter().zip(y.iter()) {
        let dx = xi as f64 - mx;
        let dy = yi as f64 - my;
        num += dx * dy;
        vx += dx * dx;
        vy += dy * dy;
    }
    let denom = (vx * vy).sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (num / denom) as f32
    }
}

/// Verifies directional challenge-response correlation, sign flip, and 3D photometric shading asymmetry.
pub fn verify_flash_response(
    challenge: &FlashChallenge,
    baseline: &[FlashObservation],
    observations: &[FlashObservation],
    t_ack_mono_ns: &[u64],
    cfg: &FlashConfig,
) -> FlashVerifyOutcome {
    let fail = |reason: String| FlashVerifyOutcome {
        verified: false,
        correlation: 0.0,
        shading_asymmetry: 0.0,
        mean_delta_lr_left_bright: 0.0,
        mean_delta_lr_right_bright: 0.0,
        nose_flip_diff: 0.0,
        reason: Some(reason),
    };

    if baseline.is_empty() {
        return fail("missing pre-flash baseline frames".to_string());
    }
    if t_ack_mono_ns.len() != challenge.steps.len() {
        return fail(format!(
            "flash_ack count mismatch: got {}, expected {}",
            t_ack_mono_ns.len(),
            challenge.steps.len()
        ));
    }

    let bn = baseline.len() as f32;
    let base_l = baseline.iter().map(|b| b.rois.left_cheek_mean).sum::<f32>() / bn;
    let base_r = baseline.iter().map(|b| b.rois.right_cheek_mean).sum::<f32>() / bn;
    let base_nl = baseline.iter().map(|b| b.rois.nose_left_mean).sum::<f32>() / bn;
    let base_nr = baseline.iter().map(|b| b.rois.nose_right_mean).sum::<f32>() / bn;
    let base_lr = base_l - base_r;
    let base_nlr = base_nl - base_nr;
    let base_cheek_mean = ((base_l + base_r) * 0.5).max(0.1);
    let lr_sign = if cfg.invert_lr { -1.0 } else { 1.0 };

    let settle_ns = cfg.exposure_settle_ms.saturating_mul(1_000_000);
    let tail_ns = cfg.exposure_tail_ms.saturating_mul(1_000_000);

    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut left_deltas = Vec::new();
    let mut right_deltas = Vec::new();
    let mut nose_left_deltas = Vec::new();
    let mut nose_right_deltas = Vec::new();

    for (step_idx, step) in challenge.steps.iter().enumerate() {
        let t_ack = t_ack_mono_ns[step_idx];
        let win_start = t_ack.saturating_add(settle_ns);
        let win_end = t_ack
            .saturating_add(step.duration_ms.saturating_mul(1_000_000))
            .saturating_add(tail_ns);

        let mut step_hits = 0usize;
        for obs in observations {
            if obs.timestamp_mono_ns >= win_start && obs.timestamp_mono_ns <= win_end {
                step_hits += 1;
                let delta_lr =
                    ((obs.rois.left_cheek_mean - obs.rois.right_cheek_mean) - base_lr) * lr_sign;
                let nose_lr =
                    ((obs.rois.nose_left_mean - obs.rois.nose_right_mean) - base_nlr) * lr_sign;
                xs.push(delta_lr);
                ys.push(step.pattern.signal_sign());
                match step.pattern {
                    FlashPattern::LeftBright => {
                        left_deltas.push(delta_lr);
                        nose_left_deltas.push(nose_lr);
                    }
                    FlashPattern::RightBright => {
                        right_deltas.push(delta_lr);
                        nose_right_deltas.push(nose_lr);
                    }
                }
            }
        }
        if step_hits == 0 {
            return fail(format!(
                "no captured frames fell inside flash window for step {step_idx}"
            ));
        }
    }

    if left_deltas.is_empty() || right_deltas.is_empty() {
        return fail("missing LeftBright or RightBright flash observations".to_string());
    }

    let mean_left = left_deltas.iter().sum::<f32>() / left_deltas.len() as f32;
    let mean_right = right_deltas.iter().sum::<f32>() / right_deltas.len() as f32;
    let mean_nose_left = nose_left_deltas.iter().sum::<f32>() / nose_left_deltas.len() as f32;
    let mean_nose_right = nose_right_deltas.iter().sum::<f32>() / nose_right_deltas.len() as f32;

    let corr = pearson_corr(&xs, &ys);
    let shading_asymmetry = 0.5 * (mean_left - mean_right) / base_cheek_mean;
    let nose_flip_diff = mean_nose_left - mean_nose_right;

    let eps = (cfg.min_shading_asymmetry * 0.25).max(0.005);
    let mut reasons = Vec::new();

    if mean_left <= eps || mean_right >= -eps {
        reasons.push(format!(
            "directional sign flip failed (left={mean_left:.4}, right={mean_right:.4}, eps={eps:.4})"
        ));
    }
    if corr < cfg.min_correlation {
        reasons.push(format!(
            "temporal correlation {corr:.4} < {:.4}",
            cfg.min_correlation
        ));
    }
    if shading_asymmetry < cfg.min_shading_asymmetry {
        reasons.push(format!(
            "3D shading asymmetry {shading_asymmetry:.4} < {:.4}",
            cfg.min_shading_asymmetry
        ));
    }
    if mean_nose_left <= 0.0 || mean_nose_right >= 0.0 || nose_flip_diff < 0.003 {
        reasons.push(format!(
            "nose-bridge gradient flip failed (nose_l={mean_nose_left:.4}, nose_r={mean_nose_right:.4})"
        ));
    }

    FlashVerifyOutcome {
        verified: reasons.is_empty(),
        correlation: corr,
        shading_asymmetry,
        mean_delta_lr_left_bright: mean_left,
        mean_delta_lr_right_bright: mean_right,
        nose_flip_diff,
        reason: if reasons.is_empty() {
            None
        } else {
            Some(reasons.join("; "))
        },
    }
}
