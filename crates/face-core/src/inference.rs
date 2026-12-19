use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ndarray::Array4;
use ort::environment::Environment;
use ort::ep;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use thiserror::Error;
use tracing::{info, warn};

use crate::attention::{AttentionOutcome, AttentionRunner};
use crate::capture::FrameModality;
use crate::config::{
    ChannelOrder, FaceConfig, PadModality, PadNorm, PadScoreSpace, RecNorm, ResolvedPadModel,
    SecurityConfig,
};
use crate::sha256_file;

/// Canonical ArcFace 5-point destination template for 112x112 crop.
pub const ARCFACE_TEMPLATE: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

static ORT_ENV: OnceLock<Environment> = OnceLock::new();

#[derive(Debug, Error)]
pub enum InferenceError {
    #[error("model verification failed for {path}: missing expected SHA-256")]
    MissingModelSha256 { path: PathBuf },
    #[error("model SHA-256 mismatch for {path}: expected {expected}, got {actual}")]
    ModelSha256Mismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error("failed to read model file {path}: {source}")]
    ModelIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("ONNX Runtime shared library not found (checked ORT_DYLIB_PATH, /usr/lib/miru/libonnxruntime.so, and /usr/lib64/miru/libonnxruntime.so)")]
    OrtLibraryNotFound,
    #[error("ONNX Runtime library verification failed for {path}: missing expected SHA-256")]
    MissingOrtDylibSha256 { path: PathBuf },
    #[error("ONNX Runtime library verification failed for {path}: invalid SHA-256 hex '{expected}'")]
    InvalidOrtDylibSha256 { path: PathBuf, expected: String },
    #[error("ONNX Runtime library SHA-256 mismatch for {path}: expected {expected}, got {actual}")]
    OrtDylibSha256Mismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error("ONNX Runtime error: {0}")]
    Ort(String),
    #[error("failed to load ONNX Runtime dynamic library: {0}")]
    OrtLoad(String),
    #[error("invalid model output shape: {0}")]
    InvalidOutput(String),
    #[error("invalid image or buffer input: {0}")]
    InvalidInput(String),
    #[error("face alignment failed (degenerate landmarks)")]
    AlignmentFailed,
}

impl<R> From<ort::Error<R>> for InferenceError {
    fn from(err: ort::Error<R>) -> Self {
        Self::Ort(err.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct DetectedFace {
    /// `[x1, y1, x2, y2]` in source image coordinates.
    pub bbox_xyxy: [f32; 4],
    pub score: f32,
    /// 5 keypoints `[left_eye, right_eye, nose, left_mouth, right_mouth]` as `[x, y]`.
    pub kps5: [[f32; 2]; 5],
}

impl DetectedFace {
    pub fn bbox_xywh(&self) -> [f32; 4] {
        let [x1, y1, x2, y2] = self.bbox_xyxy;
        [
            x1.max(0.0),
            y1.max(0.0),
            (x2 - x1).max(4.0),
            (y2 - y1).max(4.0),
        ]
    }
}

/// Safe Frame-2 DINOv2 carry state: allows skipping only `dinov2_small` on Frame 2
/// when Frame 1 cleared full 4-model PAD with strong margin (`>= threshold + 1.5`),
/// Frame 2 maintains tight face continuity (`bbox IoU >= 0.80`), and all remaining
/// Frame-2 PAD models (MiniFASNetV2/V1SE + ConvNeXt-Tiny) confirm strongly live (`>= 0.85`).
#[derive(Debug, Clone, Copy)]
pub struct Frame2DinoCarry {
    pub prev_bbox_xyxy: [f32; 4],
    pub dinov2_prob: f32,
}

#[derive(Debug, Clone)]
pub struct FrameInference {
    pub detection: DetectedFace,
    pub embedding: [f32; 512],
    pub pad_score: f32,
    pub pad_model_probs: Vec<(String, f32)>,
    pub attention: Option<AttentionOutcome>,
    pub det_ms: f64,
    pub rec_ms: f64,
    pub pad_ms: f64,
    pub total_ms: f64,
}

/// Outcome of a single live-scan frame evaluation.
#[derive(Debug, Clone)]
pub enum ScanFrameOutcome {
    /// No usable face detected (or dark/flat shutter warmup frame).
    NoFace,
    /// Attention failed on a continuous face whose identity & fast-PAD were already
    /// confirmed earlier in this scan, so ArcFace and all PAD models were skipped (~9ms).
    AttentionRejectedFast {
        detection: DetectedFace,
        attention: AttentionOutcome,
        det_ms: f64,
    },
    /// Full (or fast-PAD-only) frame evaluation completed.
    Evaluated(Box<FrameInference>),
}

pub fn verify_model_sha256(path: &Path, expected_hex: &str) -> Result<(), InferenceError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.is_empty() {
        return Err(InferenceError::MissingModelSha256 {
            path: path.to_path_buf(),
        });
    }
    let actual = sha256_file(path).map_err(|source| InferenceError::ModelIo {
        path: path.to_path_buf(),
        source,
    })?;
    if actual != expected {
        return Err(InferenceError::ModelSha256Mismatch {
            path: path.to_path_buf(),
            expected,
            actual,
        });
    }
    Ok(())
}

fn find_venv_ort_dylib(workspace_root: &Path) -> Option<PathBuf> {
    let lib_dir = workspace_root.join("benchmarks/.venv/lib");
    let entries = std::fs::read_dir(&lib_dir).ok()?;
    let mut py_dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("python"))
        })
        .collect();
    py_dirs.sort();

    for py_dir in py_dirs {
        let capi_dir = py_dir.join("site-packages/onnxruntime/capi");
        if !capi_dir.is_dir() {
            continue;
        }
        let exact = capi_dir.join("libonnxruntime.so");
        if exact.is_file() {
            return Some(exact);
        }
        if let Ok(capi_entries) = std::fs::read_dir(&capi_dir) {
            let mut so_candidates: Vec<PathBuf> = capi_entries
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == "libonnxruntime.so" || n.starts_with("libonnxruntime.so."))
                })
                .collect();
            so_candidates.sort();
            if let Some(found) = so_candidates.into_iter().next() {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_ort_dylib_path_with(
    security: &SecurityConfig,
    env_ort_path: Option<&Path>,
    system_candidates: &[&Path],
    workspace_root: &Path,
) -> Result<PathBuf, InferenceError> {
    if let Some(p) = security.ort_dylib_path.as_ref() {
        return Ok(p.clone());
    }
    if let Some(p) = env_ort_path
        && p.is_file()
    {
        return Ok(p.to_path_buf());
    }
    for candidate in system_candidates {
        if candidate.is_file() {
            return Ok(candidate.to_path_buf());
        }
    }
    if let Some(venv_so) = find_venv_ort_dylib(workspace_root) {
        return Ok(venv_so);
    }
    let cache_so = workspace_root.join(".cache/ort/libonnxruntime.so");
    if cache_so.is_file() {
        return Ok(cache_so);
    }
    Err(InferenceError::OrtLibraryNotFound)
}

fn resolve_ort_dylib_path(security: &SecurityConfig) -> Result<PathBuf, InferenceError> {
    let env_ort = std::env::var_os("ORT_DYLIB_PATH").map(PathBuf::from);
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(manifest_dir);
    resolve_ort_dylib_path_with(
        security,
        env_ort.as_deref(),
        &[
            Path::new("/usr/lib/miru/libonnxruntime.so"),
            Path::new("/usr/lib64/miru/libonnxruntime.so"),
        ],
        workspace_root,
    )
}

pub fn verify_ort_dylib_sha256(path: &Path, expected_hex: &str) -> Result<PathBuf, InferenceError> {
    let canonical = std::fs::canonicalize(path).map_err(|source| InferenceError::ModelIo {
        path: path.to_path_buf(),
        source,
    })?;
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.is_empty() {
        return Err(InferenceError::MissingOrtDylibSha256 { path: canonical });
    }
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(InferenceError::InvalidOrtDylibSha256 {
            path: canonical,
            expected,
        });
    }
    let actual = sha256_file(&canonical).map_err(|source| InferenceError::ModelIo {
        path: canonical.clone(),
        source,
    })?;
    if actual != expected {
        return Err(InferenceError::OrtDylibSha256Mismatch {
            path: canonical,
            expected,
            actual,
        });
    }
    Ok(canonical)
}

fn get_or_init_ort_env(security: &SecurityConfig) -> Result<Environment, InferenceError> {
    let dylib_path = resolve_ort_dylib_path(security)?;
    let canonical_path = verify_ort_dylib_sha256(&dylib_path, &security.ort_dylib_sha256)?;
    if let Some(env) = ORT_ENV.get() {
        return Ok(env.clone());
    }
    info!(path = %canonical_path.display(), "initializing ONNX Runtime dynamic library");
    let env = ort::init_from(&canonical_path)
        .map_err(|e| InferenceError::OrtLoad(e.to_string()))?
        .with_name("miru")
        .build()?;
    let _ = ORT_ENV.set(env.clone());
    Ok(ORT_ENV.get().cloned().unwrap_or(env))
}

fn build_session(
    env: &Environment,
    model_path: &Path,
    intra_threads: usize,
    security: &SecurityConfig,
    allow_spinning_override: Option<bool>,
) -> Result<Session, InferenceError> {
    let max_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8);
    let threads = intra_threads.clamp(1, max_cpus);
    let spin = allow_spinning_override.unwrap_or(security.allow_spinning);
    let allow_spinning = if spin { "1" } else { "0" };
    let mut builder = Session::builder(env)?
        .with_optimization_level(GraphOptimizationLevel::All)?
        .with_intra_threads(threads)?
        .with_inter_threads(1)?
        .with_config_entry("session.intra_op.allow_spinning", allow_spinning)?;

    let req_dev = security.device.trim().to_ascii_uppercase();
    let req_ep = security.execution_provider.trim().to_ascii_lowercase();
    if req_dev != "CPU" && req_ep == "openvino" {
        warn!(
            device = %security.device,
            "requested non-CPU OpenVINO EP in ORT; attempting CPU fallback if unavailable"
        );
    }
    builder = builder.with_execution_providers([ep::CPU::default().build()])?;
    Ok(builder.commit_from_file(model_path)?)
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        dot / denom
    }
}

pub fn l2_normalize_512(raw: &[f32]) -> Result<[f32; 512], InferenceError> {
    if raw.len() != 512 {
        return Err(InferenceError::InvalidOutput(format!(
            "expected 512-d embedding, got {}",
            raw.len()
        )));
    }
    let norm_sq: f32 = raw.iter().map(|v| v * v).sum();
    let norm = norm_sq.sqrt().max(1e-12);
    let mut out = [0.0f32; 512];
    for (i, &v) in raw.iter().enumerate() {
        out[i] = v / norm;
    }
    Ok(out)
}

fn softmax_slice(logits: &[f32]) -> Vec<f32> {
    let max_v = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut exps: Vec<f32> = logits.iter().map(|&v| (v - max_v).exp()).collect();
    let sum: f32 = exps.iter().sum::<f32>().max(1e-12);
    for v in &mut exps {
        *v /= sum;
    }
    exps
}

fn prob_to_logit(p: f32) -> f32 {
    let pc = p.clamp(1e-6, 1.0 - 1e-6);
    (pc / (1.0 - pc)).ln()
}

/// Checks whether a detected face region is a pitch-black or uniform shutter/auto-exposure
/// warmup frame (`mean_luma < 12.0` or `luma_std_dev < 4.0` out of 255). Samples on a
/// 4×4 stride (~0.02ms) so real dim-room faces (luma ~35-80, std > 15) are never rejected.
fn is_face_region_dark_or_flat(rgb: &[u8], img_w: usize, img_h: usize, bbox_xyxy: [f32; 4]) -> bool {
    if img_w == 0 || img_h == 0 {
        return false;
    }
    let x1 = (bbox_xyxy[0].floor().max(0.0) as usize).min(img_w - 1);
    let y1 = (bbox_xyxy[1].floor().max(0.0) as usize).min(img_h - 1);
    let x2 = (bbox_xyxy[2].ceil().max(0.0) as usize).min(img_w);
    let y2 = (bbox_xyxy[3].ceil().max(0.0) as usize).min(img_h);
    if x2 <= x1 + 4 || y2 <= y1 + 4 {
        return false;
    }

    let mut count = 0u64;
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut y = y1;
    while y < y2 {
        let row_off = y * img_w * 3;
        let mut x = x1;
        while x < x2 {
            let i = row_off + x * 3;
            let luma = 0.299 * rgb[i] as f64 + 0.587 * rgb[i + 1] as f64 + 0.114 * rgb[i + 2] as f64;
            sum += luma;
            sum_sq += luma * luma;
            count += 1;
            x += 4;
        }
        y += 4;
    }
    if count < 16 {
        return false;
    }
    let n = count as f64;
    let mean = sum / n;
    let var = (sum_sq / n - mean * mean).max(0.0);
    mean < 12.0 || var.sqrt() < 4.0
}

pub(crate) fn validate_rgb_buffer(rgb: &[u8], w: usize, h: usize) -> Result<(), InferenceError> {
    if w == 0 || h == 0 {
        return Err(InferenceError::InvalidInput(format!(
            "image dimensions must be positive, got {w}x{h}"
        )));
    }
    let expected = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| {
            InferenceError::InvalidInput(format!("image dimensions overflow: {w}x{h}"))
        })?;
    if rgb.len() < expected {
        return Err(InferenceError::InvalidInput(format!(
            "RGB buffer too small for {w}x{h}: expected at least {expected} bytes, got {}",
            rgb.len()
        )));
    }
    Ok(())
}

/// Bilinear resize matching `cv2.resize(..., INTER_LINEAR)` on tightly packed RGB24 image.
fn resize_rgb_bilinear(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Result<Vec<u8>, InferenceError> {
    validate_rgb_buffer(src, src_w, src_h)?;
    if dst_w == 0 || dst_h == 0 {
        return Err(InferenceError::InvalidInput(format!(
            "target resize dimensions must be positive, got {dst_w}x{dst_h}"
        )));
    }
    let dst_bytes = dst_w
        .checked_mul(dst_h)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| {
            InferenceError::InvalidInput(format!("target dimensions overflow: {dst_w}x{dst_h}"))
        })?;
    if src_w == dst_w && src_h == dst_h {
        return Ok(src[..dst_bytes].to_vec());
    }
    let mut dst = vec![0u8; dst_bytes];
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;
    let max_x = (src_w - 1) as isize;
    let max_y = (src_h - 1) as isize;

    // Precompute horizontal interpolation coordinates/weights once instead of
    // repeating `f64::floor` per output pixel across every row.
    let mut x_lut: Vec<(usize, usize, f32, f32)> = Vec::with_capacity(dst_w);
    for dx in 0..dst_w {
        let fx_raw = (dx as f64 + 0.5) * scale_x - 0.5;
        let x0_i = fx_raw.floor() as isize;
        let wx = (fx_raw - x0_i as f64).clamp(0.0, 1.0) as f32;
        let x0 = x0_i.clamp(0, max_x) as usize * 3;
        let x1 = (x0_i + 1).clamp(0, max_x) as usize * 3;
        x_lut.push((x0, x1, 1.0 - wx, wx));
    }

    let row_stride = src_w * 3;
    for dy in 0..dst_h {
        let fy_raw = (dy as f64 + 0.5) * scale_y - 0.5;
        let y0_i = fy_raw.floor() as isize;
        let wy = (fy_raw - y0_i as f64).clamp(0.0, 1.0) as f32;
        let y0 = y0_i.clamp(0, max_y) as usize;
        let y1 = (y0_i + 1).clamp(0, max_y) as usize;
        let row0 = &src[y0 * row_stride..(y0 + 1) * row_stride];
        let row1 = &src[y1 * row_stride..(y1 + 1) * row_stride];
        let out_row = &mut dst[dy * dst_w * 3..(dy + 1) * dst_w * 3];
        let wy0 = 1.0 - wy;
        let wy1 = wy;

        for (dx, &(x0, x1, wx0, wx1)) in x_lut.iter().enumerate() {
            let out_i = dx * 3;
            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            for c in 0..3 {
                let v = row0[x0 + c] as f32 * w00
                    + row0[x1 + c] as f32 * w10
                    + row1[x0 + c] as f32 * w01
                    + row1[x1 + c] as f32 * w11;
                out_row[out_i + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(dst)
}

fn crop_rgb_inclusive(
    src: &[u8],
    src_w: usize,
    _src_h: usize,
    ix1: usize,
    iy1: usize,
    ix2: usize,
    iy2: usize,
) -> (Vec<u8>, usize, usize) {
    let cw = ix2 - ix1 + 1;
    let ch = iy2 - iy1 + 1;
    let mut out = vec![0u8; cw * ch * 3];
    for row in 0..ch {
        let src_off = ((iy1 + row) * src_w + ix1) * 3;
        let dst_off = row * cw * 3;
        out[dst_off..dst_off + cw * 3].copy_from_slice(&src[src_off..src_off + cw * 3]);
    }
    (out, cw, ch)
}

/// Exact port of `Silent-Face-Anti-Spoofing` `CropImage.crop()`.
pub fn silent_face_crop_rgb(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    bbox_xywh: [f32; 4],
    scale: f32,
    out_w: usize,
    out_h: usize,
) -> Result<Vec<u8>, InferenceError> {
    validate_rgb_buffer(src, src_w, src_h)?;
    if out_w == 0 || out_h == 0 {
        return Err(InferenceError::InvalidInput(format!(
            "output crop dimensions must be positive, got {out_w}x{out_h}"
        )));
    }
    let x = bbox_xywh[0] as f64;
    let y = bbox_xywh[1] as f64;
    let box_w = (bbox_xywh[2] as f64).max(1.0);
    let box_h = (bbox_xywh[3] as f64).max(1.0);

    let eff_scale = ((src_h - 1) as f64 / box_h)
        .min((src_w - 1) as f64 / box_w)
        .min(scale as f64);
    let new_w = box_w * eff_scale;
    let new_h = box_h * eff_scale;
    let cx = box_w / 2.0 + x;
    let cy = box_h / 2.0 + y;

    let mut x1 = cx - new_w / 2.0;
    let mut y1 = cy - new_h / 2.0;
    let mut x2 = cx + new_w / 2.0;
    let mut y2 = cy + new_h / 2.0;

    if x1 < 0.0 {
        x2 -= x1;
        x1 = 0.0;
    }
    if y1 < 0.0 {
        y2 -= y1;
        y1 = 0.0;
    }
    if x2 > (src_w - 1) as f64 {
        x1 -= x2 - (src_w - 1) as f64;
        x2 = (src_w - 1) as f64;
    }
    if y2 > (src_h - 1) as f64 {
        y1 -= y2 - (src_h - 1) as f64;
        y2 = (src_h - 1) as f64;
    }

    let ix1 = (x1 as isize).max(0).min((src_w - 1) as isize) as usize;
    let iy1 = (y1 as isize).max(0).min((src_h - 1) as isize) as usize;
    let ix2 = (x2 as isize).max(0).min((src_w - 1) as isize) as usize;
    let iy2 = (y2 as isize).max(0).min((src_h - 1) as isize) as usize;

    if ix2 < ix1 || iy2 < iy1 {
        return resize_rgb_bilinear(src, src_w, src_h, out_w, out_h);
    }

    let (patch, cw, ch) = crop_rgb_inclusive(src, src_w, src_h, ix1, iy1, ix2, iy2);
    resize_rgb_bilinear(&patch, cw, ch, out_w, out_h)
}

/// Fused single-pass crop + bilinear resize + channel-order/normalization directly into
/// a contiguous `[1, 3, out_h, out_w]` NCHW `Array4<f32>` tensor. Eliminates intermediate
/// crop and resized RGB heap allocations while matching `silent_face_crop_rgb` rounding.
#[allow(clippy::too_many_arguments)]
fn silent_face_crop_nchw(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    bbox_xywh: [f32; 4],
    scale: f32,
    out_w: usize,
    out_h: usize,
    channel_order: ChannelOrder,
    norm: PadNorm,
) -> Result<Array4<f32>, InferenceError> {
    validate_rgb_buffer(src, src_w, src_h)?;
    if out_w == 0 || out_h == 0 {
        return Err(InferenceError::InvalidInput(format!(
            "output crop dimensions must be positive, got {out_w}x{out_h}"
        )));
    }
    let x = bbox_xywh[0] as f64;
    let y = bbox_xywh[1] as f64;
    let box_w = (bbox_xywh[2] as f64).max(1.0);
    let box_h = (bbox_xywh[3] as f64).max(1.0);

    let eff_scale = ((src_h - 1) as f64 / box_h)
        .min((src_w - 1) as f64 / box_w)
        .min(scale as f64);
    let new_w = box_w * eff_scale;
    let new_h = box_h * eff_scale;
    let cx = box_w / 2.0 + x;
    let cy = box_h / 2.0 + y;

    let mut x1 = cx - new_w / 2.0;
    let mut y1 = cy - new_h / 2.0;
    let mut x2 = cx + new_w / 2.0;
    let mut y2 = cy + new_h / 2.0;

    if x1 < 0.0 {
        x2 -= x1;
        x1 = 0.0;
    }
    if y1 < 0.0 {
        y2 -= y1;
        y1 = 0.0;
    }
    if x2 > (src_w - 1) as f64 {
        x1 -= x2 - (src_w - 1) as f64;
        x2 = (src_w - 1) as f64;
    }
    if y2 > (src_h - 1) as f64 {
        y1 -= y2 - (src_h - 1) as f64;
        y2 = (src_h - 1) as f64;
    }

    let ix1_raw = (x1 as isize).max(0).min((src_w - 1) as isize) as usize;
    let iy1_raw = (y1 as isize).max(0).min((src_h - 1) as isize) as usize;
    let ix2_raw = (x2 as isize).max(0).min((src_w - 1) as isize) as usize;
    let iy2_raw = (y2 as isize).max(0).min((src_h - 1) as isize) as usize;

    let (ix1, iy1, cw, ch) = if ix2_raw < ix1_raw || iy2_raw < iy1_raw {
        (0usize, 0usize, src_w, src_h)
    } else {
        (ix1_raw, iy1_raw, ix2_raw - ix1_raw + 1, iy2_raw - iy1_raw + 1)
    };

    let scale_x = cw as f64 / out_w as f64;
    let scale_y = ch as f64 / out_h as f64;
    let max_x = (cw - 1) as isize;
    let max_y = (ch - 1) as isize;

    let mut x_lut: Vec<(usize, usize, f32, f32)> = Vec::with_capacity(out_w);
    for dx in 0..out_w {
        let fx_raw = (dx as f64 + 0.5) * scale_x - 0.5;
        let x0_i = fx_raw.floor() as isize;
        let wx = (fx_raw - x0_i as f64).clamp(0.0, 1.0) as f32;
        let x0 = (ix1 + x0_i.clamp(0, max_x) as usize) * 3;
        let x1 = (ix1 + (x0_i + 1).clamp(0, max_x) as usize) * 3;
        x_lut.push((x0, x1, 1.0 - wx, wx));
    }

    let (mean, std) = match norm {
        PadNorm::Raw0255 | PadNorm::Raw0_255 => ([0.0f32; 3], [1.0f32; 3]),
        PadNorm::Imagenet => ([0.485f32, 0.456, 0.406], [0.229f32, 0.224, 0.225]),
        PadNorm::Half => ([0.5f32, 0.5, 0.5], [0.5f32, 0.5, 0.5]),
    };
    let is_raw = norm.is_raw_0_255();
    let is_bgr = matches!(channel_order, ChannelOrder::BGR);
    let inv_255_std = [
        1.0 / (255.0 * std[0]),
        1.0 / (255.0 * std[1]),
        1.0 / (255.0 * std[2]),
    ];
    let bias = [-mean[0] / std[0], -mean[1] / std[1], -mean[2] / std[2]];

    let plane_len = out_h * out_w;
    let mut buf = vec![0.0f32; 3 * plane_len];
    let (p0, rest) = buf.split_at_mut(plane_len);
    let (p1, p2) = rest.split_at_mut(plane_len);

    let row_stride = src_w * 3;
    for dy in 0..out_h {
        let fy_raw = (dy as f64 + 0.5) * scale_y - 0.5;
        let y0_i = fy_raw.floor() as isize;
        let wy = (fy_raw - y0_i as f64).clamp(0.0, 1.0) as f32;
        let y0 = iy1 + y0_i.clamp(0, max_y) as usize;
        let y1 = iy1 + (y0_i + 1).clamp(0, max_y) as usize;
        let row0 = &src[y0 * row_stride..(y0 + 1) * row_stride];
        let row1 = &src[y1 * row_stride..(y1 + 1) * row_stride];
        let wy0 = 1.0 - wy;
        let wy1 = wy;
        let row_dst = dy * out_w;

        for (dx, &(x0, x1, wx0, wx1)) in x_lut.iter().enumerate() {
            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let r = (row0[x0] as f32 * w00
                + row0[x1] as f32 * w10
                + row1[x0] as f32 * w01
                + row1[x1] as f32 * w11)
                .round()
                .clamp(0.0, 255.0);
            let g = (row0[x0 + 1] as f32 * w00
                + row0[x1 + 1] as f32 * w10
                + row1[x0 + 1] as f32 * w01
                + row1[x1 + 1] as f32 * w11)
                .round()
                .clamp(0.0, 255.0);
            let b = (row0[x0 + 2] as f32 * w00
                + row0[x1 + 2] as f32 * w10
                + row1[x0 + 2] as f32 * w01
                + row1[x1 + 2] as f32 * w11)
                .round()
                .clamp(0.0, 255.0);

            let (c0, c1, c2) = if is_bgr { (b, g, r) } else { (r, g, b) };
            let out_idx = row_dst + dx;
            if is_raw {
                p0[out_idx] = c0;
                p1[out_idx] = c1;
                p2[out_idx] = c2;
            } else {
                p0[out_idx] = c0 * inv_255_std[0] + bias[0];
                p1[out_idx] = c1 * inv_255_std[1] + bias[1];
                p2[out_idx] = c2 * inv_255_std[2] + bias[2];
            }
        }
    }

    Array4::from_shape_vec((1, 3, out_h, out_w), buf)
        .map_err(|e| InferenceError::InvalidInput(format!("nchw shape error: {e}")))
}

/// Solves 2D similarity transform mapping `src` -> `dst`, returning 2x3 matrix `[[a, c, tx], [b, d, ty]]`.
pub fn solve_similarity_transform(src: &[[f32; 2]; 5], dst: &[[f32; 2]; 5]) -> Option<[[f64; 3]; 2]> {
    let n = 5.0f64;
    let (mut sx, mut sy, mut dx, mut dy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for i in 0..5 {
        sx += src[i][0] as f64;
        sy += src[i][1] as f64;
        dx += dst[i][0] as f64;
        dy += dst[i][1] as f64;
    }
    let src_mx = sx / n;
    let src_my = sy / n;
    let dst_mx = dx / n;
    let dst_my = dy / n;

    let (mut num_r, mut num_i, mut den) = (0.0f64, 0.0f64, 0.0f64);
    for i in 0..5 {
        let px = src[i][0] as f64 - src_mx;
        let py = src[i][1] as f64 - src_my;
        let qx = dst[i][0] as f64 - dst_mx;
        let qy = dst[i][1] as f64 - dst_my;
        num_r += qx * px + qy * py;
        num_i += qy * px - qx * py;
        den += px * px + py * py;
    }
    if den <= 1e-12 {
        return None;
    }
    let sc = num_r / den;
    let ss = num_i / den;
    let a = sc;
    let b = ss;
    let c = -ss;
    let d = sc;
    let tx = dst_mx - (a * src_mx + c * src_my);
    let ty = dst_my - (b * src_mx + d * src_my);
    Some([[a, c, tx], [b, d, ty]])
}

/// Bilinear affine warp into 112x112 RGB crop (`borderValue = 0`), matching `cv2.warpAffine`.
pub fn align_face_112_rgb(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    kps5: &[[f32; 2]; 5],
) -> Option<Vec<u8>> {
    if validate_rgb_buffer(src, src_w, src_h).is_err() {
        return None;
    }
    let m = solve_similarity_transform(kps5, &ARCFACE_TEMPLATE)?;
    // Invert 2x2 affine part [[a, c], [b, d]].
    let a = m[0][0];
    let c = m[0][1];
    let tx = m[0][2];
    let b = m[1][0];
    let d = m[1][1];
    let ty = m[1][2];
    let det = a * d - b * c;
    if det.abs() <= 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let ia = d * inv_det;
    let ic = -c * inv_det;
    let ib = -b * inv_det;
    let id = a * inv_det;

    let mut out = vec![0u8; 112 * 112 * 3];
    for dy in 0..112usize {
        let y_t = dy as f64 - ty;
        for dx in 0..112usize {
            let x_t = dx as f64 - tx;
            let sx = ia * x_t + ic * y_t;
            let sy = ib * x_t + id * y_t;

            if sx < -0.5 || sy < -0.5 || sx > (src_w as f64 - 0.5) || sy > (src_h as f64 - 0.5) {
                continue;
            }
            let x0 = sx.floor() as isize;
            let y0 = sy.floor() as isize;
            let wx = (sx - x0 as f64) as f32;
            let wy = (sy - y0 as f64) as f32;

            let sample = |ix: isize, iy: isize| -> [f32; 3] {
                if ix < 0 || iy < 0 || ix >= src_w as isize || iy >= src_h as isize {
                    [0.0, 0.0, 0.0]
                } else {
                    let idx = (iy as usize * src_w + ix as usize) * 3;
                    [src[idx] as f32, src[idx + 1] as f32, src[idx + 2] as f32]
                }
            };

            let p00 = sample(x0, y0);
            let p10 = sample(x0 + 1, y0);
            let p01 = sample(x0, y0 + 1);
            let p11 = sample(x0 + 1, y0 + 1);

            let w00 = (1.0 - wx) * (1.0 - wy);
            let w10 = wx * (1.0 - wy);
            let w01 = (1.0 - wx) * wy;
            let w11 = wx * wy;

            let dst_idx = (dy * 112 + dx) * 3;
            for ch in 0..3 {
                let v = p00[ch] * w00 + p10[ch] * w10 + p01[ch] * w01 + p11[ch] * w11;
                out[dst_idx + ch] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(out)
}

fn pad_replicated_border(
    src: &[u8],
    w: usize,
    h: usize,
    pad: usize,
) -> Result<(Vec<u8>, usize, usize), InferenceError> {
    validate_rgb_buffer(src, w, h)?;
    let two_pad = pad
        .checked_mul(2)
        .ok_or_else(|| InferenceError::InvalidInput("padding overflow".to_string()))?;
    let nw = w
        .checked_add(two_pad)
        .ok_or_else(|| InferenceError::InvalidInput("padded width overflow".to_string()))?;
    let nh = h
        .checked_add(two_pad)
        .ok_or_else(|| InferenceError::InvalidInput("padded height overflow".to_string()))?;
    let out_bytes = nw
        .checked_mul(nh)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| InferenceError::InvalidInput("padded buffer size overflow".to_string()))?;
    let mut out = vec![0u8; out_bytes];
    for ny in 0..nh {
        let sy = ny.saturating_sub(pad).min(h - 1);
        for nx in 0..nw {
            let sx = nx.saturating_sub(pad).min(w - 1);
            let si = (sy * w + sx) * 3;
            let di = (ny * nw + nx) * 3;
            out[di..di + 3].copy_from_slice(&src[si..si + 3]);
        }
    }
    Ok((out, nw, nh))
}

struct PadRunner {
    spec: ResolvedPadModel,
    session: Mutex<Session>,
}

pub struct InferenceEngine {
    detector: Mutex<Session>,
    detector_input_size: [u32; 2],
    det_thresh: f32,
    nms_thresh: f32,
    recognizer: Mutex<Session>,
    rec_channel_order: ChannelOrder,
    rec_norm: RecNorm,
    pad_runners: Vec<PadRunner>,
    pad_score_space: PadScoreSpace,
    pad_threshold: f32,
    pad_ir_threshold: Option<f32>,
    attention_runner: Option<AttentionRunner>,
}

impl InferenceEngine {
    pub fn pad_threshold(&self) -> f32 {
        self.pad_threshold
    }

    pub fn pad_threshold_for_modality(&self, modality: FrameModality) -> f32 {
        match modality {
            FrameModality::IrGray8 | FrameModality::IrGray16 => {
                self.pad_ir_threshold.unwrap_or(self.pad_threshold)
            }
            FrameModality::Rgb => self.pad_threshold,
        }
    }

    pub fn has_ir_pad_models(&self) -> bool {
        self.pad_runners
            .iter()
            .any(|r| matches!(r.spec.modality, PadModality::Ir | PadModality::Any))
    }

    pub fn pad_model_count_for_modality(&self, modality: FrameModality) -> usize {
        self.pad_runners
            .iter()
            .filter(|r| {
                matches!(
                    (r.spec.modality, modality),
                    (PadModality::Any, _)
                        | (PadModality::Rgb, FrameModality::Rgb)
                        | (PadModality::Ir, FrameModality::IrGray8 | FrameModality::IrGray16)
                )
            })
            .count()
    }

    pub fn has_attention_model(&self) -> bool {
        self.attention_runner.is_some()
    }

    pub fn from_config(config: &FaceConfig) -> Result<Self, InferenceError> {
        // Verify SHA-256 of every model BEFORE loading into ONNX Runtime.
        verify_model_sha256(
            &config.recognition.detector_path,
            &config.recognition.detector_sha256,
        )?;
        verify_model_sha256(
            &config.recognition.model_path,
            &config.recognition.model_sha256,
        )?;

        let resolved_pads: Vec<ResolvedPadModel> = config
            .pad
            .models
            .iter()
            .map(|m| m.resolve(&config.paths.models_dir))
            .collect();
        for pad in &resolved_pads {
            verify_model_sha256(&pad.path, &pad.sha256)?;
        }

        let load_attention = config.attention.model_path.is_some()
            || !config.attention.model_sha256.trim().is_empty()
            || config.recognition.require_attention;
        let att_path = if load_attention {
            let p = config.attention.resolved_model_path(&config.paths.models_dir);
            verify_model_sha256(&p, &config.attention.model_sha256)?;
            Some(p)
        } else {
            None
        };

        let env = get_or_init_ort_env(&config.security)?;
        let detector = build_session(
            &env,
            &config.recognition.detector_path,
            config.security.detector_intra_threads,
            &config.security,
            None,
        )?;
        let recognizer = build_session(
            &env,
            &config.recognition.model_path,
            config.security.recognizer_intra_threads,
            &config.security,
            None,
        )?;

        let mut pad_runners = Vec::with_capacity(resolved_pads.len());
        for pad in resolved_pads {
            let pad_threads = pad
                .intra_threads
                .unwrap_or(config.security.pad_intra_threads);
            let sess = build_session(
                &env,
                &pad.path,
                pad_threads,
                &config.security,
                None,
            )?;
            pad_runners.push(PadRunner {
                spec: pad,
                session: Mutex::new(sess),
            });
        }

        let attention_runner = if let Some(path) = att_path {
            let att_threads = config.security.attention_intra_threads.clamp(1, 2);
            let sess = build_session(&env, &path, att_threads, &config.security, Some(false))?;
            Some(AttentionRunner::new(sess, config.attention.clone()))
        } else {
            None
        };

        let engine = Self {
            detector: Mutex::new(detector),
            detector_input_size: config.recognition.detector_input_size,
            det_thresh: config.recognition.det_thresh,
            nms_thresh: 0.4,
            recognizer: Mutex::new(recognizer),
            rec_channel_order: config.recognition.channel_order,
            rec_norm: config.recognition.norm,
            pad_runners,
            pad_score_space: config.pad.score_space,
            pad_threshold: config.pad.threshold,
            pad_ir_threshold: config.pad.ir_threshold,
            attention_runner,
        };
        engine.warmup()?;
        Ok(engine)
    }

    pub fn warmup(&self) -> Result<(), InferenceError> {
        let [dw, dh] = self.detector_input_size;
        let det_dummy = Array4::<f32>::zeros((1, 3, dh as usize, dw as usize));
        {
            let mut det = self.detector.lock().expect("detector mutex poisoned");
            let _ = det.run(ort::inputs![TensorRef::from_array_view(&det_dummy)?])?;
        }
        let rec_dummy = Array4::<f32>::zeros((1, 3, 112, 112));
        {
            let mut rec = self.recognizer.lock().expect("recognizer mutex poisoned");
            let _ = rec.run(ort::inputs![TensorRef::from_array_view(&rec_dummy)?])?;
        }
        for pad in &self.pad_runners {
            let [pw, ph] = pad.spec.input_size;
            let pad_dummy = Array4::<f32>::zeros((1, 3, ph as usize, pw as usize));
            let mut sess = pad.session.lock().expect("pad mutex poisoned");
            let _ = sess.run(ort::inputs![TensorRef::from_array_view(&pad_dummy)?])?;
        }
        if let Some(ref att) = self.attention_runner {
            att.warmup()?;
        }
        Ok(())
    }

    fn detect_single_image(
        &self,
        rgb: &[u8],
        img_w: usize,
        img_h: usize,
    ) -> Result<Option<DetectedFace>, InferenceError> {
        validate_rgb_buffer(rgb, img_w, img_h)?;
        let det_w = self.detector_input_size[0] as usize;
        let det_h = self.detector_input_size[1] as usize;

        let im_ratio = img_h as f64 / img_w as f64;
        let model_ratio = det_h as f64 / det_w as f64;
        let (new_w, new_h) = if im_ratio > model_ratio {
            let nh = det_h;
            let nw = (nh as f64 / im_ratio) as usize;
            (nw.max(1), nh)
        } else {
            let nw = det_w;
            let nh = (nw as f64 * im_ratio) as usize;
            (nw, nh.max(1))
        };
        let det_scale = new_h as f32 / img_h as f32;
        let mean = 127.5f32;
        let inv_std = 1.0f32 / 128.0f32;
        // Zero-padded bottom/right regions still get normalized like `det_img = zeros` in `scrfd.py`:
        // `(0 - 127.5) / 128.0`.
        let zero_norm = -mean * inv_std;
        let plane_len = det_h * det_w;
        let mut buf = vec![zero_norm; 3 * plane_len];
        {
            let (p0, rest) = buf.split_at_mut(plane_len);
            let (p1, p2) = rest.split_at_mut(plane_len);
            let scale_x = img_w as f64 / new_w as f64;
            let scale_y = img_h as f64 / new_h as f64;
            let max_x = (img_w - 1) as isize;
            let max_y = (img_h - 1) as isize;
            let mut x_lut: Vec<(usize, usize, f32, f32)> = Vec::with_capacity(new_w);
            for dx in 0..new_w {
                let fx_raw = (dx as f64 + 0.5) * scale_x - 0.5;
                let x0_i = fx_raw.floor() as isize;
                let wx = (fx_raw - x0_i as f64).clamp(0.0, 1.0) as f32;
                let x0 = x0_i.clamp(0, max_x) as usize * 3;
                let x1 = (x0_i + 1).clamp(0, max_x) as usize * 3;
                x_lut.push((x0, x1, 1.0 - wx, wx));
            }
            let row_stride = img_w * 3;
            for dy in 0..new_h {
                let fy_raw = (dy as f64 + 0.5) * scale_y - 0.5;
                let y0_i = fy_raw.floor() as isize;
                let wy = (fy_raw - y0_i as f64).clamp(0.0, 1.0) as f32;
                let y0 = y0_i.clamp(0, max_y) as usize;
                let y1 = (y0_i + 1).clamp(0, max_y) as usize;
                let row0 = &rgb[y0 * row_stride..(y0 + 1) * row_stride];
                let row1 = &rgb[y1 * row_stride..(y1 + 1) * row_stride];
                let wy0 = 1.0 - wy;
                let wy1 = wy;
                let row_dst = dy * det_w;
                for (dx, &(x0, x1, wx0, wx1)) in x_lut.iter().enumerate() {
                    let w00 = wx0 * wy0;
                    let w10 = wx1 * wy0;
                    let w01 = wx0 * wy1;
                    let w11 = wx1 * wy1;
                    let r = (row0[x0] as f32 * w00
                        + row0[x1] as f32 * w10
                        + row1[x0] as f32 * w01
                        + row1[x1] as f32 * w11)
                        .round()
                        .clamp(0.0, 255.0);
                    let g = (row0[x0 + 1] as f32 * w00
                        + row0[x1 + 1] as f32 * w10
                        + row1[x0 + 1] as f32 * w01
                        + row1[x1 + 1] as f32 * w11)
                        .round()
                        .clamp(0.0, 255.0);
                    let b = (row0[x0 + 2] as f32 * w00
                        + row0[x1 + 2] as f32 * w10
                        + row1[x0 + 2] as f32 * w01
                        + row1[x1 + 2] as f32 * w11)
                        .round()
                        .clamp(0.0, 255.0);
                    let out_idx = row_dst + dx;
                    p0[out_idx] = (r - mean) * inv_std;
                    p1[out_idx] = (g - mean) * inv_std;
                    p2[out_idx] = (b - mean) * inv_std;
                }
            }
        }
        let blob = Array4::from_shape_vec((1, 3, det_h, det_w), buf)
            .map_err(|e| InferenceError::InvalidInput(format!("scrfd nchw shape error: {e}")))?;

        let mut det = self.detector.lock().expect("detector mutex poisoned");
        let outputs = det.run(ort::inputs![TensorRef::from_array_view(&blob)?])?;

        let out_count = outputs.len();
        let (fmc, strides, num_anchors, use_kps) = match out_count {
            6 => (3usize, [8usize, 16, 32, 0, 0], 2usize, false),
            9 => (3usize, [8usize, 16, 32, 0, 0], 2usize, true),
            10 => (5usize, [8usize, 16, 32, 64, 128], 1usize, false),
            15 => (5usize, [8usize, 16, 32, 64, 128], 1usize, true),
            _ => {
                return Err(InferenceError::InvalidOutput(format!(
                    "unexpected SCRFD output count {out_count}"
                )));
            }
        };

        struct Cand {
            x1: f32,
            y1: f32,
            x2: f32,
            y2: f32,
            score: f32,
            kps: [[f32; 2]; 5],
        }

        let mut cands: Vec<Cand> = Vec::new();
        for idx in 0..fmc {
            let stride = strides[idx];
            let (_, score_data) = outputs[idx].try_extract_tensor::<f32>()?;
            let (_, bbox_data) = outputs[idx + fmc].try_extract_tensor::<f32>()?;
            let kps_data = if use_kps {
                Some(outputs[idx + fmc * 2].try_extract_tensor::<f32>()?.1)
            } else {
                None
            };

            let fh = det_h / stride;
            let fw = det_w / stride;
            let n_pos = fh * fw * num_anchors;
            let req_bbox = n_pos.saturating_mul(4);
            let req_kps = n_pos.saturating_mul(10);
            if score_data.len() < n_pos
                || bbox_data.len() < req_bbox
                || kps_data.is_some_and(|kd| kd.len() < req_kps)
            {
                continue;
            }

            let stride_f = stride as f32;
            for gy in 0..fh {
                let cy = gy as f32 * stride_f;
                for gx in 0..fw {
                    let cx = gx as f32 * stride_f;
                    for a in 0..num_anchors {
                        let p_idx = (gy * fw + gx) * num_anchors + a;
                        let sc = score_data[p_idx];
                        if sc < self.det_thresh {
                            continue;
                        }
                        let b_off = p_idx * 4;
                        let x1 = (cx - bbox_data[b_off] * stride_f) / det_scale;
                        let y1 = (cy - bbox_data[b_off + 1] * stride_f) / det_scale;
                        let x2 = (cx + bbox_data[b_off + 2] * stride_f) / det_scale;
                        let y2 = (cy + bbox_data[b_off + 3] * stride_f) / det_scale;

                        let mut kps = [[0.0f32; 2]; 5];
                        if let Some(kd) = kps_data {
                            let k_off = p_idx * 10;
                            for k in 0..5 {
                                kps[k][0] = (cx + kd[k_off + k * 2] * stride_f) / det_scale;
                                kps[k][1] = (cy + kd[k_off + k * 2 + 1] * stride_f) / det_scale;
                            }
                        }
                        cands.push(Cand {
                            x1,
                            y1,
                            x2,
                            y2,
                            score: sc,
                            kps,
                        });
                    }
                }
            }
        }

        if cands.is_empty() {
            return Ok(None);
        }

        // Stable descending sort by score + greedy NMS matching `scrfd.py`.
        cands.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut suppressed = vec![false; cands.len()];
        let mut kept: Vec<&Cand> = Vec::new();
        for i in 0..cands.len() {
            if suppressed[i] {
                continue;
            }
            let a = &cands[i];
            kept.push(a);
            let area_i = (a.x2 - a.x1 + 1.0) * (a.y2 - a.y1 + 1.0);
            for j in (i + 1)..cands.len() {
                if suppressed[j] {
                    continue;
                }
                let b = &cands[j];
                let xx1 = a.x1.max(b.x1);
                let yy1 = a.y1.max(b.y1);
                let xx2 = a.x2.min(b.x2);
                let yy2 = a.y2.min(b.y2);
                let w = (xx2 - xx1 + 1.0).max(0.0);
                let h = (yy2 - yy1 + 1.0).max(0.0);
                let inter = w * h;
                let area_j = (b.x2 - b.x1 + 1.0) * (b.y2 - b.y1 + 1.0);
                let ovr = inter / (area_i + area_j - inter).max(1e-6);
                if ovr > self.nms_thresh {
                    suppressed[j] = true;
                }
            }
        }

        // Primary face selection (`metric = "default"`): largest area - 2 * center_dist^2.
        let center_x = (img_w / 2) as f32;
        let center_y = (img_h / 2) as f32;
        let best = kept.into_iter().max_by(|a, b| {
            let metric_val = |c: &Cand| -> f32 {
                let area = (c.x2 - c.x1) * (c.y2 - c.y1);
                let dx = (c.x1 + c.x2) * 0.5 - center_x;
                let dy = (c.y1 + c.y2) * 0.5 - center_y;
                area - (dx * dx + dy * dy) * 2.0
            };
            metric_val(a)
                .partial_cmp(&metric_val(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        Ok(best.map(|c| DetectedFace {
            bbox_xyxy: [c.x1, c.y1, c.x2, c.y2],
            score: c.score,
            kps5: c.kps,
        }))
    }

    pub fn detect_primary(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
    ) -> Result<Option<DetectedFace>, InferenceError> {
        let w = img_w as usize;
        let h = img_h as usize;
        if let Some(det) = self.detect_single_image(rgb, w, h)? {
            return Ok(Some(det));
        }
        // Tight-crop fallback: 45% replicated border retry matching `common_vision.py`.
        let pad = ((0.45 * (w.max(h) as f64)) as usize).max(1);
        let (padded, pw, ph) = pad_replicated_border(rgb, w, h, pad)?;
        if let Some(mut det) = self.detect_single_image(&padded, pw, ph)? {
            let pf = pad as f32;
            det.bbox_xyxy[0] -= pf;
            det.bbox_xyxy[1] -= pf;
            det.bbox_xyxy[2] -= pf;
            det.bbox_xyxy[3] -= pf;
            for kp in &mut det.kps5 {
                kp[0] -= pf;
                kp[1] -= pf;
            }
            return Ok(Some(det));
        }
        Ok(None)
    }

    pub fn run_recognizer(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
        kps5: &[[f32; 2]; 5],
    ) -> Result<([f32; 512], f64), InferenceError> {
        let t0 = std::time::Instant::now();
        let aligned = align_face_112_rgb(rgb, img_w as usize, img_h as usize, kps5)
            .ok_or(InferenceError::AlignmentFailed)?;

        let mut blob = Array4::<f32>::zeros((1, 3, 112, 112));
        for y in 0..112usize {
            for x in 0..112usize {
                let idx = (y * 112 + x) * 3;
                let (c0, c1, c2) = match self.rec_channel_order {
                    ChannelOrder::RGB => (aligned[idx], aligned[idx + 1], aligned[idx + 2]),
                    ChannelOrder::BGR => (aligned[idx + 2], aligned[idx + 1], aligned[idx]),
                };
                let norm_val = |v: u8| -> f32 {
                    match self.rec_norm {
                        RecNorm::Arcface => (v as f32 - 127.5) / 127.5,
                        RecNorm::Adaface => (v as f32 / 255.0 - 0.5) / 0.5,
                    }
                };
                blob[[0, 0, y, x]] = norm_val(c0);
                blob[[0, 1, y, x]] = norm_val(c1);
                blob[[0, 2, y, x]] = norm_val(c2);
            }
        }

        let mut sess = self.recognizer.lock().expect("recognizer mutex poisoned");
        let outputs = sess.run(ort::inputs![TensorRef::from_array_view(&blob)?])?;
        let (_, emb_slice) = outputs[0].try_extract_tensor::<f32>()?;
        let emb = l2_normalize_512(emb_slice)?;
        Ok((emb, t0.elapsed().as_secs_f64() * 1000.0))
    }

    fn build_pad_blob(
        runner: &PadRunner,
        rgb: &[u8],
        w: usize,
        h: usize,
        bbox_xywh: [f32; 4],
    ) -> Result<Array4<f32>, InferenceError> {
        let [pw, ph] = runner.spec.input_size;
        silent_face_crop_nchw(
            rgb,
            w,
            h,
            bbox_xywh,
            runner.spec.scale,
            pw as usize,
            ph as usize,
            runner.spec.channel_order,
            runner.spec.norm,
        )
    }

    fn run_single_pad_with_blob(
        &self,
        runner: &PadRunner,
        blob: &Array4<f32>,
    ) -> Result<f32, InferenceError> {
        let mut sess = runner.session.lock().expect("pad mutex poisoned");
        let outputs = sess.run(ort::inputs![TensorRef::from_array_view(blob)?])?;
        let (_, logits) = outputs[0].try_extract_tensor::<f32>()?;
        let probs = softmax_slice(logits);
        probs
            .get(runner.spec.live_index)
            .copied()
            .ok_or_else(|| {
                InferenceError::InvalidOutput(format!(
                    "PAD model {} live_index {} out of bounds (len={})",
                    runner.spec.name,
                    runner.spec.live_index,
                    probs.len()
                ))
            })
    }

    fn run_single_pad(
        &self,
        runner: &PadRunner,
        rgb: &[u8],
        w: usize,
        h: usize,
        bbox_xywh: [f32; 4],
    ) -> Result<f32, InferenceError> {
        let blob = Self::build_pad_blob(runner, rgb, w, h, bbox_xywh)?;
        self.run_single_pad_with_blob(runner, &blob)
    }

    fn same_pad_crop_spec(a: &ResolvedPadModel, b: &ResolvedPadModel) -> bool {
        a.scale.to_bits() == b.scale.to_bits()
            && a.input_size == b.input_size
            && a.channel_order == b.channel_order
            && a.norm == b.norm
    }

    fn run_fast_pads(
        &self,
        fast: &[(usize, &PadRunner)],
        rgb: &[u8],
        w: usize,
        h: usize,
        bbox_xywh: [f32; 4],
    ) -> Result<Vec<(usize, f32)>, InferenceError> {
        let mut out = Vec::with_capacity(fast.len());
        for &(idx, runner) in fast {
            let p = self.run_single_pad(runner, rgb, w, h, bbox_xywh)?;
            out.push((idx, p));
        }
        Ok(out)
    }

    fn run_parallel_heavy_pads(
        &self,
        runners: &[(usize, &PadRunner)],
        rgb: &[u8],
        w: usize,
        h: usize,
        bbox_xywh: [f32; 4],
    ) -> Result<Vec<(usize, f32)>, InferenceError> {
        match runners {
            [] => Ok(Vec::new()),
            [(idx, runner)] => {
                let p = self.run_single_pad(runner, rgb, w, h, bbox_xywh)?;
                Ok(vec![(*idx, p)])
            }
            [(idx_a, runner_a), (idx_b, runner_b)] => {
                if Self::same_pad_crop_spec(&runner_a.spec, &runner_b.spec) {
                    let shared = Self::build_pad_blob(runner_a, rgb, w, h, bbox_xywh)?;
                    let (ra, rb) = rayon::join(
                        || self.run_single_pad_with_blob(runner_a, &shared),
                        || self.run_single_pad_with_blob(runner_b, &shared),
                    );
                    Ok(vec![(*idx_a, ra?), (*idx_b, rb?)])
                } else {
                    let (ra, rb) = rayon::join(
                        || self.run_single_pad(runner_a, rgb, w, h, bbox_xywh),
                        || self.run_single_pad(runner_b, rgb, w, h, bbox_xywh),
                    );
                    Ok(vec![(*idx_a, ra?), (*idx_b, rb?)])
                }
            }
            _ => {
                let mid = runners.len() / 2;
                let (left, right) = runners.split_at(mid);
                let (rl, rr) = rayon::join(
                    || self.run_parallel_heavy_pads(left, rgb, w, h, bbox_xywh),
                    || self.run_parallel_heavy_pads(right, rgb, w, h, bbox_xywh),
                );
                let mut out = rl?;
                out.extend(rr?);
                Ok(out)
            }
        }
    }

    pub fn run_pad(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
        bbox_xywh: [f32; 4],
    ) -> Result<(f32, Vec<(String, f32)>, f64), InferenceError> {
        self.run_pad_internal(
            rgb,
            img_w,
            img_h,
            bbox_xywh,
            FrameModality::Rgb,
            None,
            None,
            false,
            false,
        )
    }

    pub fn run_pad_for_modality(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
        bbox_xywh: [f32; 4],
        frame_modality: FrameModality,
    ) -> Result<(f32, Vec<(String, f32)>, f64), InferenceError> {
        self.run_pad_internal(
            rgb,
            img_w,
            img_h,
            bbox_xywh,
            frame_modality,
            None,
            None,
            false,
            false,
        )
    }

    /// Runs the PAD ensemble. When `carry_pad_score` is `Some(prev_score)` (only used on
    /// Frame 2 after Frame 1 already passed the full ensemble with strong margin), runs the
    /// fast wide-context MiniFASNet models first; if every fast model confirms strongly live
    /// (`>= 0.85`), skips the redundant heavy ViT/MobileViT pass and returns `prev_score`
    /// (clamped conservatively). Otherwise falls back seamlessly to running the heavy models.
    pub fn run_pad_with_fast_confirm(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
        bbox_xywh: [f32; 4],
        carry_pad_score: Option<f32>,
    ) -> Result<(f32, Vec<(String, f32)>, f64), InferenceError> {
        self.run_pad_internal(
            rgb,
            img_w,
            img_h,
            bbox_xywh,
            FrameModality::Rgb,
            carry_pad_score,
            None,
            true,
            false,
        )
    }

    /// Internal PAD execution with optional exact-bound early exit and fast-only mode
    /// (used exclusively when attention has already rejected a frame so it cannot unlock).
    #[allow(clippy::too_many_arguments)]
    fn run_pad_internal(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
        bbox_xywh: [f32; 4],
        frame_modality: FrameModality,
        carry_pad_score: Option<f32>,
        carry_dino_prob: Option<f32>,
        allow_impossible_early_exit: bool,
        fast_only_attention_rejected: bool,
    ) -> Result<(f32, Vec<(String, f32)>, f64), InferenceError> {
        let t0 = std::time::Instant::now();
        if self.pad_runners.is_empty() {
            if matches!(frame_modality, FrameModality::Rgb) {
                return Ok((0.0, Vec::new(), 0.0));
            }
            return Err(InferenceError::InvalidInput(format!(
                "no PAD models configured for frame modality {frame_modality:?}"
            )));
        }

        let w = img_w as usize;
        let h = img_h as usize;
        validate_rgb_buffer(rgb, w, h)?;

        let matching_runners: Vec<(usize, &PadRunner)> = self
            .pad_runners
            .iter()
            .enumerate()
            .filter(|(_, runner)| match (runner.spec.modality, frame_modality) {
                (PadModality::Any, _) => true,
                (PadModality::Rgb, FrameModality::Rgb) => true,
                (PadModality::Ir, FrameModality::IrGray8 | FrameModality::IrGray16) => true,
                _ => false,
            })
            .collect();
        if matching_runners.is_empty() {
            return Err(InferenceError::InvalidInput(format!(
                "no PAD models match frame modality {frame_modality:?}"
            )));
        }

        let mut fast: Vec<(usize, &PadRunner)> = Vec::new();
        let mut heavy: Vec<(usize, &PadRunner)> = Vec::new();
        for (idx, runner) in &matching_runners {
            let lower = runner.spec.name.to_ascii_lowercase();
            let is_fast = lower.contains("minifasnet")
                || (runner.spec.input_size[0] <= 80 && runner.spec.input_size[1] <= 80);
            if is_fast {
                fast.push((*idx, *runner));
            } else {
                heavy.push((*idx, *runner));
            }
        }

        let mut probs_by_idx = vec![0.0f32; self.pad_runners.len()];
        let allow_fast_confirm_bypass = !frame_modality.is_ir()
            && !heavy.iter().any(|(_, r)| {
                r.spec.weight > 0.25 || r.spec.name.to_ascii_lowercase().contains("molkaatb")
            });

        // Serial fast-first path is only needed when attention already failed (skip heavy),
        // or when legacy MiniFASNet-only Frame-2 bypass is active (no heavy model > 0.25).
        if fast_only_attention_rejected || (allow_fast_confirm_bypass && carry_pad_score.is_some())
        {
            let mut fast_all_strong = !fast.is_empty();
            let mut fast_contrib = 0.0f32;
            let mut fast_weight_sum = 0.0f32;
            for (idx, runner) in &fast {
                let p_live = self.run_single_pad(runner, rgb, w, h, bbox_xywh)?;
                probs_by_idx[*idx] = p_live;
                if p_live < 0.85 {
                    fast_all_strong = false;
                }
                fast_weight_sum += runner.spec.weight;
                match self.pad_score_space {
                    PadScoreSpace::Logit => {
                        fast_contrib += runner.spec.weight * prob_to_logit(p_live);
                    }
                    PadScoreSpace::Probability => {
                        fast_contrib += runner.spec.weight * p_live;
                    }
                }
            }

            if allow_fast_confirm_bypass
                && let Some(prev_score) = carry_pad_score
                && fast_all_strong
                && !heavy.is_empty()
            {
                let mut model_probs = Vec::with_capacity(fast.len());
                for (idx, runner) in &fast {
                    model_probs.push((runner.spec.name.clone(), probs_by_idx[*idx]));
                }
                return Ok((prev_score, model_probs, t0.elapsed().as_secs_f64() * 1000.0));
            }

            // Attention already failed on this frame so it CANNOT unlock; skip heavy ViT/MobileViT
            // and return the weight-normalized fast-model score to still distinguish spoofs from
            // genuine blinks / lid-lift frames.
            if fast_only_attention_rejected && !fast.is_empty() && fast_weight_sum > 0.0 {
                let total_weight_sum: f32 =
                    matching_runners.iter().map(|(_, r)| r.spec.weight).sum();
                let normalized_score = fast_contrib * (total_weight_sum / fast_weight_sum);
                let mut model_probs = Vec::with_capacity(fast.len());
                for (idx, runner) in &fast {
                    model_probs.push((runner.spec.name.clone(), probs_by_idx[*idx]));
                }
                return Ok((
                    normalized_score,
                    model_probs,
                    t0.elapsed().as_secs_f64() * 1000.0,
                ));
            }

            if allow_impossible_early_exit && !fast.is_empty() && !heavy.is_empty() {
                let eff_threshold = self.pad_threshold_for_modality(frame_modality);
                let heavy_weight_sum: f32 = heavy.iter().map(|(_, r)| r.spec.weight).sum();
                let max_heavy_unit = match self.pad_score_space {
                    PadScoreSpace::Logit => 7.5f32,
                    PadScoreSpace::Probability => 1.0f32,
                };
                if fast_contrib + heavy_weight_sum * max_heavy_unit < eff_threshold {
                    let mut model_probs = Vec::with_capacity(fast.len());
                    for (idx, runner) in &fast {
                        model_probs.push((runner.spec.name.clone(), probs_by_idx[*idx]));
                    }
                    return Ok((
                        fast_contrib,
                        model_probs,
                        t0.elapsed().as_secs_f64() * 1000.0,
                    ));
                }
            }

            for (idx, p_live) in self.run_parallel_heavy_pads(&heavy, rgb, w, h, bbox_xywh)? {
                probs_by_idx[idx] = p_live;
            }
        } else if let Some(carried_dino_p) = carry_dino_prob
            && !frame_modality.is_ir()
            && heavy.len() >= 2
        {
            // Safe Frame-2 partial carry: run MiniFASNetV2/V1SE and ConvNeXt-Tiny in parallel;
            // reuse Frame 1's DINOv2-Small probability when fresh ConvNeXt-Tiny confirms
            // strongly live (>= 0.80), both 80x80 MiniFASNet models stay clearly live (>= 0.60),
            // and the combined score clears the PAD threshold. Otherwise run DINOv2-Small too.
            let mut dino_entries: Vec<(usize, &PadRunner)> = Vec::new();
            let mut non_dino_heavy: Vec<(usize, &PadRunner)> = Vec::new();
            for &(idx, runner) in &heavy {
                if runner.spec.name.to_ascii_lowercase().contains("dinov2") {
                    dino_entries.push((idx, runner));
                } else {
                    non_dino_heavy.push((idx, runner));
                }
            }
            if dino_entries.len() == 1 && !non_dino_heavy.is_empty() {
                let (fast_res, non_dino_res) = rayon::join(
                    || self.run_fast_pads(&fast, rgb, w, h, bbox_xywh),
                    || self.run_parallel_heavy_pads(&non_dino_heavy, rgb, w, h, bbox_xywh),
                );
                let mut all_fresh_strong = !fast.is_empty();
                for (idx, p_live) in fast_res? {
                    probs_by_idx[idx] = p_live;
                    if p_live < 0.60 {
                        all_fresh_strong = false;
                    }
                }
                for (idx, p_live) in non_dino_res? {
                    probs_by_idx[idx] = p_live;
                    if p_live < 0.80 {
                        all_fresh_strong = false;
                    }
                }
                let mut carry_ok = false;
                if all_fresh_strong {
                    probs_by_idx[dino_entries[0].0] = carried_dino_p;
                    let mut candidate_score = 0.0f32;
                    for (idx, runner) in &matching_runners {
                        let p = probs_by_idx[*idx];
                        match self.pad_score_space {
                            PadScoreSpace::Logit => {
                                candidate_score += runner.spec.weight * prob_to_logit(p);
                            }
                            PadScoreSpace::Probability => {
                                candidate_score += runner.spec.weight * p;
                            }
                        }
                    }
                    if candidate_score >= self.pad_threshold_for_modality(frame_modality) {
                        carry_ok = true;
                    }
                }
                if !carry_ok {
                    for (idx, p_live) in
                        self.run_parallel_heavy_pads(&dino_entries, rgb, w, h, bbox_xywh)?
                    {
                        probs_by_idx[idx] = p_live;
                    }
                }
            } else {
                let (fast_res, heavy_res) = rayon::join(
                    || self.run_fast_pads(&fast, rgb, w, h, bbox_xywh),
                    || self.run_parallel_heavy_pads(&heavy, rgb, w, h, bbox_xywh),
                );
                for (idx, p_live) in fast_res? {
                    probs_by_idx[idx] = p_live;
                }
                for (idx, p_live) in heavy_res? {
                    probs_by_idx[idx] = p_live;
                }
            }
        } else if !fast.is_empty() && heavy.len() == 2 {
            // Full 4-model ensemble: share one 224x224 crop when both heavy models match,
            // and hide MiniFASNetV2/V1SE behind the slower heavy model (DINOv2) by running
            // them sequentially after the faster heavy model (ConvNeXt) on the same worker
            // thread — keeping peak concurrent ORT sessions at 3 (w600k + ConvNeXt + DINOv2).
            let (faster_heavy, slower_heavy) =
                if heavy[0].1.spec.name.to_ascii_lowercase().contains("dinov2") {
                    (heavy[1], heavy[0])
                } else {
                    (heavy[0], heavy[1])
                };
            let (branch_a, branch_b) =
                if Self::same_pad_crop_spec(&faster_heavy.1.spec, &slower_heavy.1.spec) {
                    let shared = Self::build_pad_blob(faster_heavy.1, rgb, w, h, bbox_xywh)?;
                    rayon::join(
                        || -> Result<Vec<(usize, f32)>, InferenceError> {
                            let p_heavy = self.run_single_pad_with_blob(faster_heavy.1, &shared)?;
                            let mut out = self.run_fast_pads(&fast, rgb, w, h, bbox_xywh)?;
                            out.push((faster_heavy.0, p_heavy));
                            Ok(out)
                        },
                        || self.run_single_pad_with_blob(slower_heavy.1, &shared),
                    )
                } else {
                    rayon::join(
                        || -> Result<Vec<(usize, f32)>, InferenceError> {
                            let p_heavy =
                                self.run_single_pad(faster_heavy.1, rgb, w, h, bbox_xywh)?;
                            let mut out = self.run_fast_pads(&fast, rgb, w, h, bbox_xywh)?;
                            out.push((faster_heavy.0, p_heavy));
                            Ok(out)
                        },
                        || self.run_single_pad(slower_heavy.1, rgb, w, h, bbox_xywh),
                    )
                };
            for (idx, p_live) in branch_a? {
                probs_by_idx[idx] = p_live;
            }
            probs_by_idx[slower_heavy.0] = branch_b?;
        } else if !fast.is_empty() && !heavy.is_empty() {
            let (fast_res, heavy_res) = rayon::join(
                || self.run_fast_pads(&fast, rgb, w, h, bbox_xywh),
                || self.run_parallel_heavy_pads(&heavy, rgb, w, h, bbox_xywh),
            );
            for (idx, p_live) in fast_res? {
                probs_by_idx[idx] = p_live;
            }
            for (idx, p_live) in heavy_res? {
                probs_by_idx[idx] = p_live;
            }
        } else {
            for (idx, p_live) in self.run_fast_pads(&fast, rgb, w, h, bbox_xywh)? {
                probs_by_idx[idx] = p_live;
            }
            for (idx, p_live) in self.run_parallel_heavy_pads(&heavy, rgb, w, h, bbox_xywh)? {
                probs_by_idx[idx] = p_live;
            }
        }

        let mut total_score = 0.0f32;
        let mut model_probs = Vec::with_capacity(matching_runners.len());
        for (idx, runner) in &matching_runners {
            let p_live = probs_by_idx[*idx];
            model_probs.push((runner.spec.name.clone(), p_live));
            match self.pad_score_space {
                PadScoreSpace::Logit => total_score += runner.spec.weight * prob_to_logit(p_live),
                PadScoreSpace::Probability => total_score += runner.spec.weight * p_live,
            }
        }

        Ok((total_score, model_probs, t0.elapsed().as_secs_f64() * 1000.0))
    }

    pub fn run_attention(
        &self,
        rgb: &[u8],
        img_w: u32,
        img_h: u32,
        kps5: &[[f32; 2]; 5],
    ) -> Result<Option<AttentionOutcome>, InferenceError> {
        let Some(ref runner) = self.attention_runner else {
            return Ok(None);
        };
        runner
            .evaluate(rgb, img_w as usize, img_h as usize, kps5)
            .map(Some)
    }

    /// Runs detection, followed by parallel (`rayon::join`) recognition + attention + PAD ensemble.
    pub fn infer_frame_with_attention(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        run_attention: bool,
    ) -> Result<Option<FrameInference>, InferenceError> {
        self.infer_frame_internal(rgb, width, height, FrameModality::Rgb, run_attention, None)
    }

    pub fn infer_frame_with_attention_and_modality(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        frame_modality: FrameModality,
        run_attention: bool,
    ) -> Result<Option<FrameInference>, InferenceError> {
        self.infer_frame_internal(rgb, width, height, frame_modality, run_attention, None)
    }

    /// Frame-2 fast confirmation path: runs full detection, ArcFace recognition, attention, and
    /// fast wide-context MiniFASNet PAD; skips redundant heavy pass when every fast
    /// model confirms strongly live (`>= 0.85`) and no replay-specialist heavy model is configured.
    pub fn infer_frame_fast_confirm(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        run_attention: bool,
        carry_pad_score: f32,
    ) -> Result<Option<FrameInference>, InferenceError> {
        self.infer_frame_internal(
            rgb,
            width,
            height,
            FrameModality::Rgb,
            run_attention,
            Some(carry_pad_score),
        )
    }

    /// Live-scan optimized inference path (with optional skip of ArcFace + PAD on
    /// consecutive attention-failed frames whose bounding box stays continuous with
    /// `verified_subject_bbox`, `IoU >= 0.25`).
    pub fn infer_frame_for_scan_fast(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        run_attention: bool,
        carry_pad_score: Option<f32>,
        verified_subject_bbox: Option<[f32; 4]>,
    ) -> Result<ScanFrameOutcome, InferenceError> {
        self.infer_frame_for_scan_fast_with_modality(
            rgb,
            width,
            height,
            FrameModality::Rgb,
            run_attention,
            carry_pad_score,
            verified_subject_bbox,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn infer_frame_for_scan_fast_with_modality(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        frame_modality: FrameModality,
        run_attention: bool,
        carry_pad_score: Option<f32>,
        verified_subject_bbox: Option<[f32; 4]>,
    ) -> Result<ScanFrameOutcome, InferenceError> {
        self.infer_frame_for_scan_fast_with_carry(
            rgb,
            width,
            height,
            frame_modality,
            run_attention,
            carry_pad_score,
            None,
            verified_subject_bbox,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn infer_frame_for_scan_fast_with_carry(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        frame_modality: FrameModality,
        run_attention: bool,
        carry_pad_score: Option<f32>,
        dino_carry: Option<Frame2DinoCarry>,
        verified_subject_bbox: Option<[f32; 4]>,
    ) -> Result<ScanFrameOutcome, InferenceError> {
        let t0 = std::time::Instant::now();
        let det_opt = self.detect_primary(rgb, width, height)?;
        let det_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let Some(det) = det_opt else {
            return Ok(ScanFrameOutcome::NoFace);
        };

        if is_face_region_dark_or_flat(rgb, width as usize, height as usize, det.bbox_xyxy) {
            return Ok(ScanFrameOutcome::NoFace);
        }

        let attention = if run_attention {
            self.run_attention(rgb, width, height, &det.kps5)?
        } else {
            None
        };
        let attention_rejected = run_attention && attention.as_ref().is_some_and(|a| !a.passed);

        if attention_rejected
            && let Some(prev_bbox) = verified_subject_bbox
            && crate::pipeline::bbox_iou(prev_bbox, det.bbox_xyxy) >= 0.25
            && let Some(att) = attention
        {
            return Ok(ScanFrameOutcome::AttentionRejectedFast {
                detection: det,
                attention: att,
                det_ms,
            });
        }

        let effective_dino_carry = if attention_rejected || frame_modality.is_ir() {
            None
        } else {
            dino_carry.and_then(|c| {
                if crate::pipeline::bbox_iou(c.prev_bbox_xyxy, det.bbox_xyxy) >= 0.80 {
                    Some(c.dinov2_prob)
                } else {
                    None
                }
            })
        };

        let bbox_xywh = det.bbox_xywh();
        let (rec_res, pad_res) = rayon::join(
            || self.run_recognizer(rgb, width, height, &det.kps5),
            || {
                self.run_pad_internal(
                    rgb,
                    width,
                    height,
                    bbox_xywh,
                    frame_modality,
                    if attention_rejected {
                        None
                    } else {
                        carry_pad_score
                    },
                    effective_dino_carry,
                    true,
                    attention_rejected,
                )
            },
        );

        let (embedding, rec_ms) = rec_res?;
        let (pad_score, pad_model_probs, pad_ms) = pad_res?;
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;

        Ok(ScanFrameOutcome::Evaluated(Box::new(FrameInference {
            detection: det,
            embedding,
            pad_score,
            pad_model_probs,
            attention,
            det_ms,
            rec_ms,
            pad_ms,
            total_ms,
        })))
    }

    /// Live-scan optimized inference path without cross-frame attention skip.
    pub fn infer_frame_for_scan(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        run_attention: bool,
        carry_pad_score: Option<f32>,
    ) -> Result<Option<FrameInference>, InferenceError> {
        match self.infer_frame_for_scan_fast(rgb, width, height, run_attention, carry_pad_score, None)?
        {
            ScanFrameOutcome::Evaluated(inf) => Ok(Some(*inf)),
            ScanFrameOutcome::NoFace | ScanFrameOutcome::AttentionRejectedFast { .. } => Ok(None),
        }
    }

    fn infer_frame_internal(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        frame_modality: FrameModality,
        run_attention: bool,
        carry_pad_score: Option<f32>,
    ) -> Result<Option<FrameInference>, InferenceError> {
        let t0 = std::time::Instant::now();
        let det_opt = self.detect_primary(rgb, width, height)?;
        let det_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let Some(det) = det_opt else {
            return Ok(None);
        };

        let bbox_xywh = det.bbox_xywh();
        let (rec_att_res, pad_res) = rayon::join(
            || -> Result<([f32; 512], f64, Option<AttentionOutcome>), InferenceError> {
                let (embedding, rec_ms) = self.run_recognizer(rgb, width, height, &det.kps5)?;
                let attention = if run_attention {
                    self.run_attention(rgb, width, height, &det.kps5)?
                } else {
                    None
                };
                Ok((embedding, rec_ms, attention))
            },
            || {
                self.run_pad_internal(
                    rgb,
                    width,
                    height,
                    bbox_xywh,
                    frame_modality,
                    carry_pad_score,
                    None,
                    false,
                    false,
                )
            },
        );

        let (embedding, rec_ms, attention) = rec_att_res?;
        let (pad_score, pad_model_probs, pad_ms) = pad_res?;
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;

        Ok(Some(FrameInference {
            detection: det,
            embedding,
            pad_score,
            pad_model_probs,
            attention,
            det_ms,
            rec_ms,
            pad_ms,
            total_ms,
        }))
    }

    /// Runs detection, followed by parallel (`rayon::join`) recognition (+ attention if loaded) + 4-model PAD ensemble.
    pub fn infer_frame(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Option<FrameInference>, InferenceError> {
        self.infer_frame_with_attention(rgb, width, height, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_ort_dylib_path_respects_priority_and_lib64_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_so = tmp.path().join("cfg/libonnxruntime.so");
        let env_so = tmp.path().join("env/libonnxruntime.so");
        let lib_so = tmp.path().join("usr/lib/miru/libonnxruntime.so");
        let lib64_so = tmp.path().join("usr/lib64/miru/libonnxruntime.so");
        let ws_root = tmp.path().join("ws");

        for p in [&env_so, &lib_so, &lib64_so] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"ort").unwrap();
        }

        // 1. security.ort_dylib_path has highest priority (even over ORT_DYLIB_PATH & system dirs)
        let mut sec = SecurityConfig {
            ort_dylib_path: Some(cfg_so.clone()),
            ..SecurityConfig::default()
        };
        assert_eq!(
            resolve_ort_dylib_path_with(
                &sec,
                Some(&env_so),
                &[&lib_so, &lib64_so],
                &ws_root,
            )
            .unwrap(),
            cfg_so
        );

        // 2. ORT_DYLIB_PATH beats system dirs
        sec.ort_dylib_path = None;
        assert_eq!(
            resolve_ort_dylib_path_with(
                &sec,
                Some(&env_so),
                &[&lib_so, &lib64_so],
                &ws_root,
            )
            .unwrap(),
            env_so
        );

        // 3. /usr/lib/miru beats /usr/lib64/miru
        assert_eq!(
            resolve_ort_dylib_path_with(&sec, None, &[&lib_so, &lib64_so], &ws_root).unwrap(),
            lib_so
        );

        // 4. /usr/lib64/miru fallback when /usr/lib/miru is absent
        let missing_lib = tmp.path().join("usr/lib/miru/missing.so");
        assert_eq!(
            resolve_ort_dylib_path_with(&sec, None, &[&missing_lib, &lib64_so], &ws_root).unwrap(),
            lib64_so
        );

        // 5. Missing everywhere returns OrtLibraryNotFound
        let missing_lib64 = tmp.path().join("usr/lib64/miru/missing.so");
        assert!(matches!(
            resolve_ort_dylib_path_with(&sec, None, &[&missing_lib, &missing_lib64], &ws_root),
            Err(InferenceError::OrtLibraryNotFound)
        ));
    }
}
