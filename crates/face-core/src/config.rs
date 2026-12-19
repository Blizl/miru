use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::capture::FrameModality;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/miru/config.toml";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid configuration: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaceConfig {
    pub paths: PathsConfig,
    pub camera: CameraConfig,
    #[serde(default)]
    pub prewarm: PrewarmConfig,
    pub recognition: RecognitionConfig,
    #[serde(default)]
    pub attention: AttentionConfig,
    #[serde(default)]
    pub pad: PadConfig,
    #[serde(default)]
    pub flash: FlashConfig,
    #[serde(default)]
    pub security: SecurityConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathsConfig {
    #[serde(default = "default_socket_dir")]
    pub socket_dir: PathBuf,
    #[serde(default = "default_templates_dir")]
    pub templates_dir: PathBuf,
    #[serde(default = "default_master_key_path")]
    pub master_key_path: PathBuf,
    #[serde(default = "default_models_dir")]
    pub models_dir: PathBuf,
}

fn default_socket_dir() -> PathBuf {
    PathBuf::from("/run/miru")
}
fn default_templates_dir() -> PathBuf {
    PathBuf::from("/var/lib/miru/templates")
}
fn default_master_key_path() -> PathBuf {
    PathBuf::from("/etc/miru/master.key")
}
fn default_models_dir() -> PathBuf {
    PathBuf::from("/var/lib/miru/models")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraBackend {
    #[default]
    Auto,
    V4l2,
    Libcamera,
    Pipewire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraPinMode {
    #[default]
    Auto,
    Usb,
    Platform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraModality {
    #[default]
    Rgb,
    Ir,
    Auto,
}

impl CameraModality {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rgb => "rgb",
            Self::Ir => "ir",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CameraConfig {
    #[serde(default)]
    pub backend: CameraBackend,
    #[serde(default)]
    pub pin_mode: CameraPinMode,
    #[serde(default)]
    pub modality: CameraModality,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default = "default_vendor_id")]
    pub vendor_id: String,
    #[serde(default = "default_product_id")]
    pub product_id: String,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub bus_info: Option<String>,
    #[serde(default)]
    pub sysfs_path: Option<String>,
    #[serde(default)]
    pub libcamera_id: Option<String>,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_true")]
    pub reject_v4l2loopback: bool,
    #[serde(skip)]
    pub has_explicit_usb_pin: bool,
    #[cfg(feature = "test-camera")]
    #[serde(default)]
    pub test_sequence_dir: Option<PathBuf>,
    #[cfg(feature = "test-camera")]
    #[serde(default)]
    pub mock_sysfs_dir: Option<PathBuf>,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            backend: CameraBackend::Auto,
            pin_mode: CameraPinMode::Auto,
            modality: CameraModality::Rgb,
            device: None,
            vendor_id: default_vendor_id(),
            product_id: default_product_id(),
            serial: None,
            driver: None,
            bus_info: None,
            sysfs_path: None,
            libcamera_id: None,
            width: default_width(),
            height: default_height(),
            fps: default_fps(),
            reject_v4l2loopback: true,
            has_explicit_usb_pin: false,
            #[cfg(feature = "test-camera")]
            test_sequence_dir: None,
            #[cfg(feature = "test-camera")]
            mock_sysfs_dir: None,
        }
    }
}

impl CameraConfig {
    pub fn has_explicit_platform_pin(&self) -> bool {
        self.driver
            .as_deref()
            .is_some_and(|d| !d.trim().is_empty() && !d.eq_ignore_ascii_case("uvcvideo"))
            || self.bus_info.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.sysfs_path.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.libcamera_id.as_deref().is_some_and(|s| !s.trim().is_empty())
            || matches!(
                self.backend,
                CameraBackend::Libcamera | CameraBackend::Pipewire
            )
    }
}

#[derive(Deserialize)]
struct CameraConfigDe {
    #[serde(default)]
    backend: CameraBackend,
    #[serde(default)]
    pin_mode: CameraPinMode,
    #[serde(default)]
    modality: CameraModality,
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    vendor_id: Option<String>,
    #[serde(default)]
    product_id: Option<String>,
    #[serde(default)]
    serial: Option<String>,
    #[serde(default)]
    driver: Option<String>,
    #[serde(default)]
    bus_info: Option<String>,
    #[serde(default)]
    sysfs_path: Option<String>,
    #[serde(default)]
    libcamera_id: Option<String>,
    #[serde(default = "default_width")]
    width: u32,
    #[serde(default = "default_height")]
    height: u32,
    #[serde(default = "default_fps")]
    fps: u32,
    #[serde(default = "default_true")]
    reject_v4l2loopback: bool,
    #[cfg(feature = "test-camera")]
    #[serde(default)]
    test_sequence_dir: Option<PathBuf>,
    #[cfg(feature = "test-camera")]
    #[serde(default)]
    mock_sysfs_dir: Option<PathBuf>,
}

impl<'de> Deserialize<'de> for CameraConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = CameraConfigDe::deserialize(deserializer)?;
        let has_explicit_usb_pin = raw
            .vendor_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || raw
                .product_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        Ok(Self {
            backend: raw.backend,
            pin_mode: raw.pin_mode,
            modality: raw.modality,
            device: raw.device,
            vendor_id: raw.vendor_id.unwrap_or_else(default_vendor_id),
            product_id: raw.product_id.unwrap_or_else(default_product_id),
            serial: raw.serial,
            driver: raw.driver,
            bus_info: raw.bus_info,
            sysfs_path: raw.sysfs_path,
            libcamera_id: raw.libcamera_id,
            width: raw.width,
            height: raw.height,
            fps: raw.fps,
            reject_v4l2loopback: raw.reject_v4l2loopback,
            has_explicit_usb_pin,
            #[cfg(feature = "test-camera")]
            test_sequence_dir: raw.test_sequence_dir,
            #[cfg(feature = "test-camera")]
            mock_sysfs_dir: raw.mock_sysfs_dir,
        })
    }
}

fn default_vendor_id() -> String {
    "32ac".to_string()
}
fn default_product_id() -> String {
    "001c".to_string()
}
fn default_width() -> u32 {
    640
}
fn default_height() -> u32 {
    480
}
fn default_fps() -> u32 {
    30
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrewarmConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_prewarm_ttl_ms")]
    pub ttl_ms: u64,
    #[serde(default = "default_unlock_grace_ms")]
    pub unlock_grace_ms: u64,
}

impl Default for PrewarmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ttl_ms: default_prewarm_ttl_ms(),
            unlock_grace_ms: default_unlock_grace_ms(),
        }
    }
}

fn default_prewarm_ttl_ms() -> u64 {
    4500
}
fn default_unlock_grace_ms() -> u64 {
    500
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MatchStrategy {
    #[default]
    Centroid,
    MaxK,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ChannelOrder {
    #[serde(alias = "rgb", alias = "Rgb")]
    #[default]
    RGB,
    #[serde(alias = "bgr", alias = "Bgr")]
    BGR,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecNorm {
    #[default]
    Arcface,
    Adaface,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecognitionConfig {
    pub model_path: PathBuf,
    #[serde(default)]
    pub model_sha256: String,
    pub detector_path: PathBuf,
    #[serde(default)]
    pub detector_sha256: String,
    #[serde(default)]
    pub match_strategy: MatchStrategy,
    #[serde(default = "default_cosine_threshold")]
    pub cosine_threshold: f32,
    #[serde(default)]
    pub ir_cosine_threshold: Option<f32>,
    #[serde(default = "default_min_consecutive_frames")]
    pub min_consecutive_frames: usize,
    #[serde(default = "default_scan_timeout_ms")]
    pub scan_timeout_ms: u64,
    #[serde(default = "default_no_face_timeout_ms")]
    pub no_face_timeout_ms: u64,
    #[serde(default = "default_detector_input_size")]
    pub detector_input_size: [u32; 2],
    #[serde(default = "default_det_thresh")]
    pub det_thresh: f32,
    #[serde(default)]
    pub channel_order: ChannelOrder,
    #[serde(default)]
    pub norm: RecNorm,
    #[serde(default = "default_true")]
    pub require_attention: bool,
}

impl RecognitionConfig {
    pub fn effective_cosine_threshold(&self, modality: FrameModality) -> f32 {
        match modality {
            FrameModality::IrGray8 | FrameModality::IrGray16 => {
                self.ir_cosine_threshold.unwrap_or(self.cosine_threshold)
            }
            FrameModality::Rgb => self.cosine_threshold,
        }
    }
}

fn default_cosine_threshold() -> f32 {
    0.45
}
fn default_min_consecutive_frames() -> usize {
    2
}
fn default_scan_timeout_ms() -> u64 {
    5000
}
fn default_no_face_timeout_ms() -> u64 {
    2500
}
fn default_detector_input_size() -> [u32; 2] {
    [480, 480]
}
fn default_det_thresh() -> f32 {
    0.5
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionConfig {
    #[serde(default)]
    pub model_path: Option<PathBuf>,
    #[serde(default)]
    pub model_sha256: String,
    #[serde(default = "default_eye_open_threshold")]
    pub eye_open_threshold: f32,
    #[serde(default = "default_max_yaw_ratio")]
    pub max_yaw_ratio: f32,
    #[serde(default = "default_min_pitch_ratio")]
    pub min_pitch_ratio: f32,
    #[serde(default = "default_max_pitch_ratio")]
    pub max_pitch_ratio: f32,
    #[serde(default = "default_max_roll_deg")]
    pub max_roll_deg: f32,
}

impl Default for AttentionConfig {
    fn default() -> Self {
        Self {
            model_path: None,
            model_sha256: String::new(),
            eye_open_threshold: default_eye_open_threshold(),
            max_yaw_ratio: default_max_yaw_ratio(),
            min_pitch_ratio: default_min_pitch_ratio(),
            max_pitch_ratio: default_max_pitch_ratio(),
            max_roll_deg: default_max_roll_deg(),
        }
    }
}

impl AttentionConfig {
    pub fn resolved_model_path(&self, models_dir: &Path) -> PathBuf {
        match &self.model_path {
            Some(p) => p.clone(),
            None => models_dir.join("ocec_m.onnx"),
        }
    }
}

fn default_eye_open_threshold() -> f32 {
    0.50
}
fn default_max_yaw_ratio() -> f32 {
    0.30
}
fn default_min_pitch_ratio() -> f32 {
    0.22
}
fn default_max_pitch_ratio() -> f32 {
    0.78
}
fn default_max_roll_deg() -> f32 {
    25.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PadScoreSpace {
    #[default]
    Logit,
    Probability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadNorm {
    Raw0255,
    #[serde(rename = "raw_0_255")]
    Raw0_255,
    Imagenet,
    Half,
}

impl PadNorm {
    pub fn is_raw_0_255(self) -> bool {
        matches!(self, Self::Raw0255 | Self::Raw0_255)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PadModality {
    #[default]
    Rgb,
    Ir,
    Any,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PadModelConfig {
    pub name: String,
    #[serde(default)]
    pub path: Option<PathBuf>,
    pub scale: f32,
    pub weight: f32,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub input_size: Option<[u32; 2]>,
    #[serde(default)]
    pub channel_order: Option<ChannelOrder>,
    #[serde(default)]
    pub norm: Option<PadNorm>,
    #[serde(default)]
    pub live_index: Option<usize>,
    #[serde(default)]
    pub intra_threads: Option<usize>,
    #[serde(default)]
    pub modality: PadModality,
}

#[derive(Debug, Clone)]
pub struct ResolvedPadModel {
    pub name: String,
    pub path: PathBuf,
    pub scale: f32,
    pub weight: f32,
    pub sha256: String,
    pub input_size: [u32; 2],
    pub channel_order: ChannelOrder,
    pub norm: PadNorm,
    pub live_index: usize,
    pub intra_threads: Option<usize>,
    pub modality: PadModality,
}

impl PadModelConfig {
    /// Resolves optional fields using smart defaults matching `benchmarks/selection.json`.
    pub fn resolve(&self, models_dir: &Path) -> ResolvedPadModel {
        let lower = self.name.to_ascii_lowercase();
        let (def_size, def_ch, def_norm, def_live) =
            if lower.contains("minifasnet") {
                ([80, 80], ChannelOrder::BGR, PadNorm::Raw0_255, 1)
            } else if lower.contains("convnext") || lower.contains("dinov2_small") {
                ([224, 224], ChannelOrder::RGB, PadNorm::Half, 0)
            } else if lower.contains("dinov2") {
                ([112, 112], ChannelOrder::RGB, PadNorm::Imagenet, 0)
            } else if lower.contains("mobilevitv2") {
                ([256, 256], ChannelOrder::RGB, PadNorm::Imagenet, 0)
            } else if lower.contains("molkaatb") {
                ([224, 224], ChannelOrder::RGB, PadNorm::Half, 0)
            } else if lower.contains("vit") {
                ([224, 224], ChannelOrder::RGB, PadNorm::Half, 0)
            } else {
                ([112, 112], ChannelOrder::RGB, PadNorm::Imagenet, 0)
            };

        let path = match &self.path {
            Some(p) => p.clone(),
            None => {
                let fname = if self.name.ends_with(".onnx") {
                    self.name.clone()
                } else {
                    format!("{}.onnx", self.name)
                };
                models_dir.join(fname)
            }
        };

        ResolvedPadModel {
            name: self.name.clone(),
            path,
            scale: self.scale,
            weight: self.weight,
            sha256: self.sha256.clone(),
            input_size: self.input_size.unwrap_or(def_size),
            channel_order: self.channel_order.unwrap_or(def_ch),
            norm: self.norm.unwrap_or(def_norm),
            live_index: self.live_index.unwrap_or(def_live),
            intra_threads: self.intra_threads,
            modality: self.modality,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PadConfig {
    #[serde(default = "default_pad_models")]
    pub models: Vec<PadModelConfig>,
    #[serde(default = "default_pad_threshold")]
    pub threshold: f32,
    #[serde(default)]
    pub ir_threshold: Option<f32>,
    #[serde(default)]
    pub score_space: PadScoreSpace,
}

impl PadConfig {
    pub fn effective_threshold(&self, modality: FrameModality) -> f32 {
        match modality {
            FrameModality::IrGray8 | FrameModality::IrGray16 => {
                self.ir_threshold.unwrap_or(self.threshold)
            }
            FrameModality::Rgb => self.threshold,
        }
    }
}

impl Default for PadConfig {
    fn default() -> Self {
        Self {
            models: default_pad_models(),
            threshold: default_pad_threshold(),
            ir_threshold: None,
            score_space: PadScoreSpace::Logit,
        }
    }
}

pub fn default_pad_models() -> Vec<PadModelConfig> {
    vec![
        PadModelConfig {
            name: "2.7_80x80_MiniFASNetV2.onnx".to_string(),
            path: None,
            scale: 2.7,
            weight: 0.175,
            sha256: "ef8d885eec8c0799ca856e051bedbd9c551ad58620dc1f856f9463e73c560fc8".to_string(),
            input_size: Some([80, 80]),
            channel_order: Some(ChannelOrder::BGR),
            norm: Some(PadNorm::Raw0_255),
            live_index: Some(1),
            intra_threads: None,
            modality: PadModality::Rgb,
        },
        PadModelConfig {
            name: "4_0_0_80x80_MiniFASNetV1SE.onnx".to_string(),
            path: None,
            scale: 4.0,
            weight: 0.175,
            sha256: "4ec7ec93d9f8f90dff596fe56456226b01e38f91d3bf5d1f538a3dd86d1e7008".to_string(),
            input_size: Some([80, 80]),
            channel_order: Some(ChannelOrder::BGR),
            norm: Some(PadNorm::Raw0_255),
            live_index: Some(1),
            intra_threads: None,
            modality: PadModality::Rgb,
        },
        PadModelConfig {
            name: "convnext_tiny_liveness.onnx".to_string(),
            path: None,
            scale: 1.2,
            weight: 0.325,
            sha256: "a02172040534b0af250f2dd819379b4236dc1ea0d412b56576b9180b8ff6450e".to_string(),
            input_size: Some([224, 224]),
            channel_order: Some(ChannelOrder::RGB),
            norm: Some(PadNorm::Half),
            live_index: Some(0),
            intra_threads: Some(4),
            modality: PadModality::Rgb,
        },
        PadModelConfig {
            name: "dinov2_small_liveness.onnx".to_string(),
            path: None,
            scale: 1.2,
            weight: 0.325,
            sha256: "77d3644c688460ca1a186a1238b9f074fa894517c0bfc2d3938092eb42533c68".to_string(),
            input_size: Some([224, 224]),
            channel_order: Some(ChannelOrder::RGB),
            norm: Some(PadNorm::Half),
            live_index: Some(0),
            intra_threads: Some(4),
            modality: PadModality::Rgb,
        },
    ]
}

fn default_pad_threshold() -> f32 {
    2.09
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FlashMode {
    #[default]
    Auto,
    Required,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlashConfig {
    #[serde(default)]
    pub mode: FlashMode,
    #[serde(default = "default_flash_step_ms")]
    pub step_ms: u64,
    #[serde(default = "default_flash_opacity")]
    pub opacity: f32,
    #[serde(default = "default_flash_ready_wait_ms")]
    pub ready_wait_ms: u64,
    #[serde(default = "default_flash_settle_ms")]
    pub exposure_settle_ms: u64,
    #[serde(default = "default_flash_tail_ms")]
    pub exposure_tail_ms: u64,
    #[serde(default = "default_flash_min_corr")]
    pub min_correlation: f32,
    #[serde(default = "default_flash_min_asym")]
    pub min_shading_asymmetry: f32,
    #[serde(default)]
    pub invert_lr: bool,
}

impl Default for FlashConfig {
    fn default() -> Self {
        Self {
            mode: FlashMode::Auto,
            step_ms: default_flash_step_ms(),
            opacity: default_flash_opacity(),
            ready_wait_ms: default_flash_ready_wait_ms(),
            exposure_settle_ms: default_flash_settle_ms(),
            exposure_tail_ms: default_flash_tail_ms(),
            min_correlation: default_flash_min_corr(),
            min_shading_asymmetry: default_flash_min_asym(),
            invert_lr: false,
        }
    }
}

fn default_flash_step_ms() -> u64 {
    100
}
fn default_flash_opacity() -> f32 {
    0.48
}
fn default_flash_ready_wait_ms() -> u64 {
    300
}
fn default_flash_settle_ms() -> u64 {
    20
}
fn default_flash_tail_ms() -> u64 {
    50
}
fn default_flash_min_corr() -> f32 {
    0.55
}
fn default_flash_min_asym() -> f32 {
    0.08
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    #[serde(default = "default_max_failures")]
    pub max_failures: u32,
    #[serde(default = "default_lockout_seconds")]
    pub lockout_seconds: u64,
    #[serde(default = "default_allowed_user_services")]
    pub allowed_user_services: Vec<String>,
    #[serde(default = "default_allowed_root_services")]
    pub allowed_root_services: Vec<String>,
    #[serde(default = "default_execution_provider")]
    pub execution_provider: String,
    #[serde(default = "default_device")]
    pub device: String,
    #[serde(default = "default_detector_threads")]
    pub detector_intra_threads: usize,
    #[serde(default = "default_recognizer_threads")]
    pub recognizer_intra_threads: usize,
    #[serde(default = "default_pad_threads")]
    pub pad_intra_threads: usize,
    #[serde(default = "default_attention_threads")]
    pub attention_intra_threads: usize,
    #[serde(default)]
    pub ort_dylib_path: Option<PathBuf>,
    #[serde(default = "default_ort_dylib_sha256")]
    pub ort_dylib_sha256: String,
    #[serde(default)]
    pub allow_spinning: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            max_failures: default_max_failures(),
            lockout_seconds: default_lockout_seconds(),
            allowed_user_services: default_allowed_user_services(),
            allowed_root_services: default_allowed_root_services(),
            execution_provider: default_execution_provider(),
            device: default_device(),
            detector_intra_threads: default_detector_threads(),
            recognizer_intra_threads: default_recognizer_threads(),
            pad_intra_threads: default_pad_threads(),
            attention_intra_threads: default_attention_threads(),
            ort_dylib_path: None,
            ort_dylib_sha256: default_ort_dylib_sha256(),
            allow_spinning: false,
        }
    }
}

fn default_ort_dylib_sha256() -> String {
    #[cfg(target_arch = "aarch64")]
    {
        "49852228a93995158b2a813d4df487d47a1b76b0eaa894507ef49e91b6d7954a".to_string()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        "6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f".to_string()
    }
}

fn default_max_failures() -> u32 {
    5
}
fn default_lockout_seconds() -> u64 {
    300
}
fn default_allowed_user_services() -> Vec<String> {
    vec![
        "omarchy-lock-password".to_string(),
        "omarchy-lock-fingerprint".to_string(),
        "hyprlock".to_string(),
        "swaylock".to_string(),
        "gdm-password".to_string(),
        "cinnamon-screensaver".to_string(),
        "cosmic-greeter".to_string(),
        "gnome-screensaver".to_string(),
        "lightdm".to_string(),
        "sddm".to_string(),
        "kde".to_string(),
        "login".to_string(),
    ]
}
fn default_allowed_root_services() -> Vec<String> {
    vec![
        "sudo".to_string(),
        "su".to_string(),
        "login".to_string(),
        "polkit-1".to_string(),
        "password-auth".to_string(),
        "system-auth".to_string(),
        "omarchy-lock-password".to_string(),
        "omarchy-lock-fingerprint".to_string(),
        "hyprlock".to_string(),
        "swaylock".to_string(),
        "gdm-password".to_string(),
        "cinnamon-screensaver".to_string(),
        "cosmic-greeter".to_string(),
        "gnome-screensaver".to_string(),
        "lightdm".to_string(),
        "sddm".to_string(),
        "kde".to_string(),
        "miru-test".to_string(),
        "faceunlock-test".to_string(),
    ]
}
fn default_execution_provider() -> String {
    "onnxruntime".to_string()
}
fn default_device() -> String {
    "CPU".to_string()
}
fn default_detector_threads() -> usize {
    8
}
fn default_recognizer_threads() -> usize {
    5
}
fn default_pad_threads() -> usize {
    3
}
fn default_attention_threads() -> usize {
    2
}

impl FaceConfig {
    pub fn default_path() -> &'static Path {
        Path::new(DEFAULT_CONFIG_PATH)
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&raw)
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.camera.width == 0 || self.camera.height == 0 {
            return Err(ConfigError::Validation(
                "camera width and height must be > 0".to_string(),
            ));
        }
        if self.camera.fps == 0 {
            return Err(ConfigError::Validation(
                "camera fps must be > 0".to_string(),
            ));
        }
        if self.recognition.min_consecutive_frames == 0 {
            return Err(ConfigError::Validation(
                "recognition.min_consecutive_frames must be >= 1".to_string(),
            ));
        }
        if self.recognition.detector_input_size[0] == 0
            || self.recognition.detector_input_size[1] == 0
        {
            return Err(ConfigError::Validation(
                "recognition.detector_input_size must be positive".to_string(),
            ));
        }
        if !(0.0..=1.0).contains(&self.flash.opacity) {
            return Err(ConfigError::Validation(
                "flash.opacity must be within [0.0, 1.0]".to_string(),
            ));
        }
        if !self.attention.eye_open_threshold.is_finite()
            || !(0.0..=1.0).contains(&self.attention.eye_open_threshold)
        {
            return Err(ConfigError::Validation(
                "attention.eye_open_threshold must be within [0.0, 1.0]".to_string(),
            ));
        }
        if !self.attention.max_yaw_ratio.is_finite() || self.attention.max_yaw_ratio <= 0.0 {
            return Err(ConfigError::Validation(
                "attention.max_yaw_ratio must be > 0".to_string(),
            ));
        }
        if !self.attention.min_pitch_ratio.is_finite()
            || !self.attention.max_pitch_ratio.is_finite()
            || self.attention.min_pitch_ratio >= self.attention.max_pitch_ratio
        {
            return Err(ConfigError::Validation(
                "attention.min_pitch_ratio must be < attention.max_pitch_ratio".to_string(),
            ));
        }
        if !self.attention.max_roll_deg.is_finite() || self.attention.max_roll_deg <= 0.0 {
            return Err(ConfigError::Validation(
                "attention.max_roll_deg must be > 0".to_string(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_service_allowlists_match_multi_distro_policy() {
        let user_svcs = default_allowed_user_services();
        let root_svcs = default_allowed_root_services();

        for required_both in [
            "omarchy-lock-password",
            "omarchy-lock-fingerprint",
            "hyprlock",
            "swaylock",
            "gdm-password",
            "cinnamon-screensaver",
            "cosmic-greeter",
            "gnome-screensaver",
            "lightdm",
            "sddm",
            "kde",
            "login",
        ] {
            assert!(
                user_svcs.iter().any(|s| s == required_both),
                "missing '{required_both}' from allowed_user_services"
            );
            assert!(
                root_svcs.iter().any(|s| s == required_both),
                "missing '{required_both}' from allowed_root_services"
            );
        }

        for root_only in [
            "sudo",
            "su",
            "polkit-1",
            "password-auth",
            "system-auth",
            "miru-test",
            "faceunlock-test",
        ] {
            assert!(
                root_svcs.iter().any(|s| s == root_only),
                "missing '{root_only}' from allowed_root_services"
            );
            assert!(
                !user_svcs.iter().any(|s| s == root_only),
                "root-only service '{root_only}' must not be in allowed_user_services"
            );
        }
    }

    #[test]
    fn camera_config_tracks_explicit_usb_and_platform_pins() {
        let base_toml = r#"
[paths]
[recognition]
model_path = "/tmp/m.onnx"
detector_path = "/tmp/d.onnx"
"#;
        let implicit = FaceConfig::from_toml_str(&format!(
            "{base_toml}\n[camera]\ndevice = \"/dev/video0\"\n"
        ))
        .unwrap();
        assert!(!implicit.camera.has_explicit_usb_pin);
        assert!(!implicit.camera.has_explicit_platform_pin());
        assert_eq!(implicit.camera.vendor_id, "32ac");
        assert_eq!(implicit.camera.product_id, "001c");
        assert_eq!(implicit.camera.backend, CameraBackend::Auto);
        assert_eq!(implicit.camera.pin_mode, CameraPinMode::Auto);

        let explicit_usb = FaceConfig::from_toml_str(&format!(
            "{base_toml}\n[camera]\nvendor_id = \"046d\"\nproduct_id = \"085c\"\n"
        ))
        .unwrap();
        assert!(explicit_usb.camera.has_explicit_usb_pin);
        assert!(!explicit_usb.camera.has_explicit_platform_pin());

        let plat = FaceConfig::from_toml_str(&format!(
            "{base_toml}\n[camera]\nbackend = \"libcamera\"\npin_mode = \"platform\"\ndriver = \"qcom-camss\"\nlibcamera_id = \"/base/soc@0/camera@36\"\n"
        ))
        .unwrap();
        assert!(!plat.camera.has_explicit_usb_pin);
        assert!(plat.camera.has_explicit_platform_pin());
        assert_eq!(plat.camera.backend, CameraBackend::Libcamera);
        assert_eq!(plat.camera.pin_mode, CameraPinMode::Platform);
        assert_eq!(plat.camera.driver.as_deref(), Some("qcom-camss"));
    }

    #[test]
    fn pad_model_resolve_handles_molkaatb_dinov2_vit_and_modalities() {
        let dir = Path::new("/tmp/models");
        let molka = PadModelConfig {
            name: "molkaatb_liveness".to_string(),
            path: None,
            scale: 1.2,
            weight: 0.75,
            sha256: String::new(),
            input_size: None,
            channel_order: None,
            norm: None,
            live_index: None,
            intra_threads: None,
            modality: PadModality::default(),
        }
        .resolve(dir);
        assert_eq!(molka.input_size, [224, 224]);
        assert_eq!(molka.channel_order, ChannelOrder::RGB);
        assert_eq!(molka.norm, PadNorm::Half);
        assert_eq!(molka.live_index, 0);
        assert_eq!(molka.modality, PadModality::Rgb);

        let dino = PadModelConfig {
            name: "dinov2_liveness".to_string(),
            path: None,
            scale: 1.2,
            weight: 0.05,
            sha256: String::new(),
            input_size: None,
            channel_order: None,
            norm: None,
            live_index: None,
            intra_threads: None,
            modality: PadModality::Any,
        }
        .resolve(dir);
        assert_eq!(dino.input_size, [112, 112]);
        assert_eq!(dino.channel_order, ChannelOrder::RGB);
        assert_eq!(dino.norm, PadNorm::Imagenet);
        assert_eq!(dino.live_index, 0);
        assert_eq!(dino.modality, PadModality::Any);

        for name in ["convnext_tiny_liveness", "dinov2_small_liveness"] {
            let m = PadModelConfig {
                name: name.to_string(),
                path: None,
                scale: 1.2,
                weight: 0.40,
                sha256: String::new(),
                input_size: None,
                channel_order: None,
                norm: None,
                live_index: None,
                intra_threads: None,
                modality: PadModality::default(),
            }
            .resolve(dir);
            assert_eq!(m.input_size, [224, 224]);
            assert_eq!(m.channel_order, ChannelOrder::RGB);
            assert_eq!(m.norm, PadNorm::Half);
            assert_eq!(m.live_index, 0);
            assert_eq!(m.modality, PadModality::Rgb);
        }
    }
}
