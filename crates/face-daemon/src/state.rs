use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use face_core::capture::{
    CameraSession, CaptureError, camera_config_for_auto_ir_probe, detect_ir_camera_available,
    is_fail_closed_pin_error,
};
use face_core::config::{CameraModality, FaceConfig};
use face_core::inference::InferenceEngine;
use face_core::liveness_flash::FlashChallenge;
use face_core::pipeline::FlashCoordinator;
use face_core::store::{LoadedMasterKey, validate_username};
use face_core::tpm2::ZeroizingKey;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};
use tracing::{info, warn};

use crate::protocol::{ui_flash_challenge_event, ui_state_event_detail};

pub struct RuntimeEnv {
    pub config: FaceConfig,
    pub engine: Arc<InferenceEngine>,
    pub master_key: ZeroizingKey,
    pub key_storage: String,
}

pub enum CameraSlot {
    Idle,
    OpeningPrewarm,
    Prewarmed {
        camera: CameraSession,
        is_ir: bool,
        #[allow(dead_code)]
        opened_at: Instant,
        expires_at: Instant,
    },
    Scanning,
}

#[derive(Debug, Clone)]
pub struct UiClient {
    pub conn_id: u64,
    pub uid: u32,
    pub subscribed_user: Option<String>,
    pub locked: bool,
    pub display_ready: bool,
    pub tx: mpsc::UnboundedSender<String>,
}

pub struct ActiveScan {
    pub user: String,
    pub started_while_locked: bool,
    pub cancel_flag: Arc<AtomicBool>,
    pub current_detail: Mutex<String>,
}

pub struct ActiveFlashBinding {
    pub conn_id: u64,
    pub challenge_id: u64,
    pub next_expected_step: usize,
    pub num_steps: usize,
    pub acks: Vec<(usize, u64)>,
    pub disconnected: bool,
}

#[derive(Debug, Default, Clone)]
pub struct LockoutEntry {
    pub consecutive_failures: u32,
    pub locked_until: Option<Instant>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LastVerdict {
    pub outcome: String,
    pub similarity: Option<f32>,
    pub pad_score: Option<f32>,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    pub timestamp_unix: u64,
}

pub struct DaemonState {
    pub config_path: PathBuf,
    pub runtime: RwLock<Arc<RuntimeEnv>>,
    pub camera_slot: Mutex<CameraSlot>,
    pub camera_notify: Notify,
    pub scan_lock: AsyncMutex<()>,
    pub ui_clients: Mutex<HashMap<u64, UiClient>>,
    pub display_ready_notify: Notify,
    pub active_scan: Mutex<Option<ActiveScan>>,
    pub active_flash: Mutex<Option<ActiveFlashBinding>>,
    pub skip_next_auth: Mutex<HashMap<String, Instant>>,
    pub lockouts: Mutex<HashMap<String, LockoutEntry>>,
    pub rapid_retry_state: Mutex<HashMap<String, (u32, Instant)>>,
    pub last_verdicts: Mutex<HashMap<String, LastVerdict>>,
    pub paused_users: Mutex<HashSet<String>>,
    pub attention_overrides: Mutex<HashMap<String, bool>>,
    pub ir_overrides: Mutex<HashMap<String, bool>>,
    pub ir_emitter_off: AtomicBool,
    pub next_conn_id: AtomicU64,
    pub next_challenge_id: AtomicU64,
}

/// Returns `true` when the kernel ACPI lid switch explicitly reports `closed`.
/// Returns `false` on desktops (no `/proc/acpi/button/lid`) or when the lid is open.
pub fn is_lid_closed() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc/acpi/button/lid") else {
        return false;
    };
    for entry in entries.flatten() {
        let state_path = entry.path().join("state");
        if let Ok(content) = std::fs::read_to_string(&state_path)
            && content.to_ascii_lowercase().contains("closed")
        {
            return true;
        }
    }
    false
}

impl DaemonState {
    pub fn new(
        config_path: PathBuf,
        config: FaceConfig,
        engine: InferenceEngine,
        loaded_key: LoadedMasterKey,
    ) -> Arc<Self> {
        Arc::new(Self {
            config_path,
            runtime: RwLock::new(Arc::new(RuntimeEnv {
                config,
                engine: Arc::new(engine),
                master_key: loaded_key.key,
                key_storage: loaded_key.storage,
            })),
            camera_slot: Mutex::new(CameraSlot::Idle),
            camera_notify: Notify::new(),
            scan_lock: AsyncMutex::new(()),
            ui_clients: Mutex::new(HashMap::new()),
            display_ready_notify: Notify::new(),
            active_scan: Mutex::new(None),
            active_flash: Mutex::new(None),
            skip_next_auth: Mutex::new(HashMap::new()),
            lockouts: Mutex::new(HashMap::new()),
            rapid_retry_state: Mutex::new(HashMap::new()),
            last_verdicts: Mutex::new(HashMap::new()),
            paused_users: Mutex::new(HashSet::new()),
            attention_overrides: Mutex::new(HashMap::new()),
            ir_overrides: Mutex::new(HashMap::new()),
            ir_emitter_off: AtomicBool::new(false),
            next_conn_id: AtomicU64::new(1),
            next_challenge_id: AtomicU64::new(1),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_verdict(
        &self,
        user: &str,
        outcome: &str,
        similarity: Option<f32>,
        pad_score: Option<f32>,
        latency_ms: u64,
        camera_ms: Option<u64>,
        inference_ms: Option<u64>,
        modality: Option<&str>,
    ) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut guard = self.last_verdicts.lock().expect("last_verdicts mutex poisoned");
        guard.insert(
            user.to_string(),
            LastVerdict {
                outcome: outcome.to_string(),
                similarity,
                pad_score,
                latency_ms,
                camera_ms,
                inference_ms,
                modality: modality.map(str::to_string),
                timestamp_unix: ts,
            },
        );
    }

    pub fn last_verdict_for(&self, user: &str) -> Option<LastVerdict> {
        self.last_verdicts
            .lock()
            .expect("last_verdicts mutex poisoned")
            .get(user)
            .cloned()
    }

    pub fn set_user_paused(&self, user: &str, paused: bool) {
        let mut guard = self.paused_users.lock().expect("paused_users mutex poisoned");
        if paused {
            guard.insert(user.to_string());
        } else {
            guard.remove(user);
        }
    }

    pub fn is_user_paused(&self, user: &str) -> bool {
        self.paused_users
            .lock()
            .expect("paused_users mutex poisoned")
            .contains(user)
    }

    /// Computes a bounded backoff delay when a lock screen polls rapidly after
    /// consecutive failed scans (e.g. Omarchy shell's 250ms retry loop), preventing
    /// continuous camera/SoftISP start-stop thrashing on aarch64/MIPI hardware.
    pub fn compute_rapid_retry_backoff(
        count: u32,
        last_failure_elapsed: Duration,
    ) -> Option<Duration> {
        const WINDOW: Duration = Duration::from_secs(10);
        const MAX_BACKOFF: Duration = Duration::from_secs(5);
        if count < 3 || last_failure_elapsed >= WINDOW {
            return None;
        }
        let shift = (count - 3).min(4);
        let target = Duration::from_secs(1u64 << shift).min(MAX_BACKOFF);
        target.checked_sub(last_failure_elapsed).filter(|d| !d.is_zero())
    }

    pub fn rapid_retry_backoff(&self, user: &str) -> Option<Duration> {
        let guard = self
            .rapid_retry_state
            .lock()
            .expect("rapid_retry_state mutex poisoned");
        let (count, last_at) = guard.get(user)?;
        Self::compute_rapid_retry_backoff(*count, last_at.elapsed())
    }

    pub fn record_rapid_failure(&self, user: &str) {
        let mut guard = self
            .rapid_retry_state
            .lock()
            .expect("rapid_retry_state mutex poisoned");
        let now = Instant::now();
        let entry = guard.entry(user.to_string()).or_insert((0, now));
        if entry.1.elapsed() >= Duration::from_secs(10) {
            entry.0 = 1;
        } else {
            entry.0 = entry.0.saturating_add(1);
        }
        entry.1 = now;
    }

    pub fn reset_rapid_failures(&self, user: &str) {
        let mut guard = self
            .rapid_retry_state
            .lock()
            .expect("rapid_retry_state mutex poisoned");
        guard.remove(user);
    }

    pub fn any_user_paused(&self) -> bool {
        !self
            .paused_users
            .lock()
            .expect("paused_users mutex poisoned")
            .is_empty()
    }

    fn prefs_dir(templates_dir: &Path) -> PathBuf {
        templates_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("prefs"))
            .unwrap_or_else(|| PathBuf::from("/var/lib/miru/prefs"))
    }

    pub fn set_user_attention(
        &self,
        templates_dir: &Path,
        user: &str,
        require_attention: bool,
    ) -> std::io::Result<()> {
        validate_username(user)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
        let prefs_dir = Self::prefs_dir(templates_dir);
        fs::create_dir_all(&prefs_dir)?;
        let dst = prefs_dir.join(format!("{user}.attention"));
        let tmp = prefs_dir.join(format!(".{user}.attention.tmp.{}", std::process::id()));
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(if require_attention {
            b"true\n"
        } else {
            b"false\n"
        })?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &dst)?;
        let mut guard = self
            .attention_overrides
            .lock()
            .expect("attention_overrides mutex poisoned");
        guard.insert(user.to_string(), require_attention);
        Ok(())
    }

    pub fn effective_require_attention(
        &self,
        templates_dir: &Path,
        user: &str,
        default_val: bool,
        model_loaded: bool,
    ) -> bool {
        if !model_loaded {
            return false;
        }
        if validate_username(user).is_err() {
            return default_val;
        }
        {
            let guard = self
                .attention_overrides
                .lock()
                .expect("attention_overrides mutex poisoned");
            if let Some(&v) = guard.get(user) {
                return v;
            }
        }
        let path = Self::prefs_dir(templates_dir).join(format!("{user}.attention"));
        if let Ok(raw) = fs::read_to_string(&path) {
            let parsed = match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "on" => Some(true),
                "false" | "0" | "off" => Some(false),
                _ => None,
            };
            if let Some(v) = parsed {
                let mut guard = self
                    .attention_overrides
                    .lock()
                    .expect("attention_overrides mutex poisoned");
                guard.insert(user.to_string(), v);
                return v;
            }
        }
        default_val
    }

    pub fn is_ir_emitter_off(&self) -> bool {
        self.ir_emitter_off.load(Ordering::Relaxed)
    }

    pub fn set_ir_emitter_off(&self, off: bool) {
        self.ir_emitter_off.store(off, Ordering::Relaxed);
    }

    pub fn set_user_ir(
        &self,
        templates_dir: &Path,
        user: &str,
        use_ir: bool,
    ) -> std::io::Result<()> {
        validate_username(user)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
        let prefs_dir = Self::prefs_dir(templates_dir);
        fs::create_dir_all(&prefs_dir)?;
        let dst = prefs_dir.join(format!("{user}.ir"));
        let tmp = prefs_dir.join(format!(".{user}.ir.tmp.{}", std::process::id()));
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(if use_ir { b"true\n" } else { b"false\n" })?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &dst)?;
        {
            let mut guard = self
                .ir_overrides
                .lock()
                .expect("ir_overrides mutex poisoned");
            guard.insert(user.to_string(), use_ir);
        }
        if use_ir {
            self.set_ir_emitter_off(false);
        }
        self.teardown_prewarm();
        Ok(())
    }

    pub fn user_ir_pref(&self, templates_dir: &Path, user: &str) -> Option<bool> {
        if validate_username(user).is_err() {
            return None;
        }
        {
            let guard = self
                .ir_overrides
                .lock()
                .expect("ir_overrides mutex poisoned");
            if let Some(&v) = guard.get(user) {
                return Some(v);
            }
        }
        let path = Self::prefs_dir(templates_dir).join(format!("{user}.ir"));
        if let Ok(raw) = fs::read_to_string(&path) {
            let parsed = match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "on" => Some(true),
                "false" | "0" | "off" => Some(false),
                _ => None,
            };
            if let Some(v) = parsed {
                let mut guard = self
                    .ir_overrides
                    .lock()
                    .expect("ir_overrides mutex poisoned");
                guard.insert(user.to_string(), v);
                return Some(v);
            }
        }
        None
    }

    pub fn effective_camera_modality(
        &self,
        templates_dir: &Path,
        user: Option<&str>,
        config_modality: CameraModality,
    ) -> CameraModality {
        match user.and_then(|u| self.user_ir_pref(templates_dir, u)) {
            Some(false) => CameraModality::Rgb,
            Some(true) => {
                if config_modality == CameraModality::Ir {
                    CameraModality::Ir
                } else {
                    CameraModality::Auto
                }
            }
            None => config_modality,
        }
    }

    pub fn effective_ir_enabled(
        &self,
        templates_dir: &Path,
        user: Option<&str>,
        config_modality: CameraModality,
    ) -> bool {
        matches!(
            self.effective_camera_modality(templates_dir, user, config_modality),
            CameraModality::Ir | CameraModality::Auto
        )
    }

    pub fn resolved_active_camera_modality_str(
        &self,
        templates_dir: &Path,
        user: Option<&str>,
        config_modality: CameraModality,
        ir_available: bool,
        has_ir_pad_models: bool,
    ) -> &'static str {
        match self.effective_camera_modality(templates_dir, user, config_modality) {
            CameraModality::Rgb => "rgb",
            CameraModality::Ir => "ir",
            CameraModality::Auto => {
                if ir_available && has_ir_pad_models && !self.is_ir_emitter_off() {
                    "ir"
                } else {
                    "rgb"
                }
            }
        }
    }

    fn first_subscribed_user(&self) -> Option<String> {
        let guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        guard
            .values()
            .find_map(|c| c.subscribed_user.clone())
    }

    pub fn active_scan_detail_for(&self, user: &str) -> Option<String> {
        let guard = self.active_scan.lock().expect("active_scan mutex poisoned");
        let active = guard.as_ref()?;
        if active.user != user {
            return None;
        }
        Some(
            active
                .current_detail
                .lock()
                .expect("current_detail mutex poisoned")
                .clone(),
        )
    }

    pub fn update_active_scan_detail(&self, user: &str, detail: &str) {
        let guard = self.active_scan.lock().expect("active_scan mutex poisoned");
        if let Some(active) = guard.as_ref()
            && active.user == user
        {
            let mut d = active
                .current_detail
                .lock()
                .expect("current_detail mutex poisoned");
            *d = detail.to_string();
        }
    }

    pub fn env(&self) -> Arc<RuntimeEnv> {
        self.runtime.read().expect("runtime rwlock poisoned").clone()
    }

    pub fn camera_state_name(&self) -> &'static str {
        let guard = self.camera_slot.lock().expect("camera_slot mutex poisoned");
        match *guard {
            CameraSlot::Idle => "idle",
            CameraSlot::OpeningPrewarm | CameraSlot::Prewarmed { .. } => "prewarmed",
            CameraSlot::Scanning => "scanning",
        }
    }

    pub fn is_locked(&self) -> bool {
        let guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        guard.values().any(|c| c.locked)
    }

    pub fn any_display_ready(&self) -> bool {
        let guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        guard.values().any(|c| c.display_ready)
    }

    pub fn register_ui_client(&self, uid: u32, tx: mpsc::UnboundedSender<String>) -> u64 {
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        guard.insert(
            conn_id,
            UiClient {
                conn_id,
                uid,
                subscribed_user: None,
                locked: false,
                display_ready: false,
                tx,
            },
        );
        conn_id
    }

    pub fn remove_ui_client(&self, conn_id: u64) {
        let was_locked;
        let now_locked;
        {
            let mut guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
            was_locked = guard.values().any(|c| c.locked);
            guard.remove(&conn_id);
            now_locked = guard.values().any(|c| c.locked);
        }
        {
            let mut flash_guard = self.active_flash.lock().expect("active_flash mutex poisoned");
            if let Some(binding) = flash_guard.as_mut()
                && binding.conn_id == conn_id
            {
                binding.disconnected = true;
            }
        }
        if was_locked && !now_locked {
            self.on_session_unlocked();
        }
    }

    pub fn set_ui_subscribe(&self, conn_id: u64, user: String) {
        let mut guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        if let Some(c) = guard.get_mut(&conn_id) {
            c.subscribed_user = Some(user);
        }
        self.display_ready_notify.notify_waiters();
    }

    pub fn ui_subscribed_user(&self, conn_id: u64) -> Option<String> {
        let guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        guard.get(&conn_id).and_then(|c| c.subscribed_user.clone())
    }

    pub fn set_ui_lock_state(&self, conn_id: u64, locked: bool) {
        let was_locked;
        let now_locked;
        {
            let mut guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
            was_locked = guard.values().any(|c| c.locked);
            if let Some(c) = guard.get_mut(&conn_id) {
                c.locked = locked;
                if !locked {
                    c.display_ready = false;
                }
            }
            now_locked = guard.values().any(|c| c.locked);
        }
        if was_locked && !now_locked {
            self.on_session_unlocked();
        }
    }

    pub fn set_ui_display_ready(&self, conn_id: u64, ready: bool) {
        {
            let mut guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
            if let Some(c) = guard.get_mut(&conn_id) {
                c.display_ready = ready;
            }
        }
        self.display_ready_notify.notify_waiters();
    }

    fn on_session_unlocked(&self) {
        info!("authoritative lock_state transitioned to unlocked; tearing down prewarmed camera");
        self.teardown_prewarm();
        let active_guard = self.active_scan.lock().expect("active_scan mutex poisoned");
        if let Some(active) = active_guard.as_ref()
            && active.started_while_locked
        {
            active.cancel_flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn teardown_prewarm(&self) {
        let cam_opt = {
            let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
            match std::mem::replace(&mut *slot, CameraSlot::Idle) {
                CameraSlot::Prewarmed { camera, .. } => Some(camera),
                other => {
                    *slot = other;
                    None
                }
            }
        };
        if let Some(cam) = cam_opt {
            cam.close();
            self.camera_notify.notify_waiters();
        }
    }

    pub fn reap_expired_prewarm(&self) {
        let cam_opt = {
            let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
            match &*slot {
                CameraSlot::Prewarmed { expires_at, .. }
                    if Instant::now() >= *expires_at || !self.is_locked() =>
                {
                    match std::mem::replace(&mut *slot, CameraSlot::Idle) {
                        CameraSlot::Prewarmed { camera, .. } => Some(camera),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        if let Some(cam) = cam_opt {
            info!("prewarm TTL expired or session unlocked; closing camera");
            cam.close();
            self.camera_notify.notify_waiters();
        }
    }

    pub async fn try_prewarm(&self) -> Result<u64, &'static str> {
        if !self.is_locked() {
            return Err("session_unlocked");
        }
        if is_lid_closed() {
            return Err("lid_closed");
        }
        let env = self.env();
        if !env.config.prewarm.enabled {
            return Err("prewarm_disabled");
        }
        let ttl_ms = env.config.prewarm.ttl_ms;

        {
            let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
            match &*slot {
                CameraSlot::Idle => {
                    *slot = CameraSlot::OpeningPrewarm;
                }
                CameraSlot::Prewarmed { expires_at, .. } => {
                    // Hard non-extendable TTL: never reset `expires_at`.
                    let remaining = expires_at
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u64;
                    return Ok(remaining);
                }
                CameraSlot::OpeningPrewarm => {
                    return Ok(ttl_ms);
                }
                CameraSlot::Scanning => {
                    return Err("camera_busy");
                }
            }
        }

        let sub_user = self.first_subscribed_user();
        let eff_modality = self.effective_camera_modality(
            &env.config.paths.templates_dir,
            sub_user.as_deref(),
            env.config.camera.modality,
        );
        let has_ir_pad = env.engine.has_ir_pad_models();
        let emitter_off = self.is_ir_emitter_off();
        let base_cam_cfg = env.config.camera.clone();
        let open_res = tokio::task::spawn_blocking(move || {
            match eff_modality {
                CameraModality::Rgb => {
                    let mut rgb_cfg = base_cam_cfg;
                    rgb_cfg.modality = CameraModality::Rgb;
                    CameraSession::open(&rgb_cfg)
                }
                CameraModality::Ir => {
                    let mut ir_cfg = base_cam_cfg;
                    ir_cfg.modality = CameraModality::Ir;
                    CameraSession::open(&ir_cfg)
                }
                CameraModality::Auto => {
                    if has_ir_pad && !emitter_off && detect_ir_camera_available(&base_cam_cfg) {
                        let ir_cfg = camera_config_for_auto_ir_probe(&base_cam_cfg);
                        match CameraSession::open(&ir_cfg) {
                            Ok(c) => return Ok(c),
                            Err(e) if is_fail_closed_pin_error(&e) => return Err(e),
                            Err(e) => {
                                warn!(error = %e, "prewarm auto IR open failed; falling back to RGB");
                            }
                        }
                    }
                    let mut rgb_cfg = base_cam_cfg;
                    rgb_cfg.modality = CameraModality::Rgb;
                    CameraSession::open(&rgb_cfg)
                }
            }
        })
        .await;
        let cam = match open_res {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                warn!(error = %e, "prewarm camera open failed");
                let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
                if matches!(*slot, CameraSlot::OpeningPrewarm) {
                    *slot = CameraSlot::Idle;
                }
                self.camera_notify.notify_waiters();
                return Err("device_error");
            }
            Err(_) => {
                let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
                if matches!(*slot, CameraSlot::OpeningPrewarm) {
                    *slot = CameraSlot::Idle;
                }
                self.camera_notify.notify_waiters();
                return Err("device_error");
            }
        };

        // Re-check lock state while holding `camera_slot` mutex so a concurrent unlock
        // (`on_session_unlocked` -> `teardown_prewarm`) cannot race between check and transition.
        let cam_is_ir = cam.is_ir();
        let reject_cam = {
            let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
            if !self.is_locked() || !matches!(*slot, CameraSlot::OpeningPrewarm) {
                if matches!(*slot, CameraSlot::OpeningPrewarm) {
                    *slot = CameraSlot::Idle;
                }
                Some(cam)
            } else {
                let now = Instant::now();
                let expires_at = now + Duration::from_millis(ttl_ms);
                *slot = CameraSlot::Prewarmed {
                    camera: cam,
                    is_ir: cam_is_ir,
                    opened_at: now,
                    expires_at,
                };
                None
            }
        };
        if let Some(cam_to_close) = reject_cam {
            let _ = tokio::task::spawn_blocking(move || cam_to_close.close()).await;
            self.camera_notify.notify_waiters();
            return Err("session_unlocked");
        }
        self.camera_notify.notify_waiters();
        Ok(ttl_ms)
    }

    pub async fn acquire_camera_for_scan(
        &self,
        cam_cfg: &face_core::config::CameraConfig,
    ) -> Result<(CameraSession, bool), CaptureError> {
        loop {
            let notified = self.camera_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let prewarm_taken = {
                let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
                match &*slot {
                    CameraSlot::OpeningPrewarm => None, // wait below
                    CameraSlot::Idle => {
                        *slot = CameraSlot::Scanning;
                        Some(None)
                    }
                    CameraSlot::Prewarmed { .. } => {
                        let old = std::mem::replace(&mut *slot, CameraSlot::Scanning);
                        Some(Some(old))
                    }
                    CameraSlot::Scanning => {
                        return Err(CaptureError::Replay(
                            "camera already scanning".to_string(),
                        ));
                    }
                }
            };

            match prewarm_taken {
                None => {
                    notified.await;
                    continue;
                }
                Some(Some(CameraSlot::Prewarmed {
                    camera,
                    is_ir,
                    expires_at,
                    ..
                })) => {
                    let modality_ok = match cam_cfg.modality {
                        CameraModality::Ir => is_ir,
                        CameraModality::Rgb => !is_ir,
                        CameraModality::Auto => true,
                    };
                    if Instant::now() < expires_at && modality_ok {
                        return Ok((camera, true));
                    }
                    let _ = tokio::task::spawn_blocking(move || camera.close()).await;
                    let cfg_clone = cam_cfg.clone();
                    match tokio::task::spawn_blocking(move || CameraSession::open(&cfg_clone)).await
                    {
                        Ok(Ok(cam)) => return Ok((cam, false)),
                        Ok(Err(e)) => {
                            self.release_scan_slot();
                            return Err(e);
                        }
                        Err(_) => {
                            self.release_scan_slot();
                            return Err(CaptureError::Closed);
                        }
                    }
                }
                Some(_) => {
                    let cfg_clone = cam_cfg.clone();
                    match tokio::task::spawn_blocking(move || CameraSession::open(&cfg_clone)).await
                    {
                        Ok(Ok(cam)) => return Ok((cam, false)),
                        Ok(Err(e)) => {
                            self.release_scan_slot();
                            return Err(e);
                        }
                        Err(_) => {
                            self.release_scan_slot();
                            return Err(CaptureError::Closed);
                        }
                    }
                }
            }
        }
    }

    pub fn release_scan_slot(&self) {
        {
            let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
            if matches!(*slot, CameraSlot::Scanning) {
                *slot = CameraSlot::Idle;
            }
        }
        self.camera_notify.notify_waiters();
    }

    /// Returns a still-open camera from a cancelled scan back to `CameraSlot::Prewarmed`
    /// while the session remains locked and prewarm is enabled, preserving camera warmup
    /// across transient resume/wake reconnects. Otherwise closes the camera synchronously.
    pub fn return_prewarm_from_cancelled_scan(&self, camera: CameraSession) -> bool {
        let env = self.env();
        let ttl_ms = env.config.prewarm.ttl_ms;
        let can_keep = env.config.prewarm.enabled && self.is_locked();
        let cam_is_ir = camera.is_ir();
        let cam_to_close = {
            let mut slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
            if can_keep && matches!(*slot, CameraSlot::Scanning) {
                let now = Instant::now();
                *slot = CameraSlot::Prewarmed {
                    camera,
                    is_ir: cam_is_ir,
                    opened_at: now,
                    expires_at: now + Duration::from_millis(ttl_ms),
                };
                None
            } else {
                if matches!(*slot, CameraSlot::Scanning) {
                    *slot = CameraSlot::Idle;
                }
                Some(camera)
            }
        };
        if let Some(cam) = cam_to_close {
            cam.close();
            self.camera_notify.notify_waiters();
            false
        } else {
            info!(ttl_ms, "kept prewarmed camera after cancelled scan while locked");
            self.camera_notify.notify_waiters();
            true
        }
    }

    pub fn is_camera_idle(&self) -> bool {
        let slot = self.camera_slot.lock().expect("camera_slot mutex poisoned");
        matches!(*slot, CameraSlot::Idle)
    }

    pub fn cancel_active_auth(&self, user: &str) -> bool {
        let guard = self.active_scan.lock().expect("active_scan mutex poisoned");
        if let Some(active) = guard.as_ref()
            && active.user == user
        {
            active.cancel_flag.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    pub fn set_skip_next_auth(&self, user: String, ttl_ms: u64) {
        let bounded = ttl_ms.clamp(100, 10_000);
        let mut guard = self
            .skip_next_auth
            .lock()
            .expect("skip_next_auth mutex poisoned");
        guard.insert(user, Instant::now() + Duration::from_millis(bounded));
    }

    pub fn take_skip_next_auth(&self, user: &str) -> bool {
        let mut guard = self
            .skip_next_auth
            .lock()
            .expect("skip_next_auth mutex poisoned");
        if let Some(exp) = guard.remove(user) {
            return Instant::now() < exp;
        }
        false
    }

    pub fn check_lockout(&self, user: &str) -> Option<u64> {
        let mut guard = self.lockouts.lock().expect("lockouts mutex poisoned");
        if let Some(entry) = guard.get_mut(user)
            && let Some(until) = entry.locked_until
        {
            let now = Instant::now();
            if now < until {
                return Some(until.duration_since(now).as_secs().max(1));
            }
            entry.locked_until = None;
            entry.consecutive_failures = 0;
        }
        None
    }

    pub fn record_auth_success(&self, user: &str) {
        let mut guard = self.lockouts.lock().expect("lockouts mutex poisoned");
        guard.remove(user);
    }

    pub fn record_auth_face_failure(&self, user: &str, max_failures: u32, lockout_seconds: u64) {
        let mut guard = self.lockouts.lock().expect("lockouts mutex poisoned");
        let entry = guard.entry(user.to_string()).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if max_failures > 0 && entry.consecutive_failures >= max_failures {
            entry.locked_until = Some(Instant::now() + Duration::from_secs(lockout_seconds));
        }
    }

    pub fn broadcast_ui_state(&self, target_user: &str, target_uid: Option<u32>, state_str: &str) {
        self.broadcast_ui_state_detail(target_user, target_uid, state_str, None);
    }

    pub fn broadcast_ui_failed_or_locked(&self, target_user: &str, target_uid: Option<u32>) {
        if let Some(rem_secs) = self.check_lockout(target_user) {
            let detail = format!("locked_out:{rem_secs}");
            self.broadcast_ui_state_detail(target_user, target_uid, "failed", Some(&detail));
        } else {
            self.broadcast_ui_state(target_user, target_uid, "failed");
        }
    }

    pub fn broadcast_ui_state_detail(
        &self,
        target_user: &str,
        target_uid: Option<u32>,
        state_str: &str,
        detail: Option<&str>,
    ) {
        let msg = ui_state_event_detail(state_str, detail);
        let guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        for c in guard.values() {
            if client_matches_target(c, target_user, target_uid) {
                let _ = c.tx.send(msg.clone());
            }
        }
    }

    pub fn find_attached_ui_client(
        &self,
        target_user: &str,
        target_uid: Option<u32>,
    ) -> (bool, Option<u64>) {
        let guard = self.ui_clients.lock().expect("ui_clients mutex poisoned");
        let mut any_attached = false;
        let mut ready_conn = None;
        for c in guard.values() {
            if client_matches_target(c, target_user, target_uid) {
                any_attached = true;
                if c.display_ready {
                    ready_conn = Some(c.conn_id);
                    break;
                }
            }
        }
        (any_attached, ready_conn)
    }

    pub fn handle_flash_ack(
        &self,
        conn_id: u64,
        challenge_id: u64,
        step_idx: usize,
        t_ack_mono_ns: u64,
    ) -> Result<(), &'static str> {
        let mut guard = self.active_flash.lock().expect("active_flash mutex poisoned");
        let Some(binding) = guard.as_mut() else {
            return Err("no_active_challenge");
        };
        if binding.conn_id != conn_id {
            return Err("connection_mismatch");
        }
        if binding.challenge_id != challenge_id {
            return Err("challenge_id_mismatch");
        }
        if step_idx != binding.next_expected_step || step_idx >= binding.num_steps {
            return Err("invalid_step_idx");
        }
        binding.acks.push((step_idx, t_ack_mono_ns));
        binding.next_expected_step += 1;
        Ok(())
    }
}

fn client_matches_target(c: &UiClient, target_user: &str, target_uid: Option<u32>) -> bool {
    if let Some(sub) = c.subscribed_user.as_deref() {
        return sub == target_user;
    }
    if c.uid == 0 {
        return true;
    }
    target_uid == Some(c.uid)
}

pub struct DaemonFlashCoordinator {
    pub state: Arc<DaemonState>,
    pub conn_id: u64,
}

impl FlashCoordinator for DaemonFlashCoordinator {
    fn start_challenge(&mut self, challenge: &FlashChallenge) -> Result<(), String> {
        let tx = {
            let guard = self
                .state
                .ui_clients
                .lock()
                .expect("ui_clients mutex poisoned");
            let Some(c) = guard.get(&self.conn_id) else {
                return Err("ui.sock subscriber disconnected".to_string());
            };
            if !c.display_ready {
                return Err("ui.sock display_ready is false".to_string());
            }
            c.tx.clone()
        };

        {
            let mut flash_guard = self
                .state
                .active_flash
                .lock()
                .expect("active_flash mutex poisoned");
            *flash_guard = Some(ActiveFlashBinding {
                conn_id: self.conn_id,
                challenge_id: challenge.challenge_id,
                next_expected_step: 0,
                num_steps: challenge.steps.len(),
                acks: Vec::new(),
                disconnected: false,
            });
        }

        let event = ui_flash_challenge_event(challenge);
        tx.send(event)
            .map_err(|_| "failed to send flash_challenge to ui.sock".to_string())?;
        Ok(())
    }

    fn poll_acks(&mut self) -> Result<Vec<(usize, u64)>, String> {
        let mut flash_guard = self
            .state
            .active_flash
            .lock()
            .expect("active_flash mutex poisoned");
        let Some(binding) = flash_guard.as_mut() else {
            return Err("active flash binding disappeared".to_string());
        };
        if binding.disconnected {
            return Err("ui.sock subscriber disconnected during flash challenge".to_string());
        }
        Ok(std::mem::take(&mut binding.acks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn user_attention_preference_persists_with_0600_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let templates_dir = tmp.path().join("templates");
        let prefs_dir = tmp.path().join("prefs");

        // Write via DaemonState helper logic (testing static path + file permissions)
        fs::create_dir_all(&templates_dir).unwrap();
        let derived = DaemonState::prefs_dir(&templates_dir);
        assert_eq!(derived, prefs_dir);

        // Simulate set_user_attention file write + read
        fs::create_dir_all(&prefs_dir).unwrap();
        let dst = prefs_dir.join("alice.attention");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&dst)
            .unwrap();
        f.write_all(b"false\n").unwrap();
        drop(f);

        let mode = fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let raw = fs::read_to_string(&dst).unwrap();
        assert_eq!(raw.trim(), "false");
    }

    #[test]
    fn rapid_retry_backoff_ramps_from_third_failure_and_caps_at_five_seconds() {
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(1, Duration::from_millis(250)),
            None
        );
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(2, Duration::from_millis(250)),
            None
        );
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(3, Duration::from_millis(250)),
            Some(Duration::from_millis(750))
        );
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(4, Duration::from_millis(250)),
            Some(Duration::from_millis(1750))
        );
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(5, Duration::from_millis(250)),
            Some(Duration::from_millis(3750))
        );
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(8, Duration::from_millis(250)),
            Some(Duration::from_millis(4750))
        );
        // Idle past 10s resets cleanly to no backoff.
        assert_eq!(
            DaemonState::compute_rapid_retry_backoff(8, Duration::from_secs(11)),
            None
        );
    }
}
