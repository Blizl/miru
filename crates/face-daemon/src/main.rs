mod guided_enroll;
mod peercred;
mod protocol;
mod state;

use std::ffi::OsStr;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use face_core::capture::{
    FrameModality, camera_config_for_auto_ir_probe, detect_ir_camera_available,
    is_fail_closed_pin_error,
};
use face_core::config::{CameraModality, FaceConfig, FlashMode};
use face_core::inference::InferenceEngine;
use face_core::pipeline::{
    FlashCoordinator, ScanDecision, ScanProgress, ScanTiming,
    capture_enrollment_embeddings_with_diag, run_verification_scan_timed,
};
use face_core::store::{
    StoreError, build_enrolled_template_with_modality, delete_template,
    ensure_master_key_with_policy, list_enrolled_users, load_template, save_template,
    template_modality_for_user, validate_username,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use peercred::{PeerCred, get_peer_cred, is_ui_peer_allowed, passwd_uid};
use protocol::{
    AuthFailurePayload, AuthPayload, AuthSuccessPayload, DisplayReadyPayload, EnrollPayload,
    FlashAckPayload, LockStatePayload, PrewarmPayload, SetAttentionPayload, SetIrPayload,
    SkipNextAuthPayload, SocketRequest, UserPayload, error_json, ok_json, ui_state_event_detail,
};
use state::{ActiveScan, DaemonFlashCoordinator, DaemonState, RuntimeEnv};

#[derive(Parser, Debug)]
#[command(name = "mirud", about = "Miru root biometric authentication daemon")]
struct Cli {
    #[arg(long, default_value = face_core::config::DEFAULT_CONFIG_PATH)]
    config: PathBuf,
}

fn bind_unix_socket_atomic(path: &Path, mode: u32) -> Result<UnixListener> {
    if path.exists() {
        fs::remove_file(path)
            .with_context(|| format!("failed to remove stale socket {}", path.display()))?;
    }
    let umask_val: libc::mode_t = ((!mode) & 0o777) as libc::mode_t;
    // SAFETY: called sequentially at daemon startup before spawning tasks.
    let prev = unsafe { libc::umask(umask_val) };
    let bind_res = std::os::unix::net::UnixListener::bind(path);
    // SAFETY: restores previous process umask immediately.
    unsafe {
        libc::umask(prev);
    }
    let std_listener = bind_res
        .with_context(|| format!("failed to bind unix socket {}", path.display()))?;
    std_listener
        .set_nonblocking(true)
        .with_context(|| format!("failed to set nonblocking on {}", path.display()))?;
    Ok(UnixListener::from_std(std_listener)?)
}

fn sd_notify_socket(socket_spec: &OsStr, state: &str) -> std::io::Result<()> {
    let raw = socket_spec.as_bytes();
    if raw.is_empty() {
        return Ok(());
    }
    let sock = UnixDatagram::unbound()?;
    if raw[0] == b'@' {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::linux::net::SocketAddrExt;
            let addr = SocketAddr::from_abstract_name(&raw[1..])?;
            sock.send_to_addr(state.as_bytes(), &addr)?;
            return Ok(());
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "abstract unix sockets are only supported on Linux",
            ));
        }
    }
    sock.send_to(state.as_bytes(), Path::new(socket_spec))?;
    Ok(())
}

fn sd_notify(state: &str) {
    let Some(socket_spec) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    if socket_spec.is_empty() {
        return;
    }
    if let Err(e) = sd_notify_socket(&socket_spec, state) {
        warn!(error = %e, state, "sd_notify failed");
    }
}

fn daemon_euid() -> u32 {
    // SAFETY: `geteuid()` is thread-safe and infallible.
    unsafe { libc::geteuid() }
}

fn ctl_peer_allowed(cred: PeerCred) -> bool {
    let euid = daemon_euid();
    if euid == 0 {
        cred.uid == 0
    } else {
        cred.uid == euid || cred.uid == 0
    }
}

fn ui_user_allowed(cred: PeerCred, user: &str) -> bool {
    if validate_username(user).is_err() {
        return false;
    }
    if cred.uid == 0 {
        return true;
    }
    if let Some(pw_uid) = passwd_uid(user) {
        return pw_uid == cred.uid;
    }
    // Allow synthetic usernames only in unprivileged test mode where daemon itself runs as `cred.uid`.
    let euid = daemon_euid();
    euid != 0 && cred.uid == euid
}

struct ScanCleanupGuard {
    state: Arc<DaemonState>,
}

impl Drop for ScanCleanupGuard {
    fn drop(&mut self) {
        {
            let mut active = self
                .state
                .active_scan
                .lock()
                .expect("active_scan mutex poisoned");
            *active = None;
        }
        {
            let mut flash = self
                .state
                .active_flash
                .lock()
                .expect("active_flash mutex poisoned");
            *flash = None;
        }
        self.state.release_scan_slot();
    }
}

const MAX_LINE_BYTES: usize = 16 * 1024;
const LINE_READ_TIMEOUT: Duration = Duration::from_secs(5);

enum LineReadError {
    TooLarge,
    Timeout,
    InvalidUtf8,
    Io,
}

struct BoundedLineReader<R> {
    inner: R,
    buf: Vec<u8>,
    eof: bool,
}

impl<R: AsyncRead + Unpin> BoundedLineReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            eof: false,
        }
    }

    async fn read_line(
        &mut self,
        total_timeout: Option<Duration>,
        incomplete_timeout: Option<Duration>,
    ) -> Result<Option<String>, LineReadError> {
        if let Some(nl_pos) = self.buf.iter().position(|&b| b == b'\n') {
            if nl_pos > MAX_LINE_BYTES {
                return Err(LineReadError::TooLarge);
            }
            let mut line_bytes: Vec<u8> = self.buf.drain(..=nl_pos).collect();
            line_bytes.pop();
            let s = String::from_utf8(line_bytes).map_err(|_| LineReadError::InvalidUtf8)?;
            return Ok(Some(s));
        }

        if self.buf.len() > MAX_LINE_BYTES {
            return Err(LineReadError::TooLarge);
        }

        if self.eof {
            if self.buf.is_empty() {
                return Ok(None);
            }
            let leftover = std::mem::take(&mut self.buf);
            let s = String::from_utf8(leftover).map_err(|_| LineReadError::InvalidUtf8)?;
            return Ok(Some(s));
        }

        let mut deadline = total_timeout.map(|d| tokio::time::Instant::now() + d);
        if deadline.is_none() && !self.buf.is_empty() {
            deadline = incomplete_timeout.map(|d| tokio::time::Instant::now() + d);
        }

        let mut tmp = [0u8; 4096];
        loop {
            let remaining_cap = (MAX_LINE_BYTES + 1).saturating_sub(self.buf.len());
            if remaining_cap == 0 {
                return Err(LineReadError::TooLarge);
            }
            let to_read = remaining_cap.min(tmp.len());
            let read_fut = self.inner.read(&mut tmp[..to_read]);
            let n = match deadline {
                Some(dl) => match tokio::time::timeout_at(dl, read_fut).await {
                    Ok(res) => res.map_err(|_| LineReadError::Io)?,
                    Err(_) => return Err(LineReadError::Timeout),
                },
                None => read_fut.await.map_err(|_| LineReadError::Io)?,
            };

            if n == 0 {
                self.eof = true;
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let leftover = std::mem::take(&mut self.buf);
                let s = String::from_utf8(leftover).map_err(|_| LineReadError::InvalidUtf8)?;
                return Ok(Some(s));
            }

            let old_len = self.buf.len();
            self.buf.extend_from_slice(&tmp[..n]);
            if let Some(rel_nl) = tmp[..n].iter().position(|&b| b == b'\n') {
                let nl_pos = old_len + rel_nl;
                if nl_pos > MAX_LINE_BYTES {
                    return Err(LineReadError::TooLarge);
                }
                let mut line_bytes: Vec<u8> = self.buf.drain(..=nl_pos).collect();
                line_bytes.pop();
                let s = String::from_utf8(line_bytes).map_err(|_| LineReadError::InvalidUtf8)?;
                return Ok(Some(s));
            }

            if self.buf.len() > MAX_LINE_BYTES {
                return Err(LineReadError::TooLarge);
            }

            if deadline.is_none() {
                deadline = incomplete_timeout.map(|d| tokio::time::Instant::now() + d);
            }
        }
    }
}

async fn wait_client_disconnect(stream: &UnixStream) {
    let mut discard = [0u8; 64];
    loop {
        match stream.ready(Interest::READABLE | Interest::ERROR).await {
            Ok(ready) => {
                if ready.is_write_closed() || ready.is_error() {
                    return;
                }
                if ready.is_readable() {
                    match stream.try_read(&mut discard) {
                        Ok(0) => {
                            let mut pfd = libc::pollfd {
                                fd: stream.as_raw_fd(),
                                events: 0,
                                revents: 0,
                            };
                            // SAFETY: `stream` holds an open valid Unix socket fd.
                            let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
                            if rc > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                        Ok(_) => continue,
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                        Err(_) => return,
                    }
                }
            }
            Err(_) => return,
        }
    }
}

async fn write_line_and_flush(stream: &mut UnixStream, line: &str) {
    let mut framed = String::with_capacity(line.len() + 1);
    framed.push_str(line);
    framed.push('\n');
    let _ = stream.write_all(framed.as_bytes()).await;
    let _ = stream.flush().await;
}

#[allow(clippy::too_many_arguments)]
fn auth_fail_json_full(
    outcome: &'static str,
    user: &str,
    similarity: Option<f32>,
    pad_score: Option<f32>,
    pad_threshold: Option<f32>,
    frames: Option<usize>,
    latency_ms: u64,
    reason: Option<String>,
    modality: Option<String>,
) -> String {
    let payload = AuthFailurePayload {
        outcome,
        user: user.to_string(),
        similarity,
        pad_score,
        pad_threshold,
        frames,
        latency_ms,
        reason: reason.clone(),
        modality,
    };
    let resp = protocol::ApiResponse::failure_with_payload(
        reason.unwrap_or_else(|| outcome.to_string()),
        payload,
    );
    serde_json::to_string(&resp)
        .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialization_error\"}".to_string())
}

#[allow(clippy::too_many_arguments)]
fn auth_fail_json_with_threshold(
    outcome: &'static str,
    user: &str,
    similarity: Option<f32>,
    pad_score: Option<f32>,
    pad_threshold: Option<f32>,
    frames: Option<usize>,
    latency_ms: u64,
    reason: Option<String>,
) -> String {
    auth_fail_json_full(
        outcome,
        user,
        similarity,
        pad_score,
        pad_threshold,
        frames,
        latency_ms,
        reason,
        None,
    )
}

fn auth_fail_json(
    outcome: &'static str,
    user: &str,
    similarity: Option<f32>,
    pad_score: Option<f32>,
    frames: Option<usize>,
    latency_ms: u64,
    reason: Option<String>,
) -> String {
    auth_fail_json_with_threshold(
        outcome,
        user,
        similarity,
        pad_score,
        None,
        frames,
        latency_ms,
        reason,
    )
}

const PAM_MODULE_PATHS: &[&str] = &[
    "/usr/lib/security/pam_miru.so",
    "/usr/lib64/security/pam_miru.so",
    "/usr/lib/x86_64-linux-gnu/security/pam_miru.so",
    "/usr/lib/aarch64-linux-gnu/security/pam_miru.so",
    "/lib/security/pam_miru.so",
    "/lib64/security/pam_miru.so",
    "/lib/x86_64-linux-gnu/security/pam_miru.so",
    "/lib/aarch64-linux-gnu/security/pam_miru.so",
    "/run/current-system/sw/lib/security/pam_miru.so",
];

fn symlink_points_into(path: &Path, dir: &Path) -> bool {
    let Ok(link_target) = fs::read_link(path) else {
        return false;
    };
    let resolved = if link_target.is_absolute() {
        link_target
    } else if let Some(parent) = path.parent() {
        parent.join(link_target)
    } else {
        link_target
    };
    if resolved.starts_with(dir) {
        return true;
    }
    if let (Ok(canon_res), Ok(canon_dir)) = (fs::canonicalize(&resolved), fs::canonicalize(dir)) {
        return canon_res.starts_with(canon_dir);
    }
    false
}

fn is_password_fallback_line(tokens: &[&str], norm: &str) -> bool {
    norm.contains("pam_unix.so")
        || norm.contains("@include common-auth")
        || tokens.contains(&"common-auth")
        || norm.contains("substack password-auth")
        || norm.contains("substack system-auth")
}

fn scan_pam_file(path: &Path) -> (bool, Option<PathBuf>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (false, None);
    };
    for line in raw.lines() {
        let clean = line.split('#').next().unwrap_or("").trim();
        if clean.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = clean.split_whitespace().collect();
        let norm = tokens.join(" ");
        if is_password_fallback_line(&tokens, &norm) {
            break;
        }
        if matches!(tokens.first().copied(), Some("auth" | "-auth")) && norm.contains("pam_miru.so")
        {
            let abs_mod = tokens
                .iter()
                .find(|t| t.starts_with('/') && t.ends_with("pam_miru.so") && Path::new(t).is_file())
                .map(PathBuf::from);
            return (true, abs_mod);
        }
    }
    (false, None)
}

fn detect_pam_status_in(
    pam_dir: &Path,
    authselect_dir: &Path,
    module_paths: &[&str],
) -> serde_json::Value {
    const CANDIDATES: &[&str] = &[
        "omarchy-lock-password",
        "omarchy-lock-fingerprint",
        "hyprlock",
        "swaylock",
        "cosmic-greeter",
        "cinnamon-screensaver",
        "gdm-password",
        "sddm",
        "kde",
    ];
    let mut module_installed = module_paths.iter().any(|p| Path::new(p).is_file());

    let mut result: Option<(String, bool)> = None;

    for &svc in CANDIDATES {
        let p = pam_dir.join(svc);
        if p.is_file() {
            let (wired, abs_mod) = scan_pam_file(&p);
            if abs_mod.is_some() {
                module_installed = true;
            }
            if wired {
                result = Some((svc.to_string(), true));
                break;
            }
        }
    }

    if result.is_none() {
        let pa = pam_dir.join("password-auth");
        let sa = pam_dir.join("system-auth");
        if symlink_points_into(&pa, authselect_dir) || symlink_points_into(&sa, authselect_dir) {
            let mut wired = false;
            for p in [&pa, &sa] {
                if p.is_file() {
                    let (w, abs_mod) = scan_pam_file(p);
                    if abs_mod.is_some() {
                        module_installed = true;
                    }
                    wired |= w;
                }
            }
            result = Some(("authselect".to_string(), wired));
        }
    }

    if result.is_none() {
        for &svc in CANDIDATES {
            if pam_dir.join(svc).is_file() {
                result = Some((svc.to_string(), false));
                break;
            }
        }
    }

    if (result.is_none() || !module_installed) && pam_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(pam_dir) {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.is_file())
                .collect();
            paths.sort();
            for p in paths {
                let (w, abs_mod) = scan_pam_file(&p);
                if abs_mod.is_some() {
                    module_installed = true;
                }
                if result.is_none() && w {
                    let name = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();
                    result = Some((name, true));
                }
            }
        }
    }

    let (service, wired) = result.unwrap_or_else(|| (String::new(), false));
    serde_json::json!({
        "service": service,
        "module_installed": module_installed,
        "wired": wired,
    })
}

fn detect_pam_status() -> serde_json::Value {
    detect_pam_status_in(
        Path::new("/etc/pam.d"),
        Path::new("/etc/authselect"),
        PAM_MODULE_PATHS,
    )
}

async fn handle_auth_conn(mut stream: UnixStream, state: Arc<DaemonState>) {
    let cred = match get_peer_cred(&stream) {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "auth.sock SO_PEERCRED failed");
            return;
        }
    };

    let line = {
        let mut reader = BoundedLineReader::new(&mut stream);
        match reader.read_line(Some(LINE_READ_TIMEOUT), None).await {
            Ok(Some(l)) if !l.trim().is_empty() => l,
            Err(LineReadError::TooLarge) => {
                write_line_and_flush(&mut stream, &error_json("line_too_large")).await;
                return;
            }
            _ => {
                write_line_and_flush(&mut stream, &error_json("invalid_request")).await;
                return;
            }
        }
    };

    let req: SocketRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(_) => {
            write_line_and_flush(&mut stream, &error_json("invalid_json")).await;
            return;
        }
    };
    if req.verb == "status" {
        let env = state.env();
        let all_enrolled =
            list_enrolled_users(&env.config.paths.templates_dir).unwrap_or_default();
        let req_user = req
            .payload
            .get("user")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let model_loaded = env.engine.has_attention_model();
        let default_att = env.config.recognition.require_attention;
        let (visible_users, target_user_opt, last_verdict, paused, require_attention) =
            if cred.uid == 0 {
                let target_u = req_user
                    .as_deref()
                    .or_else(|| all_enrolled.first().map(|s| s.as_str()))
                    .map(str::to_string);
                let lv = req_user.as_deref().and_then(|u| state.last_verdict_for(u));
                let p = req_user
                    .as_deref()
                    .map(|u| state.is_user_paused(u))
                    .unwrap_or_else(|| state.any_user_paused());
                let att = req_user
                    .as_deref()
                    .map(|u| {
                        state.effective_require_attention(
                            &env.config.paths.templates_dir,
                            u,
                            default_att,
                            model_loaded,
                        )
                    })
                    .unwrap_or(default_att && model_loaded);
                (all_enrolled, target_u, lv, p, att)
            } else {
                let own_users: Vec<String> = all_enrolled
                    .into_iter()
                    .filter(|u| passwd_uid(u) == Some(cred.uid))
                    .collect();
                let own_name = req_user
                    .as_deref()
                    .filter(|u| passwd_uid(u) == Some(cred.uid))
                    .or_else(|| own_users.first().map(|s| s.as_str()))
                    .map(str::to_string);
                let lv = own_name.as_deref().and_then(|u| state.last_verdict_for(u));
                let p = own_name
                    .as_deref()
                    .map(|u| state.is_user_paused(u))
                    .unwrap_or(false);
                let att = own_name
                    .as_deref()
                    .map(|u| {
                        state.effective_require_attention(
                            &env.config.paths.templates_dir,
                            u,
                            default_att,
                            model_loaded,
                        )
                    })
                    .unwrap_or(default_att && model_loaded);
                (own_users, own_name, lv, p, att)
            };

        let ir_available = detect_ir_camera_available(&env.config.camera);
        let configured_modality = env.config.camera.modality.as_str();
        let ir_enabled = state.effective_ir_enabled(
            &env.config.paths.templates_dir,
            target_user_opt.as_deref(),
            env.config.camera.modality,
        );
        let camera_modality = state.resolved_active_camera_modality_str(
            &env.config.paths.templates_dir,
            target_user_opt.as_deref(),
            env.config.camera.modality,
            ir_available,
            env.engine.has_ir_pad_models(),
        );
        let ir_emitter_off = state.is_ir_emitter_off();
        let template_modality = target_user_opt.as_deref().and_then(|u| {
            template_modality_for_user(
                &env.config.paths.templates_dir,
                &env.master_key,
                u,
                &env.config.recognition.model_sha256,
            )
        });

        let resp = ok_json(serde_json::json!({
            "state": state.camera_state_name(),
            "locked": state.is_locked(),
            "display_ready": state.any_display_ready(),
            "enrolled_users": visible_users,
            "paused": paused,
            "require_attention": require_attention,
            "attention_model_loaded": model_loaded,
            "camera_modality": camera_modality,
            "configured_modality": configured_modality,
            "ir_available": ir_available,
            "ir_enabled": ir_enabled,
            "ir_experimental": true,
            "ir_emitter_off": ir_emitter_off,
            "template_modality": template_modality,
            "prewarm_enabled": env.config.prewarm.enabled,
            "prewarm_ttl_ms": env.config.prewarm.ttl_ms,
            "flash_mode": env.config.flash.mode,
            "pad_models": env.config.pad.models.len(),
            "pad_threshold": env.config.pad.threshold,
            "execution_provider": env.config.security.execution_provider,
            "device": env.config.security.device,
            "key_storage": env.key_storage,
            "pam": detect_pam_status(),
            "last_verdict": last_verdict,
        }));
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    if req.verb == "set_ir" {
        let payload: SetIrPayload = match serde_json::from_value(req.payload) {
            Ok(p) => p,
            Err(_) => {
                write_line_and_flush(&mut stream, &error_json("invalid_payload")).await;
                return;
            }
        };
        if validate_username(&payload.user).is_err() {
            write_line_and_flush(&mut stream, &error_json("invalid_username")).await;
            return;
        }
        let allowed = cred.uid == 0 || passwd_uid(&payload.user) == Some(cred.uid);
        if !allowed {
            warn!(
                peer_uid = cred.uid,
                target_user = %payload.user,
                "auth.sock set_ir permission_denied"
            );
            write_line_and_flush(&mut stream, &error_json("permission_denied")).await;
            return;
        }
        let env = state.env();
        if let Err(e) = state.set_user_ir(
            &env.config.paths.templates_dir,
            &payload.user,
            payload.use_ir,
        ) {
            error!(
                user = %payload.user,
                error = %e,
                "failed to persist per-user IR preference"
            );
            write_line_and_flush(&mut stream, &error_json("io_error")).await;
            return;
        }
        let ir_available = detect_ir_camera_available(&env.config.camera);
        let ir_enabled = state.effective_ir_enabled(
            &env.config.paths.templates_dir,
            Some(&payload.user),
            env.config.camera.modality,
        );
        let camera_modality = state.resolved_active_camera_modality_str(
            &env.config.paths.templates_dir,
            Some(&payload.user),
            env.config.camera.modality,
            ir_available,
            env.engine.has_ir_pad_models(),
        );
        info!(
            user = %payload.user,
            use_ir = payload.use_ir,
            camera_modality,
            ir_available,
            "updated per-user IR camera preference"
        );
        let resp = ok_json(serde_json::json!({
            "user": payload.user,
            "use_ir": payload.use_ir,
            "ir_enabled": ir_enabled,
            "ir_available": ir_available,
            "camera_modality": camera_modality,
            "ir_experimental": true,
        }));
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    if req.verb == "set_attention" {
        let payload: SetAttentionPayload = match serde_json::from_value(req.payload) {
            Ok(p) => p,
            Err(_) => {
                write_line_and_flush(&mut stream, &error_json("invalid_payload")).await;
                return;
            }
        };
        if validate_username(&payload.user).is_err() {
            write_line_and_flush(&mut stream, &error_json("invalid_username")).await;
            return;
        }
        let allowed = cred.uid == 0 || passwd_uid(&payload.user) == Some(cred.uid);
        if !allowed {
            warn!(
                peer_uid = cred.uid,
                target_user = %payload.user,
                "auth.sock set_attention permission_denied"
            );
            write_line_and_flush(&mut stream, &error_json("permission_denied")).await;
            return;
        }
        let env = state.env();
        if payload.require_attention && !env.engine.has_attention_model() {
            write_line_and_flush(&mut stream, &error_json("attention_model_unavailable")).await;
            return;
        }
        if let Err(e) = state.set_user_attention(
            &env.config.paths.templates_dir,
            &payload.user,
            payload.require_attention,
        ) {
            error!(
                user = %payload.user,
                error = %e,
                "failed to persist per-user attention preference"
            );
            write_line_and_flush(&mut stream, &error_json("io_error")).await;
            return;
        }
        info!(
            user = %payload.user,
            require_attention = payload.require_attention,
            "updated per-user attention preference"
        );
        let resp = ok_json(serde_json::json!({
            "user": payload.user,
            "require_attention": payload.require_attention,
        }));
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    if req.verb == "set_paused" {
        let user = req
            .payload
            .get("user")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let paused = req
            .payload
            .get("paused")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if validate_username(&user).is_err() {
            write_line_and_flush(&mut stream, &error_json("invalid_username")).await;
            return;
        }
        let allowed = cred.uid == 0 || passwd_uid(&user) == Some(cred.uid);
        if !allowed {
            warn!(peer_uid = cred.uid, target_user = %user, "auth.sock set_paused permission_denied");
            write_line_and_flush(&mut stream, &error_json("permission_denied")).await;
            return;
        }
        state.set_user_paused(&user, paused);
        if paused {
            state.teardown_prewarm();
        }
        info!(user = %user, paused, "updated per-user pause state");
        let resp = ok_json(serde_json::json!({
            "user": user,
            "paused": paused,
        }));
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    if req.verb != "authenticate" {
        write_line_and_flush(&mut stream, &error_json("unsupported_verb")).await;
        return;
    }

    let payload: AuthPayload = match serde_json::from_value(req.payload) {
        Ok(p) => p,
        Err(_) => {
            write_line_and_flush(&mut stream, &error_json("invalid_payload")).await;
            return;
        }
    };

    let t_start = Instant::now();
    let env = state.env();

    if validate_username(&payload.user).is_err() {
        let resp = auth_fail_json(
            "permission_denied",
            &payload.user,
            None,
            None,
            None,
            0,
            Some("invalid username".to_string()),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    let target_uid = passwd_uid(&payload.user);

    // SO_PEERCRED authorization
    if cred.uid != 0 {
        let same_user = target_uid == Some(cred.uid);
        let svc_allowed = env
            .config
            .security
            .allowed_user_services
            .iter()
            .any(|s| s == &payload.service);
        if !same_user || !svc_allowed {
            warn!(
                peer_uid = cred.uid,
                target_user = %payload.user,
                service = %payload.service,
                "auth.sock permission_denied for unprivileged peer"
            );
            let resp = auth_fail_json(
                "permission_denied",
                &payload.user,
                None,
                None,
                None,
                t_start.elapsed().as_millis() as u64,
                Some("unauthorized user or service".to_string()),
            );
            write_line_and_flush(&mut stream, &resp).await;
            return;
        }
    } else {
        let svc_allowed = env
            .config
            .security
            .allowed_root_services
            .iter()
            .any(|s| s == &payload.service);
        if !svc_allowed {
            warn!(
                service = %payload.service,
                "auth.sock permission_denied for root service"
            );
            let resp = auth_fail_json(
                "permission_denied",
                &payload.user,
                None,
                None,
                None,
                t_start.elapsed().as_millis() as u64,
                Some("service not in allowed_root_services".to_string()),
            );
            write_line_and_flush(&mut stream, &resp).await;
            return;
        }
    }

    // Respect per-user pause toggle before touching camera
    if state::is_lid_closed() {
        info!(user = %payload.user, "skipping authentication while laptop lid is closed");
        let resp = auth_fail_json(
            "lid_closed",
            &payload.user,
            None,
            None,
            None,
            t_start.elapsed().as_millis() as u64,
            Some("laptop lid is closed".to_string()),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    if state.is_user_paused(&payload.user) {
        info!(user = %payload.user, "face unlock paused for user; skipping camera");
        let resp = auth_fail_json(
            "paused",
            &payload.user,
            None,
            None,
            Some(0),
            t_start.elapsed().as_millis() as u64,
            Some("face unlock is paused".to_string()),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    // Consume skip_next_auth before touching camera
    if state.take_skip_next_auth(&payload.user) {
        info!(user = %payload.user, "skip_next_auth active; returning no_face without opening camera");
        let resp = auth_fail_json(
            "no_face",
            &payload.user,
            None,
            None,
            Some(0),
            t_start.elapsed().as_millis() as u64,
            Some("skipped by skip_next_auth".to_string()),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    // Check per-user lockout
    if let Some(rem_secs) = state.check_lockout(&payload.user) {
        state.broadcast_ui_failed_or_locked(&payload.user, target_uid);
        let resp = auth_fail_json(
            "locked_out",
            &payload.user,
            None,
            None,
            Some(0),
            t_start.elapsed().as_millis() as u64,
            Some(format!("locked out for {rem_secs}s")),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    // Load enrolled template using cached ZeroizingKey
    let template = match load_template(
        &env.config.paths.templates_dir,
        &env.master_key,
        &payload.user,
        &env.config.recognition.model_sha256,
    ) {
        Ok(t) => t,
        Err(StoreError::TemplateNotFound(_)) => {
            let resp = auth_fail_json(
                "no_face",
                &payload.user,
                None,
                None,
                Some(0),
                t_start.elapsed().as_millis() as u64,
                Some("user has no enrolled face template".to_string()),
            );
            write_line_and_flush(&mut stream, &resp).await;
            return;
        }
        Err(e) => {
            warn!(user = %payload.user, error = %e, "template load error");
            let resp = auth_fail_json(
                "device_error",
                &payload.user,
                None,
                None,
                None,
                t_start.elapsed().as_millis() as u64,
                Some(e.to_string()),
            );
            write_line_and_flush(&mut stream, &resp).await;
            return;
        }
    };

    // Serialize active camera scans
    let _scan_guard = state.scan_lock.lock().await;

    // Re-check skip_next_auth and lockout after waiting on scan_lock
    if state.take_skip_next_auth(&payload.user) {
        let resp = auth_fail_json(
            "no_face",
            &payload.user,
            None,
            None,
            Some(0),
            t_start.elapsed().as_millis() as u64,
            Some("skipped by skip_next_auth".to_string()),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }
    if let Some(rem_secs) = state.check_lockout(&payload.user) {
        state.broadcast_ui_failed_or_locked(&payload.user, target_uid);
        let resp = auth_fail_json(
            "locked_out",
            &payload.user,
            None,
            None,
            Some(0),
            t_start.elapsed().as_millis() as u64,
            Some(format!("locked out for {rem_secs}s")),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    }

    // Resolve active screen-flash UI subscriber & display_ready gate
    let flash_conn_id: Option<u64> = match env.config.flash.mode {
        FlashMode::Off => None,
        FlashMode::Auto if !payload.flash_capable => None,
        mode => {
            let (any_attached, mut ready_conn) =
                state.find_attached_ui_client(&payload.user, target_uid);
            if mode == FlashMode::Auto && !any_attached {
                None
            } else {
                if ready_conn.is_none() && env.config.flash.ready_wait_ms > 0 {
                    let deadline = tokio::time::Instant::now()
                        + Duration::from_millis(env.config.flash.ready_wait_ms);
                    loop {
                        let notified = state.display_ready_notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();

                        let (_, rc) = state.find_attached_ui_client(&payload.user, target_uid);
                        if rc.is_some() {
                            ready_conn = rc;
                            break;
                        }
                        let now = tokio::time::Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let _ = tokio::time::timeout_at(deadline, notified).await;
                    }
                }
                if ready_conn.is_none() && mode == FlashMode::Required {
                    let resp = auth_fail_json(
                        "flash_failed",
                        &payload.user,
                        None,
                        None,
                        Some(0),
                        t_start.elapsed().as_millis() as u64,
                        Some("ui.sock display_ready is false".to_string()),
                    );
                    write_line_and_flush(&mut stream, &resp).await;
                    return;
                }
                ready_conn
            }
        }
    };

    // Back off on rapid repeated lock-screen retry loops (e.g. Omarchy shell's 250ms retry)
    // so a failing camera or persistent spoof does not thrash MIPI/SoftISP hardware continuously.
    let is_test_service =
        payload.service == "miru-test" || payload.service == "faceunlock-test";
    if !is_test_service && let Some(backoff) = state.rapid_retry_backoff(&payload.user) {
        info!(
            user = %payload.user,
            service = %payload.service,
            backoff_ms = backoff.as_millis() as u64,
            "backing off rapid repeated authentication retry"
        );
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = wait_client_disconnect(&stream) => {
                return;
            }
        }
    }

    let effective_require_attention = state.effective_require_attention(
        &env.config.paths.templates_dir,
        &payload.user,
        env.config.recognition.require_attention,
        env.engine.has_attention_model(),
    );
    let eff_modality = state.effective_camera_modality(
        &env.config.paths.templates_dir,
        Some(&payload.user),
        env.config.camera.modality,
    );
    let ir_avail = detect_ir_camera_available(&env.config.camera);
    let has_ir_pad = env.engine.has_ir_pad_models();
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
            if ir_avail && has_ir_pad {
                attempt_cfgs.push(camera_config_for_auto_ir_probe(&env.config.camera));
            }
            let mut rgb_cfg = env.config.camera.clone();
            rgb_cfg.modality = CameraModality::Rgb;
            attempt_cfgs.push(rgb_cfg);
        }
    }

    type ScanRunResult = Result<
        Result<ScanDecision, face_core::pipeline::PipelineError>,
        tokio::task::JoinError,
    >;
    let mut cam_open_ms = 0u64;
    let mut was_prewarmed = false;
    let mut final_scan: Option<(ScanRunResult, ScanTiming)> = None;
    let mut last_open_err: Option<face_core::capture::CaptureError> = None;

    for (attempt_idx, cam_cfg) in attempt_cfgs.iter().enumerate() {
        let has_fallback = attempt_idx + 1 < attempt_cfgs.len();
        let t_cam = Instant::now();
        let (mut camera, prewarmed) = match state.acquire_camera_for_scan(cam_cfg).await {
            Ok(res) => res,
            Err(e) => {
                if has_fallback && !is_fail_closed_pin_error(&e) {
                    warn!(
                        user = %payload.user,
                        error = %e,
                        "auto IR camera open failed; falling back to RGB"
                    );
                    last_open_err = Some(e);
                    continue;
                }
                last_open_err = Some(e);
                break;
            }
        };
        cam_open_ms = cam_open_ms.saturating_add(t_cam.elapsed().as_millis() as u64);
        was_prewarmed = prewarmed;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut active = state.active_scan.lock().expect("active_scan mutex poisoned");
            *active = Some(ActiveScan {
                user: payload.user.clone(),
                started_while_locked: state.is_locked(),
                cancel_flag: cancel_flag.clone(),
                current_detail: std::sync::Mutex::new("verifying".to_string()),
            });
        }
        let _cleanup = ScanCleanupGuard {
            state: state.clone(),
        };

        state.broadcast_ui_state_detail(&payload.user, target_uid, "scanning", Some("verifying"));

        let challenge_id = state.next_challenge_id.fetch_add(1, Ordering::Relaxed);
        let flash_active = flash_conn_id.is_some();
        let state_clone = state.clone();
        let state_progress = state.clone();
        let user_progress = payload.user.clone();
        let env_clone = env.clone();
        let template_clone = template.clone();
        let cancel_clone = cancel_flag.clone();
        let state_finish = state.clone();

        let mut scan_handle = tokio::task::spawn_blocking(move || {
            let mut coord_opt = flash_conn_id.map(|conn_id| DaemonFlashCoordinator {
                state: state_clone,
                conn_id,
            });
            let coord_dyn: Option<&mut dyn FlashCoordinator> = match coord_opt.as_mut() {
                Some(c) => Some(c),
                None => None,
            };
            let mut progress_cb = |prog: ScanProgress| {
                let detail = prog.detail_str();
                state_progress.update_active_scan_detail(&user_progress, detail);
                state_progress.broadcast_ui_state_detail(
                    &user_progress,
                    target_uid,
                    "scanning",
                    Some(detail),
                );
            };
            let mut timing = ScanTiming::default();
            let decision = run_verification_scan_timed(
                &mut camera,
                &env_clone.engine,
                &env_clone.config,
                &template_clone,
                challenge_id,
                flash_active,
                coord_dyn,
                Some(cancel_clone.as_ref()),
                Some(effective_require_attention),
                Some(&mut progress_cb),
                &mut timing,
            );
            // Preserve already-warmed camera across transient cancelled wake probes while locked;
            // for all other outcomes, synchronously execute VIDIOC_STREAMOFF + close(fd) (LED off).
            if matches!(decision, Ok(ScanDecision::Cancelled { .. })) {
                let _ = state_finish.return_prewarm_from_cancelled_scan(camera);
            } else {
                camera.close();
            }
            (decision, timing)
        });

        let scan_res = tokio::select! {
            res = &mut scan_handle => res,
            _ = wait_client_disconnect(&stream) => {
                warn!(user = %payload.user, "auth.sock client disconnected during scan; cancelling");
                cancel_flag.store(true, Ordering::Relaxed);
                scan_handle.await
            }
        };
        drop(_cleanup);

        let (scan_decision_res, timing) = match scan_res {
            Ok((dec, t)) => (Ok(dec), t),
            Err(e) => (Err(e), ScanTiming::default()),
        };

        if let Ok(Ok(ScanDecision::IrEmitterOff { .. })) = &scan_decision_res {
            state.set_ir_emitter_off(true);
            if has_fallback {
                warn!(
                    user = %payload.user,
                    "IR frames appear pitch black (IR emitter off — try linux-enable-ir-emitter); falling back to RGB"
                );
                continue;
            }
        } else if timing.modality.is_some_and(|m| m.is_ir()) {
            state.set_ir_emitter_off(false);
        }

        final_scan = Some((scan_decision_res, timing));
        break;
    }

    let Some((scan_decision_res, timing)) = final_scan else {
        let e = last_open_err.expect("at least one attempt error when final_scan is None");
        if !is_test_service {
            state.record_rapid_failure(&payload.user);
        }
        warn!(error = %e, "failed to acquire camera for authentication");
        let resp = auth_fail_json(
            "device_error",
            &payload.user,
            None,
            None,
            None,
            t_start.elapsed().as_millis() as u64,
            Some(e.to_string()),
        );
        write_line_and_flush(&mut stream, &resp).await;
        return;
    };

    let latency_ms = t_start.elapsed().as_millis() as u64;
    let f1_cap_ms = timing.f1_cap_ms;
    let camera_ms = cam_open_ms.saturating_add(f1_cap_ms);
    let inf_ms = timing.total_inf_ms;
    let fast_confirm = timing.fast_confirm_used;
    let stale_dropped = timing.stale_dropped;
    let att_short_circuits = timing.att_short_circuits;
    let pad_short_circuits = timing.pad_short_circuits;
    let scan_frame_modality = timing.modality.unwrap_or(FrameModality::Rgb);
    let scan_modality_str = timing.modality.map(|m| m.as_str());
    let eff_pad_thr = env.engine.pad_threshold_for_modality(scan_frame_modality);

    let resp_json = match scan_decision_res {
        Ok(Ok(decision)) => match decision {
            ScanDecision::Unlocked {
                similarity,
                pad_score,
                flash_verified,
                frames,
            } => {
                state.record_auth_success(&payload.user);
                state.reset_rapid_failures(&payload.user);
                state.record_verdict(
                    &payload.user,
                    "unlocked",
                    Some(similarity),
                    Some(pad_score),
                    latency_ms,
                    Some(camera_ms),
                    Some(inf_ms),
                    scan_modality_str,
                );
                state.broadcast_ui_state(&payload.user, target_uid, "unlocked");
                info!(
                    user = %payload.user,
                    similarity,
                    pad_score,
                    flash_verified,
                    frames,
                    modality = ?scan_modality_str,
                    was_prewarmed,
                    fast_confirm,
                    stale_dropped,
                    att_short_circuits,
                    pad_short_circuits,
                    cam_open_ms,
                    f1_cap_ms,
                    inf_ms,
                    latency_ms,
                    "authentication unlocked"
                );
                ok_json(AuthSuccessPayload {
                    outcome: "unlocked",
                    user: payload.user.clone(),
                    similarity,
                    pad_score,
                    flash_verified,
                    frames,
                    latency_ms,
                    camera_ms: Some(camera_ms),
                    inference_ms: Some(inf_ms),
                    modality: scan_modality_str.map(str::to_string),
                })
            }
            ScanDecision::NoMatch {
                best_similarity,
                pad_score,
                frames,
            } => {
                info!(
                    user = %payload.user,
                    best_similarity,
                    pad_score,
                    frames,
                    modality = ?scan_modality_str,
                    was_prewarmed,
                    cam_open_ms,
                    f1_cap_ms,
                    inf_ms,
                    latency_ms,
                    "authentication no_match"
                );
                state.record_auth_face_failure(
                    &payload.user,
                    env.config.security.max_failures,
                    env.config.security.lockout_seconds,
                );
                state.record_verdict(
                    &payload.user,
                    "no_match",
                    Some(best_similarity),
                    Some(pad_score),
                    latency_ms,
                    Some(camera_ms),
                    Some(inf_ms),
                    scan_modality_str,
                );
                state.broadcast_ui_failed_or_locked(&payload.user, target_uid);
                if !is_test_service {
                    state.record_rapid_failure(&payload.user);
                }
                auth_fail_json_full(
                    "no_match",
                    &payload.user,
                    Some(best_similarity),
                    Some(pad_score),
                    Some(eff_pad_thr),
                    Some(frames),
                    latency_ms,
                    Some("face embedding did not match template".to_string()),
                    scan_modality_str.map(str::to_string),
                )
            }
            ScanDecision::SpoofDenied { pad_score, frames } => {
                info!(
                    user = %payload.user,
                    pad_score,
                    pad_threshold = eff_pad_thr,
                    frames,
                    modality = ?scan_modality_str,
                    latency_ms,
                    "authentication spoof_denied"
                );
                state.record_auth_face_failure(
                    &payload.user,
                    env.config.security.max_failures,
                    env.config.security.lockout_seconds,
                );
                if !is_test_service {
                    state.record_rapid_failure(&payload.user);
                }
                state.record_verdict(
                    &payload.user,
                    "spoof_denied",
                    None,
                    Some(pad_score),
                    latency_ms,
                    Some(camera_ms),
                    Some(inf_ms),
                    scan_modality_str,
                );
                state.broadcast_ui_failed_or_locked(&payload.user, target_uid);
                auth_fail_json_full(
                    "spoof_denied",
                    &payload.user,
                    None,
                    Some(pad_score),
                    Some(eff_pad_thr),
                    Some(frames),
                    latency_ms,
                    Some(format!(
                        "presentation attack detected (pad_score={pad_score:.4} < threshold={eff_pad_thr:.4})"
                    )),
                    scan_modality_str.map(str::to_string),
                )
            }
            ScanDecision::AttentionFailed { reason, frames } => {
                info!(
                    user = %payload.user,
                    reason = %reason,
                    frames,
                    modality = ?scan_modality_str,
                    latency_ms,
                    "authentication no_attention"
                );
                if !is_test_service {
                    state.record_rapid_failure(&payload.user);
                }
                state.record_verdict(
                    &payload.user,
                    "no_attention",
                    None,
                    None,
                    latency_ms,
                    Some(camera_ms),
                    Some(inf_ms),
                    scan_modality_str,
                );
                state.broadcast_ui_state(&payload.user, target_uid, "idle");
                auth_fail_json_full(
                    "no_attention",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some(reason),
                    scan_modality_str.map(str::to_string),
                )
            }
            ScanDecision::IrEmitterOff { frames } => {
                state.set_ir_emitter_off(true);
                warn!(
                    user = %payload.user,
                    frames,
                    latency_ms,
                    "authentication failed: ir_emitter_off (try linux-enable-ir-emitter)"
                );
                if !is_test_service {
                    state.record_rapid_failure(&payload.user);
                }
                state.record_verdict(
                    &payload.user,
                    "ir_emitter_off",
                    None,
                    None,
                    latency_ms,
                    Some(camera_ms),
                    Some(inf_ms),
                    Some("ir"),
                );
                state.broadcast_ui_state(&payload.user, target_uid, "failed");
                auth_fail_json_full(
                    "ir_emitter_off",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some(
                        "IR camera frames are pitch black (IR emitter off — configure linux-enable-ir-emitter or run `miru ir off`)"
                            .to_string(),
                    ),
                    Some("ir".to_string()),
                )
            }
            ScanDecision::ModalityMismatch {
                template_modality,
                active_modality,
                frames,
            } => {
                let reason = if active_modality == "ir" {
                    format!(
                        "enrolled with {template_modality} camera, active camera is {active_modality} — re-enroll or run `miru ir off`"
                    )
                } else {
                    format!(
                        "enrolled with {template_modality} camera, active camera is {active_modality} — re-enroll or run `miru ir on`"
                    )
                };
                warn!(
                    user = %payload.user,
                    template_modality = %template_modality,
                    active_modality = %active_modality,
                    frames,
                    latency_ms,
                    "authentication modality_mismatch"
                );
                state.record_verdict(
                    &payload.user,
                    "modality_mismatch",
                    None,
                    None,
                    latency_ms,
                    Some(camera_ms),
                    Some(inf_ms),
                    Some(&active_modality),
                );
                state.broadcast_ui_state(&payload.user, target_uid, "failed");
                auth_fail_json_full(
                    "modality_mismatch",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some(reason),
                    Some(active_modality),
                )
            }
            ScanDecision::FlashFailed { reason, frames } => {
                info!(
                    user = %payload.user,
                    reason = %reason,
                    frames,
                    latency_ms,
                    "authentication flash_failed"
                );
                state.record_auth_face_failure(
                    &payload.user,
                    env.config.security.max_failures,
                    env.config.security.lockout_seconds,
                );
                state.broadcast_ui_failed_or_locked(&payload.user, target_uid);
                auth_fail_json_full(
                    "flash_failed",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some(reason),
                    scan_modality_str.map(str::to_string),
                )
            }
            ScanDecision::TimedOut { frames } => {
                info!(
                    user = %payload.user,
                    frames,
                    latency_ms,
                    "authentication timed_out"
                );
                state.record_auth_face_failure(
                    &payload.user,
                    env.config.security.max_failures,
                    env.config.security.lockout_seconds,
                );
                state.broadcast_ui_failed_or_locked(&payload.user, target_uid);
                auth_fail_json_full(
                    "timed_out",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some("scan timed out".to_string()),
                    scan_modality_str.map(str::to_string),
                )
            }
            ScanDecision::NoFace { frames } => {
                if !is_test_service {
                    state.record_rapid_failure(&payload.user);
                }
                state.broadcast_ui_state(&payload.user, target_uid, "idle");
                auth_fail_json_full(
                    "no_face",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some("no face detected".to_string()),
                    scan_modality_str.map(str::to_string),
                )
            }
            ScanDecision::Cancelled { frames } => {
                state.broadcast_ui_state(&payload.user, target_uid, "idle");
                auth_fail_json_full(
                    "no_face",
                    &payload.user,
                    None,
                    None,
                    None,
                    Some(frames),
                    latency_ms,
                    Some("cancelled".to_string()),
                    scan_modality_str.map(str::to_string),
                )
            }
        },
        Ok(Err(e)) => {
            state.broadcast_ui_state(&payload.user, target_uid, "failed");
            auth_fail_json(
                "device_error",
                &payload.user,
                None,
                None,
                None,
                latency_ms,
                Some(e.to_string()),
            )
        }
        Err(_) => {
            state.broadcast_ui_state(&payload.user, target_uid, "failed");
            auth_fail_json(
                "device_error",
                &payload.user,
                None,
                None,
                None,
                latency_ms,
                Some("scan worker panicked".to_string()),
            )
        }
    };

    write_line_and_flush(&mut stream, &resp_json).await;
}

async fn handle_ctl_conn(mut stream: UnixStream, state: Arc<DaemonState>) {
    let cred = match get_peer_cred(&stream) {
        Ok(c) => c,
        Err(_) => return,
    };
    if !ctl_peer_allowed(cred) {
        warn!(peer_uid = cred.uid, "ctl.sock permission_denied");
        write_line_and_flush(&mut stream, &error_json("permission_denied")).await;
        return;
    }

    let line = {
        let mut reader = BoundedLineReader::new(&mut stream);
        match reader.read_line(Some(LINE_READ_TIMEOUT), None).await {
            Ok(Some(l)) if !l.trim().is_empty() => l,
            Err(LineReadError::TooLarge) => {
                write_line_and_flush(&mut stream, &error_json("line_too_large")).await;
                return;
            }
            _ => {
                write_line_and_flush(&mut stream, &error_json("invalid_request")).await;
                return;
            }
        }
    };

    let req: SocketRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(_) => {
            write_line_and_flush(&mut stream, &error_json("invalid_json")).await;
            return;
        }
    };

    if req.verb == "enroll_guided" {
        let payload: guided_enroll::GuidedEnrollPayload = match serde_json::from_value(req.payload)
        {
            Ok(p) => p,
            Err(_) => {
                write_line_and_flush(&mut stream, &error_json("invalid_payload")).await;
                return;
            }
        };
        guided_enroll::handle_enroll_guided(stream, state, payload).await;
        return;
    }

    let resp = match req.verb.as_str() {
        "prewarm" => {
            let payload: PrewarmPayload =
                serde_json::from_value(req.payload).unwrap_or(PrewarmPayload { reason: None });
            info!(reason = ?payload.reason, "ctl.sock prewarm requested");
            match state.try_prewarm().await {
                Ok(ttl_ms) => ok_json(serde_json::json!({
                    "state": "prewarmed",
                    "ttl_ms": ttl_ms,
                })),
                Err(err) => error_json(err),
            }
        }
        "status" => {
            let env = state.env();
            let enrolled =
                list_enrolled_users(&env.config.paths.templates_dir).unwrap_or_default();
            let first_user = enrolled.first().map(|s| s.as_str());
            let ir_available = detect_ir_camera_available(&env.config.camera);
            let ir_enabled = state.effective_ir_enabled(
                &env.config.paths.templates_dir,
                first_user,
                env.config.camera.modality,
            );
            let camera_modality = state.resolved_active_camera_modality_str(
                &env.config.paths.templates_dir,
                first_user,
                env.config.camera.modality,
                ir_available,
                env.engine.has_ir_pad_models(),
            );
            let template_modality = first_user.and_then(|u| {
                template_modality_for_user(
                    &env.config.paths.templates_dir,
                    &env.master_key,
                    u,
                    &env.config.recognition.model_sha256,
                )
            });
            ok_json(serde_json::json!({
                "state": state.camera_state_name(),
                "locked": state.is_locked(),
                "display_ready": state.any_display_ready(),
                "enrolled_users": enrolled,
                "camera_modality": camera_modality,
                "configured_modality": env.config.camera.modality.as_str(),
                "ir_available": ir_available,
                "ir_enabled": ir_enabled,
                "ir_experimental": true,
                "ir_emitter_off": state.is_ir_emitter_off(),
                "template_modality": template_modality,
                "prewarm_enabled": env.config.prewarm.enabled,
                "prewarm_ttl_ms": env.config.prewarm.ttl_ms,
                "flash_mode": env.config.flash.mode,
                "require_attention": env.config.recognition.require_attention && env.engine.has_attention_model(),
                "attention_model_loaded": env.engine.has_attention_model(),
                "execution_provider": env.config.security.execution_provider,
                "device": env.config.security.device,
                "key_storage": env.key_storage,
                "model_sha256": env.config.recognition.model_sha256,
            }))
        }
        "list" => {
            let env = state.env();
            match list_enrolled_users(&env.config.paths.templates_dir) {
                Ok(users) => ok_json(serde_json::json!({ "users": users })),
                Err(e) => error_json(&e.to_string()),
            }
        }
        "delete" => {
            let payload: UserPayload = match serde_json::from_value(req.payload) {
                Ok(p) => p,
                Err(_) => {
                    write_line_and_flush(&mut stream, &error_json("invalid_payload")).await;
                    return;
                }
            };
            let env = state.env();
            match delete_template(&env.config.paths.templates_dir, &payload.user) {
                Ok(()) => ok_json(serde_json::json!({ "deleted": payload.user })),
                Err(StoreError::TemplateNotFound(_)) => error_json("template_not_found"),
                Err(e) => error_json(&e.to_string()),
            }
        }
        "enroll" => {
            let payload: EnrollPayload = match serde_json::from_value(req.payload) {
                Ok(p) => p,
                Err(_) => {
                    write_line_and_flush(&mut stream, &error_json("invalid_payload")).await;
                    return;
                }
            };
            if validate_username(&payload.user).is_err() {
                write_line_and_flush(&mut stream, &error_json("invalid_username")).await;
                return;
            }
            let captures = payload.captures.clamp(1, 20);
            let env = state.env();
            let master_key = env.master_key.clone();

            let _scan_guard = state.scan_lock.lock().await;
            let eff_modality = state.effective_camera_modality(
                &env.config.paths.templates_dir,
                Some(&payload.user),
                env.config.camera.modality,
            );
            let ir_avail = detect_ir_camera_available(&env.config.camera);
            let has_ir_pad = env.engine.has_ir_pad_models();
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
                    if ir_avail && has_ir_pad {
                        attempt_cfgs.push(camera_config_for_auto_ir_probe(&env.config.camera));
                    }
                    let mut rgb_cfg = env.config.camera.clone();
                    rgb_cfg.modality = CameraModality::Rgb;
                    attempt_cfgs.push(rgb_cfg);
                }
            }

            let mut enroll_outcome: Result<(usize, PathBuf, Option<f32>, f32, String), String> =
                Err("device_error: no camera attempts configured".to_string());
            for (attempt_idx, cam_cfg) in attempt_cfgs.iter().enumerate() {
                let has_fallback = attempt_idx + 1 < attempt_cfgs.len();
                let (mut cam, _) = match state.acquire_camera_for_scan(cam_cfg).await {
                    Ok(c) => c,
                    Err(e) => {
                        if has_fallback && !is_fail_closed_pin_error(&e) {
                            warn!(error = %e, "enroll auto IR open failed; falling back to RGB");
                            continue;
                        }
                        enroll_outcome = Err(format!("device_error: {e}"));
                        break;
                    }
                };
                let _cleanup = ScanCleanupGuard {
                    state: state.clone(),
                };
                let env_clone = env.clone();
                let cap_res = tokio::task::spawn_blocking(move || {
                    let r = capture_enrollment_embeddings_with_diag(
                        &mut cam,
                        &env_clone.engine,
                        captures,
                        15_000,
                    );
                    cam.close();
                    r
                })
                .await;
                drop(_cleanup);

                let diag = match cap_res {
                    Ok(Ok(d)) => d,
                    Ok(Err(e)) => {
                        enroll_outcome = Err(format!("device_error: {e}"));
                        break;
                    }
                    Err(_) => {
                        enroll_outcome = Err("enroll_worker_panicked".to_string());
                        break;
                    }
                };

                if diag.ir_emitter_off {
                    state.set_ir_emitter_off(true);
                    if has_fallback {
                        warn!(
                            user = %payload.user,
                            "enroll IR frames pitch black (emitter off); falling back to RGB"
                        );
                        continue;
                    }
                    enroll_outcome = Err(
                        "ir_emitter_off: IR camera frames are dark — configure linux-enable-ir-emitter or run `miru ir off`"
                            .to_string(),
                    );
                    break;
                }
                if diag.modality.is_ir() {
                    state.set_ir_emitter_off(false);
                }

                if diag.embeddings.is_empty() {
                    if diag.faces_seen > 0 {
                        let best = diag.best_pad_score.unwrap_or(f32::NEG_INFINITY);
                        enroll_outcome = Err(format!(
                            "low_liveness: detected {} face(s) but none passed anti-spoofing (best pad_score={:.2} < threshold={:.2}); lighting may be too dim or backlit — add light in front of you",
                            diag.faces_seen, best, diag.pad_threshold
                        ));
                    } else {
                        enroll_outcome =
                            Err("no_face: failed to capture face embeddings".to_string());
                    }
                    break;
                }

                let tmpl_res = build_enrolled_template_with_modality(
                    &payload.user,
                    &env.config.recognition.model_sha256,
                    &diag.embeddings,
                    diag.modality.as_str(),
                )
                .map_err(|e| format!("enrollment_quality: {e}"))
                .and_then(|tmpl| {
                    let kept = tmpl.embeddings.len();
                    let mod_str = tmpl.normalized_modality().to_string();
                    let path = save_template(&env.config.paths.templates_dir, &master_key, &tmpl)
                        .map_err(|e| format!("store_error: {e}"))?;
                    Ok((kept, path, diag.best_pad_score, diag.pad_threshold, mod_str))
                });
                enroll_outcome = tmpl_res;
                break;
            }

            match enroll_outcome {
                Ok((kept, path, best_pad_score, pad_threshold, modality)) => {
                    ok_json(serde_json::json!({
                        "user": payload.user,
                        "captures": kept,
                        "modality": modality,
                        "path": path.display().to_string(),
                        "best_pad_score": best_pad_score,
                        "pad_threshold": pad_threshold,
                    }))
                }
                Err(e) => error_json(&e),
            }
        }
        "reload" => {
            let cfg_path = state.config_path.clone();
            let reload_res = tokio::task::spawn_blocking(move || -> anyhow::Result<RuntimeEnv> {
                let cfg = FaceConfig::load(&cfg_path)?;
                let eng = InferenceEngine::from_config(&cfg)?;
                let loaded_key = ensure_master_key_with_policy(
                    &cfg.paths.master_key_path,
                    &cfg.paths.templates_dir,
                )?;
                Ok(RuntimeEnv {
                    config: cfg,
                    engine: Arc::new(eng),
                    master_key: loaded_key.key,
                    key_storage: loaded_key.storage,
                })
            })
            .await;
            match reload_res {
                Ok(Ok(new_env)) => {
                    let mut guard = state.runtime.write().expect("runtime rwlock poisoned");
                    *guard = Arc::new(new_env);
                    drop(guard);
                    state.set_ir_emitter_off(false);
                    state.teardown_prewarm();
                    info!("reloaded configuration and inference engine");
                    ok_json(serde_json::json!({ "reloaded": true }))
                }
                Ok(Err(e)) => error_json(&format!("reload_failed: {e}")),
                Err(_) => error_json("reload_worker_panicked"),
            }
        }
        _ => error_json("unsupported_verb"),
    };

    write_line_and_flush(&mut stream, &resp).await;
}

async fn handle_ui_conn(mut stream: UnixStream, state: Arc<DaemonState>) {
    let cred = match get_peer_cred(&stream) {
        Ok(c) => c,
        Err(_) => return,
    };
    if !is_ui_peer_allowed(cred) {
        warn!(peer_uid = cred.uid, "ui.sock permission_denied");
        write_line_and_flush(&mut stream, &error_json("permission_denied")).await;
        return;
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let conn_id = state.register_ui_client(cred.uid, tx.clone());
    let (read_half, mut write_half) = stream.into_split();

    let writer_task = tokio::spawn(async move {
        while let Some(mut line) = rx.recv().await {
            line.push('\n');
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if write_half.flush().await.is_err() {
                break;
            }
        }
    });

    let mut reader = BoundedLineReader::new(read_half);
    loop {
        let line = match reader.read_line(None, Some(LINE_READ_TIMEOUT)).await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(LineReadError::TooLarge) => {
                let _ = tx.send(error_json("line_too_large"));
                break;
            }
            Err(LineReadError::Timeout) | Err(LineReadError::InvalidUtf8) => {
                let _ = tx.send(error_json("invalid_request"));
                break;
            }
            Err(LineReadError::Io) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: SocketRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(_) => {
                let _ = tx.send(error_json("invalid_json"));
                continue;
            }
        };

        match req.verb.as_str() {
            "subscribe" => {
                let Ok(payload) = serde_json::from_value::<UserPayload>(req.payload) else {
                    let _ = tx.send(error_json("invalid_payload"));
                    continue;
                };
                if !ui_user_allowed(cred, &payload.user) {
                    let _ = tx.send(error_json("permission_denied"));
                    continue;
                }
                state.set_ui_subscribe(conn_id, payload.user.clone());
                let _ = tx.send(ok_json(serde_json::json!({ "subscribed": payload.user })));
                if let Some(detail) = state.active_scan_detail_for(&payload.user) {
                    let _ = tx.send(ui_state_event_detail("scanning", Some(&detail)));
                } else if let Some(rem_secs) = state.check_lockout(&payload.user) {
                    let detail = format!("locked_out:{rem_secs}");
                    let _ = tx.send(ui_state_event_detail("failed", Some(&detail)));
                }
            }
            "lock_state" => {
                let Ok(payload) = serde_json::from_value::<LockStatePayload>(req.payload) else {
                    let _ = tx.send(error_json("invalid_payload"));
                    continue;
                };
                state.set_ui_lock_state(conn_id, payload.locked);
                let _ = tx.send(ok_json(serde_json::json!({ "locked": payload.locked })));
                if payload.locked {
                    if let Some(sub_user) = state.ui_subscribed_user(conn_id) {
                        if let Some(rem_secs) = state.check_lockout(&sub_user) {
                            let detail = format!("locked_out:{rem_secs}");
                            let _ = tx.send(ui_state_event_detail("failed", Some(&detail)));
                        }
                    }
                }
            }
            "display_ready" => {
                let Ok(payload) = serde_json::from_value::<DisplayReadyPayload>(req.payload) else {
                    let _ = tx.send(error_json("invalid_payload"));
                    continue;
                };
                state.set_ui_display_ready(conn_id, payload.ready);
                let _ = tx.send(ok_json(serde_json::json!({ "ready": payload.ready })));
            }
            "prewarm" => {
                let payload: PrewarmPayload = serde_json::from_value(req.payload)
                    .unwrap_or(PrewarmPayload { reason: None });
                if let Some(sub_user) = state.ui_subscribed_user(conn_id) {
                    if state.is_user_paused(&sub_user) {
                        let _ = tx.send(error_json("paused"));
                        continue;
                    }
                    if state.check_lockout(&sub_user).is_some() {
                        let _ = tx.send(error_json("locked_out"));
                        continue;
                    }
                }
                if state.is_camera_idle() && !state::is_lid_closed() {
                    info!(reason = ?payload.reason, "ui.sock prewarm requested");
                }
                match state.try_prewarm().await {
                    Ok(ttl_ms) => {
                        let _ = tx.send(ok_json(serde_json::json!({
                            "state": "prewarmed",
                            "ttl_ms": ttl_ms,
                        })));
                    }
                    Err(err) => {
                        let _ = tx.send(error_json(err));
                    }
                }
            }
            "cancel_auth" => {
                let Ok(payload) = serde_json::from_value::<UserPayload>(req.payload) else {
                    let _ = tx.send(error_json("invalid_payload"));
                    continue;
                };
                if !ui_user_allowed(cred, &payload.user) {
                    let _ = tx.send(error_json("permission_denied"));
                    continue;
                }
                let cancelled = state.cancel_active_auth(&payload.user);
                let _ = tx.send(ok_json(serde_json::json!({ "cancelled": cancelled })));
            }
            "skip_next_auth" => {
                let Ok(payload) = serde_json::from_value::<SkipNextAuthPayload>(req.payload) else {
                    let _ = tx.send(error_json("invalid_payload"));
                    continue;
                };
                if !ui_user_allowed(cred, &payload.user) {
                    let _ = tx.send(error_json("permission_denied"));
                    continue;
                }
                state.set_skip_next_auth(payload.user, payload.ttl_ms);
                let _ = tx.send(ok_json(serde_json::json!({ "skipped_armed": true })));
            }
            "flash_ack" => {
                let t_ack_mono_ns = face_core::monotonic_ns();
                let Ok(payload) = serde_json::from_value::<FlashAckPayload>(req.payload) else {
                    let _ = tx.send(error_json("invalid_payload"));
                    continue;
                };
                match state.handle_flash_ack(
                    conn_id,
                    payload.challenge_id,
                    payload.step_idx,
                    t_ack_mono_ns,
                ) {
                    Ok(()) => {
                        let _ = tx.send(ok_json(serde_json::json!({
                            "challenge_id": payload.challenge_id,
                            "step_idx": payload.step_idx,
                        })));
                    }
                    Err(err) => {
                        let _ = tx.send(error_json(err));
                    }
                }
            }
            _ => {
                let _ = tx.send(error_json("unsupported_verb"));
            }
        }
    }

    state.remove_ui_client(conn_id);
    drop(tx);
    let _ = writer_task.await;
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,ort=warn")),
        )
        .init();

    let cli = Cli::parse();
    let config = FaceConfig::load(&cli.config)
        .with_context(|| format!("failed to load config {}", cli.config.display()))?;
    let engine = InferenceEngine::from_config(&config)
        .context("failed to initialize face-core InferenceEngine")?;
    let loaded_key = ensure_master_key_with_policy(
        &config.paths.master_key_path,
        &config.paths.templates_dir,
    )
    .context("failed to initialize master key storage")?;

    let sock_dir = config.paths.socket_dir.clone();
    fs::create_dir_all(&sock_dir)
        .with_context(|| format!("failed to create socket_dir {}", sock_dir.display()))?;
    fs::set_permissions(&sock_dir, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("failed to chmod 0755 {}", sock_dir.display()))?;

    let auth_path = sock_dir.join("auth.sock");
    let ctl_path = sock_dir.join("ctl.sock");
    let ui_path = sock_dir.join("ui.sock");

    let auth_listener = bind_unix_socket_atomic(&auth_path, 0o666)?;
    let ctl_listener = bind_unix_socket_atomic(&ctl_path, 0o600)?;
    let ui_listener = bind_unix_socket_atomic(&ui_path, 0o666)?;

    info!(
        auth_sock = %auth_path.display(),
        ctl_sock = %ctl_path.display(),
        ui_sock = %ui_path.display(),
        key_storage = %loaded_key.storage,
        "mirud listening"
    );

    let state = DaemonState::new(cli.config.clone(), config, engine, loaded_key);

    // Prewarm TTL & unlock-state reaper loop
    let reaper_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        loop {
            interval.tick().await;
            let st = reaper_state.clone();
            let _ = tokio::task::spawn_blocking(move || st.reap_expired_prewarm()).await;
        }
    });

    // Accept loops
    let auth_state = state.clone();
    tokio::spawn(async move {
        loop {
            match auth_listener.accept().await {
                Ok((stream, _)) => {
                    let st = auth_state.clone();
                    tokio::spawn(handle_auth_conn(stream, st));
                }
                Err(e) => warn!(error = %e, "auth.sock accept error"),
            }
        }
    });

    let ctl_state = state.clone();
    tokio::spawn(async move {
        loop {
            match ctl_listener.accept().await {
                Ok((stream, _)) => {
                    let st = ctl_state.clone();
                    tokio::spawn(handle_ctl_conn(stream, st));
                }
                Err(e) => warn!(error = %e, "ctl.sock accept error"),
            }
        }
    });

    let ui_state = state.clone();
    tokio::spawn(async move {
        loop {
            match ui_listener.accept().await {
                Ok((stream, _)) => {
                    let st = ui_state.clone();
                    tokio::spawn(handle_ui_conn(stream, st));
                }
                Err(e) => warn!(error = %e, "ui.sock accept error"),
            }
        }
    });

    // Notify systemd (Type=notify) only after all three sockets are bound and accepting.
    sd_notify("READY=1");

    // Wait for SIGINT / SIGTERM
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("received SIGINT; shutting down");
        }
        _ = sigterm.recv() => {
            info!("received SIGTERM; shutting down");
        }
    }

    sd_notify("STOPPING=1");
    state.teardown_prewarm();
    let _ = fs::remove_file(&auth_path);
    let _ = fs::remove_file(&ctl_path);
    let _ = fs::remove_file(&ui_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_pam_status_supports_multi_distro_paths_and_nixos_abs_module() {
        let tmp = tempfile::tempdir().unwrap();
        let pam_dir = tmp.path().join("etc/pam.d");
        let authsel_dir = tmp.path().join("etc/authselect");
        fs::create_dir_all(&pam_dir).unwrap();

        let missing = tmp.path().join("missing/pam_miru.so");
        let missing_s = missing.to_string_lossy().into_owned();

        // Multi-distro module discovery paths
        for rel in [
            "usr/lib/security/pam_miru.so",
            "usr/lib64/security/pam_miru.so",
            "usr/lib/x86_64-linux-gnu/security/pam_miru.so",
            "usr/lib/aarch64-linux-gnu/security/pam_miru.so",
            "lib/security/pam_miru.so",
            "lib64/security/pam_miru.so",
            "lib/x86_64-linux-gnu/security/pam_miru.so",
            "lib/aarch64-linux-gnu/security/pam_miru.so",
            "run/current-system/sw/lib/security/pam_miru.so",
        ] {
            let p = tmp.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"elf").unwrap();
            let ps = p.to_string_lossy().into_owned();
            let st = detect_pam_status_in(&pam_dir, &authsel_dir, &[&missing_s, &ps]);
            assert_eq!(st["module_installed"], true, "failed for {rel}");
            fs::remove_file(&p).unwrap();
        }

        // NixOS-style absolute /nix/store/.../pam_miru.so in wired PAM file
        let nix_so = tmp
            .path()
            .join("nix/store/abc-miru/lib/security/pam_miru.so");
        fs::create_dir_all(nix_so.parent().unwrap()).unwrap();
        fs::write(&nix_so, b"elf").unwrap();
        fs::write(
            pam_dir.join("sudo"),
            format!("auth sufficient {}\nauth required pam_unix.so\n", nix_so.display()),
        )
        .unwrap();

        let st_nix = detect_pam_status_in(&pam_dir, &authsel_dir, &[&missing_s]);
        assert_eq!(st_nix["module_installed"], true);
        assert_eq!(st_nix["wired"], true);
        assert_eq!(st_nix["service"], "sudo");

        // Canonical list has all 9 paths
        for req in [
            "/usr/lib/security/pam_miru.so",
            "/usr/lib64/security/pam_miru.so",
            "/usr/lib/x86_64-linux-gnu/security/pam_miru.so",
            "/usr/lib/aarch64-linux-gnu/security/pam_miru.so",
            "/lib/security/pam_miru.so",
            "/lib64/security/pam_miru.so",
            "/lib/x86_64-linux-gnu/security/pam_miru.so",
            "/lib/aarch64-linux-gnu/security/pam_miru.so",
            "/run/current-system/sw/lib/security/pam_miru.so",
        ] {
            assert!(PAM_MODULE_PATHS.contains(&req), "missing {req}");
        }
    }

    #[test]
    fn detect_pam_status_stops_before_password_fallbacks() {
        let tmp = tempfile::tempdir().unwrap();
        let pam_dir = tmp.path().join("etc/pam.d");
        let authsel_dir = tmp.path().join("etc/authselect");
        fs::create_dir_all(&pam_dir).unwrap();

        let mod_so = tmp.path().join("pam_miru.so");
        fs::write(&mod_so, b"elf").unwrap();
        let mod_s = mod_so.to_string_lossy().into_owned();

        // Wired BEFORE @include common-auth -> wired: true
        fs::write(
            pam_dir.join("gdm-password"),
            "auth requisite pam_nologin.so\nauth sufficient pam_miru.so\n@include common-auth\n",
        )
        .unwrap();
        let st = detect_pam_status_in(&pam_dir, &authsel_dir, &[&mod_s]);
        assert_eq!(st["service"], "gdm-password");
        assert_eq!(st["wired"], true);

        // Wired AFTER @include common-auth, common-auth, substack password-auth, substack system-auth, pam_unix.so -> wired: false
        for fallback in [
            "@include common-auth",
            "auth include common-auth",
            "auth   substack   password-auth",
            "auth   substack   system-auth",
            "auth required pam_unix.so",
        ] {
            fs::write(
                pam_dir.join("gdm-password"),
                format!("{fallback}\nauth sufficient pam_miru.so\n"),
            )
            .unwrap();
            let st_bad = detect_pam_status_in(&pam_dir, &authsel_dir, &[&mod_s]);
            assert_eq!(st_bad["service"], "gdm-password");
            assert_eq!(st_bad["wired"], false, "should stop at '{fallback}'");
        }
    }

    #[test]
    fn detect_pam_status_handles_fedora_authselect_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let pam_dir = tmp.path().join("etc/pam.d");
        let authsel_dir = tmp.path().join("etc/authselect");
        fs::create_dir_all(&pam_dir).unwrap();
        fs::create_dir_all(&authsel_dir).unwrap();

        let mod_so = tmp.path().join("pam_miru.so");
        fs::write(&mod_so, b"elf").unwrap();
        let mod_s = mod_so.to_string_lossy().into_owned();

        fs::write(
            authsel_dir.join("password-auth"),
            "auth required pam_env.so\nauth sufficient pam_unix.so\n",
        )
        .unwrap();
        fs::write(
            authsel_dir.join("system-auth"),
            "auth required pam_env.so\nauth sufficient pam_unix.so\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            authsel_dir.join("password-auth"),
            pam_dir.join("password-auth"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            authsel_dir.join("system-auth"),
            pam_dir.join("system-auth"),
        )
        .unwrap();
        // gdm-password delegates via substack password-auth
        fs::write(
            pam_dir.join("gdm-password"),
            "auth substack password-auth\n",
        )
        .unwrap();

        let st_unwired = detect_pam_status_in(&pam_dir, &authsel_dir, &[&mod_s]);
        assert_eq!(st_unwired["service"], "authselect");
        assert_eq!(st_unwired["wired"], false);

        fs::write(
            authsel_dir.join("password-auth"),
            "auth required pam_env.so\nauth sufficient pam_miru.so\nauth sufficient pam_unix.so\n",
        )
        .unwrap();
        let st_wired = detect_pam_status_in(&pam_dir, &authsel_dir, &[&mod_s]);
        assert_eq!(st_wired["service"], "authselect");
        assert_eq!(st_wired["wired"], true);
    }

    #[test]
    fn sd_notify_socket_sends_ready_and_stopping_datagrams() {
        let tmp = tempfile::tempdir().unwrap();
        let sock_path = tmp.path().join("notify.sock");
        let receiver = UnixDatagram::bind(&sock_path).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        sd_notify_socket(sock_path.as_os_str(), "READY=1").unwrap();
        let mut buf = [0u8; 64];
        let n = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");

        sd_notify_socket(sock_path.as_os_str(), "STOPPING=1").unwrap();
        let n = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"STOPPING=1");

        // Empty NOTIFY_SOCKET is a clean no-op
        sd_notify_socket(OsStr::new(""), "READY=1").unwrap();
    }
}
