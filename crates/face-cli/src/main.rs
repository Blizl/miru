use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use face_core::camera_pin::device_holders;
use face_core::capture::CameraSession;
use face_core::config::FaceConfig;
use face_core::inference::InferenceEngine;
use face_core::store::{
    migrate_plaintext_key_with_backend, resolve_sealed_key_path, resolve_tcti_from_env,
    validate_username,
};
use face_core::tpm2::Tss2EsysBackend;
use serde_json::Value;

const EXIT_OK: u8 = 0;
const EXIT_REJECTED: u8 = 1;
const EXIT_USAGE_CONFIG: u8 = 2;
const EXIT_UNAVAILABLE: u8 = 3;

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

const PAM_CANDIDATES: &[&str] = &[
    "omarchy-lock-password",
    "hyprlock",
    "swaylock",
    "cosmic-greeter",
    "cinnamon-screensaver",
    "gdm-password",
    "sddm",
    "kde",
];

const AUTHSELECT_PAM_LINE: &str =
    "auth        sufficient                                   pam_miru.so";

#[derive(Parser, Debug)]
#[command(name = "miru", about = "Miru face unlock CLI utility")]
struct Cli {
    #[arg(long, global = true, default_value = face_core::config::DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum PrewarmReason {
    #[value(name = "lid_open")]
    LidOpen,
    #[value(name = "resume")]
    Resume,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AttentionMode {
    On,
    Off,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum IrMode {
    On,
    Off,
}

impl PrewarmReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::LidOpen => "lid_open",
            Self::Resume => "resume",
        }
    }
}

#[derive(Subcommand, Debug)]
enum Commands {
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Enroll {
        #[arg(long)]
        user: String,
        #[arg(long, default_value_t = 5)]
        captures: usize,
        #[arg(long)]
        gui: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Root-only streaming bridge for the Apple Face ID-style guided enrollment UI.
    EnrollStream {
        #[arg(long)]
        user: String,
        #[arg(long, default_value_t = 2)]
        passes: u8,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Verify {
        #[arg(long)]
        user: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        service: Option<String>,
    },
    List {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Delete {
        #[arg(long)]
        user: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Pause {
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Resume {
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Toggle eyes-open & head-pose attention gate for a user.
    Attention {
        #[arg(value_enum)]
        mode: AttentionMode,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Toggle experimental IR camera support for a user (falls back to RGB when off).
    Ir {
        #[arg(value_enum)]
        mode: IrMode,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Stream JSON state events from ui.sock for the active user.
    WatchUi {
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        user: Option<String>,
    },
    /// Wire pam_miru.so into the host lock-screen PAM service (requires root).
    SetupPam {
        #[arg(long)]
        service: Option<String>,
    },
    /// Remove pam_miru.so from the host lock-screen PAM service (requires root).
    UnwirePam {
        #[arg(long)]
        service: Option<String>,
    },
    /// Seal existing plaintext master.key into TPM 2.0 and remove plaintext only after verified unseal.
    MigrateTpmKey {
        #[arg(long)]
        tcti: Option<String>,
        #[arg(long)]
        sealed_path: Option<PathBuf>,
    },
    Prewarm {
        #[arg(long, value_enum, default_value_t = PrewarmReason::LidOpen)]
        reason: PrewarmReason,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Bench {
        #[arg(long, default_value_t = 30)]
        frames: usize,
        #[arg(long)]
        device: Option<String>,
    },
}

fn load_config(path: &Path) -> Result<FaceConfig, u8> {
    FaceConfig::load(path).map_err(|e| {
        eprintln!("Config error ({}): {e}", path.display());
        EXIT_USAGE_CONFIG
    })
}

fn resolve_socket(
    config_path: &Path,
    override_sock: Option<&PathBuf>,
    default_name: &str,
) -> Result<PathBuf, u8> {
    if let Some(p) = override_sock {
        return Ok(p.clone());
    }
    let cfg = load_config(config_path)?;
    Ok(cfg.paths.socket_dir.join(default_name))
}

fn send_socket_request(sock_path: &Path, req: &Value, timeout_secs: u64) -> Result<Value, u8> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| {
        eprintln!("Daemon unavailable ({}): {e}", sock_path.display());
        EXIT_UNAVAILABLE
    })?;
    let timeout = Some(Duration::from_secs(timeout_secs));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);

    let line = format!("{req}\n");
    stream.write_all(line.as_bytes()).map_err(|e| {
        eprintln!("Socket write failed ({}): {e}", sock_path.display());
        EXIT_UNAVAILABLE
    })?;
    stream.flush().map_err(|e| {
        eprintln!("Socket flush failed ({}): {e}", sock_path.display());
        EXIT_UNAVAILABLE
    })?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let n = reader.read_line(&mut resp_line).map_err(|e| {
        eprintln!("Socket read failed ({}): {e}", sock_path.display());
        EXIT_UNAVAILABLE
    })?;
    if n == 0 {
        eprintln!("Daemon closed connection without response");
        return Err(EXIT_UNAVAILABLE);
    }

    serde_json::from_str(resp_line.trim()).map_err(|e| {
        eprintln!("Invalid JSON response from daemon: {e}");
        EXIT_UNAVAILABLE
    })
}

fn has_pam_module_in(paths: &[&str]) -> bool {
    paths.iter().any(|p| Path::new(p).is_file())
}

fn has_pam_module() -> bool {
    has_pam_module_in(PAM_MODULE_PATHS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedPamService {
    service: String,
    from_vendor: bool,
}

fn resolve_pam_service_in(
    pam_dir: &Path,
    vendor_pam_dir: &Path,
    explicit: Option<&str>,
) -> Option<ResolvedPamService> {
    if let Some(svc) = explicit {
        if validate_username(svc).is_err() {
            return None;
        }
        if pam_dir.join(svc).is_file() {
            return Some(ResolvedPamService {
                service: svc.to_string(),
                from_vendor: false,
            });
        }
        if vendor_pam_dir.join(svc).is_file() {
            return Some(ResolvedPamService {
                service: svc.to_string(),
                from_vendor: true,
            });
        }
        return None;
    }
    for &svc in PAM_CANDIDATES {
        if pam_dir.join(svc).is_file() {
            return Some(ResolvedPamService {
                service: svc.to_string(),
                from_vendor: false,
            });
        }
    }
    for &svc in PAM_CANDIDATES {
        if vendor_pam_dir.join(svc).is_file() {
            return Some(ResolvedPamService {
                service: svc.to_string(),
                from_vendor: true,
            });
        }
    }
    None
}

fn vendor_marker_path(backup_dir: &Path, svc: &str) -> PathBuf {
    backup_dir.join(format!("pam.{svc}.from-usr-lib"))
}

fn lockscreen_hookup_guide(wired_target: &str) -> String {
    let omarchy_shell_lock =
        Path::new("/usr/share/omarchy/shell/plugins/lock/Service.qml").is_file();
    lockscreen_hookup_guide_inner(wired_target, omarchy_shell_lock)
}

fn lockscreen_hookup_guide_inner(wired_target: &str, omarchy_shell_lock: bool) -> String {
    let (target_desc, trigger_hint) = match wired_target {
        "authselect" => (
            "your Fedora/RHEL desktop lock screen and greeter via authselect (GDM/GNOME, KDE/SDDM, and system PAM)",
            "Wake your lock screen or select your user (press Enter with an empty password field if prompted) to start face unlock.",
        ),
        "gdm-password" => (
            "the GNOME / GDM lock screen and login greeter",
            "Wake your lock screen or select your user (press Enter with an empty password field if prompted) to start face unlock.",
        ),
        "cinnamon-screensaver" => (
            "the Cinnamon lock screen (cinnamon-screensaver)",
            "Wake the lock screen (or press Enter with an empty password field if prompted) to start face unlock.",
        ),
        "cosmic-greeter" => (
            "the COSMIC Desktop lock screen and greeter (cosmic-greeter)",
            "Wake the lock screen or select your user (press Enter with an empty password field if prompted) to start face unlock.",
        ),
        "sddm" => (
            "the SDDM login greeter",
            "Select your user on the SDDM screen and press Enter with an empty password field (or wait for the PAM prompt) to start face unlock.",
        ),
        "kde" => (
            "the KDE Plasma lock screen (kscreenlocker)",
            "Wake the KDE lock screen (or press Enter with an empty password field if prompted) to start face unlock.",
        ),
        "hyprlock" => (
            "the Hyprlock Wayland lock screen",
            "Wake your lock screen and press Enter with an empty password field (or submit when prompted) to start face unlock.",
        ),
        "swaylock" => (
            "the Swaylock Wayland lock screen",
            "Wake your lock screen and press Enter with an empty password field to start face unlock.",
        ),
        "omarchy-lock-password" => {
            if omarchy_shell_lock {
                (
                    "the Omarchy 4.x shell lock screen (omarchy-lock-password)",
                    "Note: Omarchy 4.x's Quickshell lock only triggers omarchy-lock-password after a non-empty password is typed. For automatic wake-on-face unlock, install the companion omarchy-miru plugin or wire `sudo miru setup-pam --service omarchy-lock-fingerprint` (already allowlisted in /etc/miru/config.toml).",
                )
            } else {
                (
                    "the Omarchy lock screen (omarchy-lock / Hyprlock)",
                    "Wake your lock screen (or press Enter with an empty password field if prompted) — Miru scans automatically.",
                )
            }
        }
        "omarchy-lock-fingerprint" => (
            "the Omarchy 4.x shell wake-biometric stack (omarchy-lock-fingerprint)",
            "Omarchy 4.x starts omarchy-lock-fingerprint automatically on lock/wake (when fprintd-list reports an enrollment); Miru's daemon also backs off automatically on repeated scan failures.",
        ),
        other => (
            other,
            "Wake your lock screen or trigger PAM authentication (press Enter with an empty password field if prompted) to start face unlock.",
        ),
    };

    let intro = if matches!(
        wired_target,
        "authselect"
            | "gdm-password"
            | "cinnamon-screensaver"
            | "cosmic-greeter"
            | "sddm"
            | "kde"
            | "hyprlock"
            | "swaylock"
            | "omarchy-lock-password"
            | "omarchy-lock-fingerprint"
    ) {
        format!("Miru plugged directly into {target_desc} via PAM (no custom lock screen needed).")
    } else {
        format!(
            "Miru plugged directly into PAM service '{target_desc}' (no custom lock screen needed)."
        )
    };

    format!(
        "{intro}\n\
         How it works: {trigger_hint} Typing your password works anytime as an instant fallback.\n\
         Next steps:\n\
         \x20 - Enroll your face: miru-enroll --user <user>  (or: sudo miru enroll --user <user>)\n\
         \x20 - Optional scan pill: miru-indicator &  (for desktops without a built-in ring)\n\
         \x20 - Check status: miru status\n\
         \x20 - Undo anytime: sudo miru unwire-pam"
    )
}

fn setup_direct_pam_in(
    pam_dir: &Path,
    vendor_pam_dir: &Path,
    backup_dir: &Path,
    explicit: Option<&str>,
) -> Result<ResolvedPamService, (u8, String)> {
    let resolved = resolve_pam_service_in(pam_dir, vendor_pam_dir, explicit).ok_or_else(|| {
        (
            EXIT_USAGE_CONFIG,
            format!(
                "Could not detect a lock-screen PAM service in {} or {} (pass --service <name>)",
                pam_dir.display(),
                vendor_pam_dir.display()
            ),
        )
    })?;
    let svc = resolved.service.clone();
    let pam_path = pam_dir.join(&svc);
    std::fs::create_dir_all(backup_dir).map_err(|e| {
        (
            EXIT_UNAVAILABLE,
            format!("Failed to create {}: {e}", backup_dir.display()),
        )
    })?;

    let marker_path = vendor_marker_path(backup_dir, &svc);
    if resolved.from_vendor {
        let vendor_path = vendor_pam_dir.join(&svc);
        std::fs::create_dir_all(pam_dir).map_err(|e| {
            (
                EXIT_UNAVAILABLE,
                format!("Failed to create {}: {e}", pam_dir.display()),
            )
        })?;
        std::fs::copy(&vendor_path, &pam_path).map_err(|e| {
            (
                EXIT_UNAVAILABLE,
                format!(
                    "Failed to copy {} to {}: {e}",
                    vendor_path.display(),
                    pam_path.display()
                ),
            )
        })?;
        write_file_atomic(&marker_path, &format!("{}\n", vendor_path.display())).map_err(|e| {
            (
                EXIT_UNAVAILABLE,
                format!("Failed to write {}: {e}", marker_path.display()),
            )
        })?;
    } else {
        let backup_path = backup_dir.join(format!("pam.{svc}.pre-miru"));
        if !backup_path.exists() && !marker_path.exists() {
            std::fs::copy(&pam_path, &backup_path).map_err(|e| {
                (
                    EXIT_UNAVAILABLE,
                    format!("Failed to back up {}: {e}", pam_path.display()),
                )
            })?;
        }
    }

    let raw = std::fs::read_to_string(&pam_path).map_err(|e| {
        (
            EXIT_UNAVAILABLE,
            format!("Failed to read {}: {e}", pam_path.display()),
        )
    })?;
    let content = inject_direct_pam(&raw, pam_line_for_service(&svc));
    write_file_atomic(&pam_path, &content).map_err(|e| {
        (
            EXIT_UNAVAILABLE,
            format!("Failed to write {}: {e}", pam_path.display()),
        )
    })?;
    let _ = write_file_atomic(&backup_dir.join("pam.service"), &format!("{svc}\n"));
    Ok(resolved)
}

fn unwire_direct_pam_in(
    pam_dir: &Path,
    backup_dir: &Path,
    explicit: Option<&str>,
) -> Result<(String, bool), (u8, String)> {
    let svc = if let Some(s) = explicit {
        if validate_username(s).is_ok()
            && (pam_dir.join(s).is_file() || vendor_marker_path(backup_dir, s).exists())
        {
            Some(s.to_string())
        } else {
            None
        }
    } else {
        let recorded = std::fs::read_to_string(backup_dir.join("pam.service"))
            .ok()
            .and_then(|s| {
                let trimmed = s.trim().to_string();
                if validate_username(&trimmed).is_ok()
                    && (pam_dir.join(&trimmed).is_file()
                        || vendor_marker_path(backup_dir, &trimmed).exists())
                {
                    Some(trimmed)
                } else {
                    None
                }
            });
        recorded.or_else(|| {
            PAM_CANDIDATES
                .iter()
                .find(|&&cand| pam_dir.join(cand).is_file())
                .or_else(|| {
                    PAM_CANDIDATES
                        .iter()
                        .find(|&&cand| vendor_marker_path(backup_dir, cand).exists())
                })
                .map(|&s| s.to_string())
        })
    }
    .ok_or_else(|| {
        (
            EXIT_USAGE_CONFIG,
            format!(
                "Could not detect a lock-screen PAM service in {} (pass --service <name>)",
                pam_dir.display()
            ),
        )
    })?;

    let pam_path = pam_dir.join(&svc);
    let marker_path = vendor_marker_path(backup_dir, &svc);
    let svc_file = backup_dir.join("pam.service");
    let remove_svc_file_if_matches = || {
        if std::fs::read_to_string(&svc_file)
            .ok()
            .is_some_and(|s| s.trim() == svc)
        {
            let _ = std::fs::remove_file(&svc_file);
        }
    };

    if marker_path.exists() {
        if pam_path.exists() {
            std::fs::remove_file(&pam_path).map_err(|e| {
                (
                    EXIT_UNAVAILABLE,
                    format!("Failed to remove {}: {e}", pam_path.display()),
                )
            })?;
        }
        std::fs::remove_file(&marker_path).map_err(|e| {
            (
                EXIT_UNAVAILABLE,
                format!("Failed to remove {}: {e}", marker_path.display()),
            )
        })?;
        let pre_miru = backup_dir.join(format!("pam.{svc}.pre-miru"));
        if pre_miru.exists() {
            let _ = std::fs::remove_file(&pre_miru);
        }
        remove_svc_file_if_matches();
        return Ok((svc, true));
    }

    let raw = std::fs::read_to_string(&pam_path).map_err(|e| {
        (
            EXIT_UNAVAILABLE,
            format!("Failed to read {}: {e}", pam_path.display()),
        )
    })?;
    let content = strip_pam_miru(&raw);
    write_file_atomic(&pam_path, &content).map_err(|e| {
        (
            EXIT_UNAVAILABLE,
            format!("Failed to write {}: {e}", pam_path.display()),
        )
    })?;
    remove_svc_file_if_matches();
    Ok((svc, false))
}

fn symlink_points_into(path: &Path, dir: &Path) -> bool {
    let Ok(link_target) = std::fs::read_link(path) else {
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
    if let (Ok(canon_res), Ok(canon_dir)) =
        (std::fs::canonicalize(&resolved), std::fs::canonicalize(dir))
    {
        return canon_res.starts_with(canon_dir);
    }
    false
}

fn pam_line_for_service(svc: &str) -> &'static str {
    match svc {
        "cosmic-greeter" => {
            "auth       sufficient                  pam_miru.so service=cosmic-greeter"
        }
        "kde" => "auth       sufficient                  pam_miru.so allow_setuid service=kde",
        _ => "auth       sufficient                  pam_miru.so",
    }
}

fn is_prior_face_pam_line(line: &str) -> bool {
    line.contains("pam_miru.so")
        || line.contains("pam_faceunlock.so")
        || line.contains("pam_glance.so")
}

fn is_include_common_auth(line: &str) -> bool {
    let clean = line.split('#').next().unwrap_or("").trim();
    let mut parts = clean.split_whitespace();
    parts.next() == Some("@include") && parts.next() == Some("common-auth")
}

fn inject_direct_pam(raw: &str, pam_line: &str) -> String {
    let mut out: Vec<String> = raw
        .lines()
        .filter(|l| !is_prior_face_pam_line(l))
        .map(str::to_string)
        .collect();
    if let Some(pos) = out.iter().position(|l| is_include_common_auth(l)) {
        out.insert(pos, pam_line.to_string());
    } else if let Some(pos) = out.iter().position(|l| l.trim_start().starts_with("#%PAM")) {
        out.insert(pos + 1, pam_line.to_string());
    } else {
        out.insert(0, pam_line.to_string());
    }
    format!("{}\n", out.join("\n"))
}

fn strip_pam_miru(raw: &str) -> String {
    let filtered: Vec<&str> = raw.lines().filter(|l| !l.contains("pam_miru.so")).collect();
    if filtered.is_empty() {
        String::new()
    } else {
        format!("{}\n", filtered.join("\n"))
    }
}

fn is_authselect_password_anchor(line: &str) -> bool {
    let clean = line.split('#').next().unwrap_or("").trim();
    if clean.is_empty() {
        return false;
    }
    clean.contains("pam_fprintd.so")
        || clean.contains("pam_unix.so")
        || (clean.contains("{if") && clean.contains(":auth"))
}

fn inject_authselect_pam(raw: &str) -> String {
    let mut out: Vec<String> = raw
        .lines()
        .filter(|l| !is_prior_face_pam_line(l))
        .map(str::to_string)
        .collect();
    if let Some(pos) = out.iter().position(|l| is_authselect_password_anchor(l)) {
        out.insert(pos, AUTHSELECT_PAM_LINE.to_string());
    } else if let Some(pos) = out.iter().position(|l| l.trim_start().starts_with("#%PAM")) {
        out.insert(pos + 1, AUTHSELECT_PAM_LINE.to_string());
    } else {
        out.insert(0, AUTHSELECT_PAM_LINE.to_string());
    }
    format!("{}\n", out.join("\n"))
}

fn parse_authselect_raw(raw: &str) -> Option<(String, Vec<String>)> {
    let mut parts = raw.split_whitespace();
    let profile = parts.next()?.to_string();
    let features = parts.map(str::to_string).collect();
    Some((profile, features))
}

#[derive(Debug, PartialEq, Eq)]
struct AuthselectSetupPlan {
    backup_to_write: Option<String>,
    create_base_profile: Option<String>,
    select_features: Vec<String>,
}

fn plan_authselect_setup(
    current_raw: &str,
    backup_raw: Option<&str>,
) -> Option<AuthselectSetupPlan> {
    let (cur_prof, cur_feats) = parse_authselect_raw(current_raw)?;
    let backup_parsed = backup_raw.and_then(parse_authselect_raw);
    let backup_to_write = if backup_raw.is_none() && cur_prof != "custom/miru" {
        Some(current_raw.trim().to_string())
    } else {
        None
    };

    let (create_base_profile, select_features) = if cur_prof != "custom/miru" {
        (Some(cur_prof), cur_feats)
    } else {
        let base = backup_parsed
            .as_ref()
            .map(|(p, _)| p.clone())
            .filter(|p| p != "custom/miru");
        let feats = if !cur_feats.is_empty() {
            cur_feats
        } else {
            backup_parsed.map(|(_, f)| f).unwrap_or_default()
        };
        (base, feats)
    };

    Some(AuthselectSetupPlan {
        backup_to_write,
        create_base_profile,
        select_features,
    })
}

fn plan_authselect_restore(backup_raw: Option<&str>) -> (String, Vec<String>) {
    match backup_raw.and_then(parse_authselect_raw) {
        Some((prof, feats)) if prof != "custom/miru" => (prof, feats),
        _ => ("local".to_string(), Vec::new()),
    }
}

fn write_file_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let tmp_name = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => format!(".{name}.miru.tmp"),
        None => ".miru.tmp".to_string(),
    };
    let tmp_path = path.with_file_name(tmp_name);
    if let Err(e) = std::fs::write(&tmp_path, content).and_then(|_| std::fs::rename(&tmp_path, path))
    {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn is_authselect_available(authselect_dir: &Path) -> bool {
    if !authselect_dir.is_dir() {
        return false;
    }
    std::process::Command::new("authselect")
        .arg("current")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn read_authselect_current_raw() -> Result<String, String> {
    let out = std::process::Command::new("authselect")
        .args(["current", "--raw"])
        .output()
        .map_err(|e| format!("failed to run `authselect current --raw`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "`authselect current --raw` failed ({}): {}",
            out.status,
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn should_unwire_authselect_in(
    pam_dir: &Path,
    authselect_dir: &Path,
    backup_dir: &Path,
    explicit: Option<&str>,
    authselect_current_raw: Option<&str>,
) -> bool {
    if explicit == Some("authselect") {
        return true;
    }
    if let Some(svc) = explicit {
        return validate_username(svc).is_ok()
            && symlink_points_into(&pam_dir.join(svc), authselect_dir);
    }
    if backup_dir.join("authselect.pre-miru").exists() {
        return true;
    }
    if std::fs::read_to_string(backup_dir.join("pam.service"))
        .ok()
        .is_some_and(|s| s.trim() == "authselect")
    {
        return true;
    }
    authselect_current_raw
        .and_then(parse_authselect_raw)
        .is_some_and(|(p, _)| p == "custom/miru")
}

fn authselect_create_profile_args(base: &str) -> [&str; 7] {
    [
        "create-profile",
        "miru",
        "-b",
        base,
        "--symlink-meta",
        "--symlink-nsswitch",
        "--symlink-dconf",
    ]
}

fn prepare_authselect_custom_dir(custom_dir: &Path) -> Result<(), String> {
    if custom_dir.exists() {
        std::fs::remove_dir_all(custom_dir).map_err(|e| {
            format!(
                "Failed to remove existing authselect profile directory {}: {e}",
                custom_dir.display()
            )
        })?;
    }
    Ok(())
}

fn setup_authselect_pam(authselect_dir: &Path, backup_dir: &Path) -> Result<u8, u8> {
    let current_raw = match read_authselect_current_raw() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return Ok(EXIT_UNAVAILABLE);
        }
    };
    let backup_path = backup_dir.join("authselect.pre-miru");
    let existing_backup = std::fs::read_to_string(&backup_path).ok();
    let Some(plan) = plan_authselect_setup(&current_raw, existing_backup.as_deref()) else {
        eprintln!("Unexpected empty output from `authselect current --raw`");
        return Ok(EXIT_UNAVAILABLE);
    };

    if let Err(e) = std::fs::create_dir_all(backup_dir) {
        eprintln!("Failed to create {}: {e}", backup_dir.display());
        return Ok(EXIT_UNAVAILABLE);
    }
    if let Some(ref bkp) = plan.backup_to_write {
        if let Err(e) = write_file_atomic(&backup_path, &format!("{bkp}\n")) {
            eprintln!("Failed to write {}: {e}", backup_path.display());
            return Ok(EXIT_UNAVAILABLE);
        }
    }

    let custom_dir = authselect_dir.join("custom").join("miru");
    let need_create = plan.create_base_profile.is_some() || !custom_dir.is_dir();
    if need_create {
        if let Err(e) = prepare_authselect_custom_dir(&custom_dir) {
            eprintln!("{e}");
            return Ok(EXIT_UNAVAILABLE);
        }
        let base = plan.create_base_profile.as_deref().unwrap_or("local");
        let out = std::process::Command::new("authselect")
            .args(authselect_create_profile_args(base))
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "authselect create-profile failed: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                return Ok(EXIT_UNAVAILABLE);
            }
            Err(e) => {
                eprintln!("Failed to run authselect create-profile: {e}");
                return Ok(EXIT_UNAVAILABLE);
            }
        }
    }

    for fname in ["password-auth", "system-auth"] {
        let p = custom_dir.join(fname);
        let raw = match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Failed to read {}: {e}", p.display());
                return Ok(EXIT_UNAVAILABLE);
            }
        };
        let updated = inject_authselect_pam(&raw);
        if let Err(e) = write_file_atomic(&p, &updated) {
            eprintln!("Failed to write {}: {e}", p.display());
            return Ok(EXIT_UNAVAILABLE);
        }
    }

    let mut cmd = std::process::Command::new("authselect");
    cmd.arg("select").arg("custom/miru");
    for feat in &plan.select_features {
        cmd.arg(feat);
    }
    cmd.arg("--force");
    match cmd.output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            eprintln!(
                "authselect select custom/miru failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            return Ok(EXIT_UNAVAILABLE);
        }
        Err(e) => {
            eprintln!("Failed to run authselect select: {e}");
            return Ok(EXIT_UNAVAILABLE);
        }
    }

    let _ = write_file_atomic(&backup_dir.join("pam.service"), "authselect\n");
    println!("Wired pam_miru.so via authselect profile custom/miru");
    println!();
    println!("{}", lockscreen_hookup_guide("authselect"));
    Ok(EXIT_OK)
}

fn unwire_authselect_pam(backup_dir: &Path) -> Result<u8, u8> {
    let backup_path = backup_dir.join("authselect.pre-miru");
    let backup_raw = std::fs::read_to_string(&backup_path).ok();
    let (orig_profile, orig_features) = plan_authselect_restore(backup_raw.as_deref());

    let mut cmd = std::process::Command::new("authselect");
    cmd.arg("select").arg(&orig_profile);
    for feat in &orig_features {
        cmd.arg(feat);
    }
    cmd.arg("--force");
    match cmd.output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            eprintln!(
                "authselect select {orig_profile} failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            return Ok(EXIT_UNAVAILABLE);
        }
        Err(e) => {
            eprintln!("Failed to run authselect select: {e}");
            return Ok(EXIT_UNAVAILABLE);
        }
    }

    let _ = std::fs::remove_file(&backup_path);
    let svc_file = backup_dir.join("pam.service");
    if std::fs::read_to_string(&svc_file)
        .ok()
        .is_some_and(|s| s.trim() == "authselect")
    {
        let _ = std::fs::remove_file(&svc_file);
    }
    println!("Restored authselect profile {orig_profile}");
    Ok(EXIT_OK)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn run(cli: Cli) -> Result<u8, u8> {
    match cli.command {
        Commands::Status { json, socket } => {
            let sock = resolve_socket(&cli.config, socket.as_ref(), "auth.sock")?;
            let current_user = std::env::var("USER").unwrap_or_default();
            let req_payload = if current_user.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::json!({ "user": current_user })
            };
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({"verb": "status", "payload": req_payload}),
                5,
            )?;
            if !resp["ok"].as_bool().unwrap_or(false) {
                let err = resp["error"].as_str().unwrap_or("unknown_error");
                eprintln!("status failed: {err}");
                return Ok(EXIT_UNAVAILABLE);
            }
            let payload = &resp["payload"];
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string())
                );
            } else {
                println!(
                    "state: {}",
                    payload["state"].as_str().unwrap_or("unknown")
                );
                println!(
                    "paused: {}",
                    payload["paused"].as_bool().unwrap_or(false)
                );
                println!(
                    "require_attention: {}",
                    payload["require_attention"].as_bool().unwrap_or(false)
                );
                let cam_mod = payload["camera_modality"].as_str().unwrap_or("rgb");
                let ir_exp = payload["ir_experimental"].as_bool().unwrap_or(true);
                if cam_mod == "ir" && ir_exp {
                    println!("camera_modality: ir (experimental)");
                } else {
                    println!("camera_modality: {cam_mod}");
                }
                if let Some(cfg_mod) = payload.get("configured_modality").and_then(|v| v.as_str()) {
                    println!("configured_modality: {cfg_mod}");
                }
                if let Some(ir_avail) = payload.get("ir_available").and_then(|v| v.as_bool()) {
                    println!("ir_available: {ir_avail}");
                }
                if let Some(ir_en) = payload.get("ir_enabled").and_then(|v| v.as_bool()) {
                    println!("ir_enabled: {ir_en}");
                }
                if let Some(tmpl_mod) = payload.get("template_modality").and_then(|v| v.as_str()) {
                    println!("template_modality: {tmpl_mod}");
                }
                if payload["ir_emitter_off"].as_bool().unwrap_or(false) {
                    println!(
                        "warning: IR emitter appears off (pitch-black IR frames detected — configure linux-enable-ir-emitter or run `miru ir off`)"
                    );
                }
                println!(
                    "locked: {}",
                    payload["locked"].as_bool().unwrap_or(false)
                );
                println!(
                    "display_ready: {}",
                    payload["display_ready"].as_bool().unwrap_or(false)
                );
                println!(
                    "execution_provider: {} ({})",
                    payload["execution_provider"].as_str().unwrap_or("unknown"),
                    payload["device"].as_str().unwrap_or("CPU")
                );
                if let Some(ks) = payload.get("key_storage").and_then(|v| v.as_str()) {
                    println!("key_storage: {ks}");
                }
                println!(
                    "flash_mode: {}",
                    payload["flash_mode"].as_str().unwrap_or("auto")
                );
                if let Some(pam) = payload.get("pam").and_then(|v| v.as_object()) {
                    let svc = pam.get("service").and_then(|v| v.as_str()).unwrap_or("");
                    let wired = pam.get("wired").and_then(|v| v.as_bool()).unwrap_or(false);
                    if !svc.is_empty() {
                        println!("pam: {svc} ({})", if wired { "wired" } else { "not wired" });
                    }
                }
                let users: Vec<&str> = payload["enrolled_users"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                    .unwrap_or_default();
                println!(
                    "enrolled_users: {}",
                    if users.is_empty() {
                        "(none)".to_string()
                    } else {
                        users.join(", ")
                    }
                );
                if let Some(lv) = payload.get("last_verdict").and_then(|v| v.as_object()) {
                    let outcome = lv.get("outcome").and_then(|v| v.as_str()).unwrap_or("unknown");
                    let lat = lv.get("latency_ms").and_then(|v| v.as_u64()).unwrap_or(0);
                    let sim = lv.get("similarity").and_then(|v| v.as_f64());
                    let pad = lv.get("pad_score").and_then(|v| v.as_f64());
                    let cam = lv.get("camera_ms").and_then(|v| v.as_u64());
                    let inf = lv.get("inference_ms").and_then(|v| v.as_u64());
                    let mod_tag = lv
                        .get("modality")
                        .and_then(|v| v.as_str())
                        .map(|m| format!(" modality={m}"))
                        .unwrap_or_default();
                    let split = match (cam, inf) {
                        (Some(c), Some(i)) => format!(" [camera={c}ms miru={i}ms]"),
                        _ => String::new(),
                    };
                    match (sim, pad) {
                        (Some(s), Some(p)) => println!("last_verdict: {outcome} (sim={s:.3} pad={p:.2} {lat}ms{mod_tag}{split})"),
                        (None, Some(p)) => println!("last_verdict: {outcome} (pad={p:.2} {lat}ms{mod_tag}{split})"),
                        _ => println!("last_verdict: {outcome} ({lat}ms{mod_tag}{split})"),
                    }
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Enroll {
            user,
            captures,
            gui,
            socket,
        } => {
            if let Err(e) = validate_username(&user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            if gui {
                let status = std::process::Command::new("miru-enroll")
                    .arg("--user")
                    .arg(&user)
                    .status();
                return match status {
                    Ok(s) if s.success() => Ok(EXIT_OK),
                    Ok(_) => Ok(EXIT_REJECTED),
                    Err(e) => {
                        eprintln!("Failed to launch miru-enroll: {e}");
                        Ok(EXIT_UNAVAILABLE)
                    }
                };
            }
            if captures == 0 || captures > 20 {
                eprintln!("--captures must be within 1..=20");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "ctl.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "enroll",
                    "payload": { "user": user, "captures": captures }
                }),
                30,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                let p = &resp["payload"];
                let mod_note = p["modality"]
                    .as_str()
                    .map(|m| format!(" [{m}]"))
                    .unwrap_or_default();
                let pad_note = match (
                    p["best_pad_score"].as_f64(),
                    p["pad_threshold"].as_f64(),
                ) {
                    (Some(score), Some(thr)) => {
                        format!(" (best pad_score={score:.2}, threshold={thr:.2})")
                    }
                    _ => String::new(),
                };
                println!(
                    "Enrolled user '{}'{} ({} captures kept){} -> {}",
                    p["user"].as_str().unwrap_or(&user),
                    mod_note,
                    p["captures"].as_u64().unwrap_or(0),
                    pad_note,
                    p["path"].as_str().unwrap_or("")
                );
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("enroll_failed");
                eprintln!("Enrollment failed: {err}");
                if err.starts_with("device_error") || err.starts_with("permission_denied") {
                    Ok(EXIT_UNAVAILABLE)
                } else {
                    Ok(EXIT_REJECTED)
                }
            }
        }
        Commands::EnrollStream {
            user,
            passes,
            socket,
        } => {
            if let Err(e) = validate_username(&user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "ctl.sock")?;
            let mut stream = UnixStream::connect(&sock).map_err(|e| {
                eprintln!("Daemon unavailable ({}): {e}", sock.display());
                EXIT_UNAVAILABLE
            })?;
            let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
            let req = serde_json::json!({
                "verb": "enroll_guided",
                "payload": { "user": user, "passes": passes.clamp(1, 2) }
            });
            let line = format!("{req}\n");
            if let Err(e) = stream.write_all(line.as_bytes()).and_then(|_| stream.flush()) {
                eprintln!("Failed to send enroll_guided request: {e}");
                return Ok(EXIT_UNAVAILABLE);
            }

            if let Ok(mut writer_stream) = stream.try_clone() {
                std::thread::spawn(move || {
                    let stdin = std::io::stdin();
                    for l in stdin.lock().lines().map_while(Result::ok) {
                        let trimmed = l.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if writer_stream
                            .write_all(format!("{trimmed}\n").as_bytes())
                            .and_then(|_| writer_stream.flush())
                            .is_err()
                        {
                            break;
                        }
                    }
                    let _ = writer_stream.write_all(b"{\"cmd\":\"cancel\"}\n");
                    let _ = writer_stream.flush();
                });
            }

            let mut reader = BufReader::new(stream);
            let mut stdout = std::io::stdout().lock();
            let mut resp_line = String::new();
            let mut completed_ok = false;
            loop {
                resp_line.clear();
                match reader.read_line(&mut resp_line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = resp_line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if writeln!(stdout, "{trimmed}").is_err() || stdout.flush().is_err() {
                            break;
                        }
                        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                            match val["type"].as_str() {
                                Some("complete") => {
                                    completed_ok = true;
                                    break;
                                }
                                Some("error") => {
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            Ok(if completed_ok { EXIT_OK } else { EXIT_REJECTED })
        }
        Commands::Verify {
            user,
            socket,
            service,
        } => {
            if let Err(e) = validate_username(&user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "auth.sock")?;
            let svc = service.unwrap_or_else(|| {
                // SAFETY: `geteuid()` is thread-safe and infallible.
                if unsafe { libc::geteuid() } == 0 {
                    "miru-test".to_string()
                } else {
                    "omarchy-lock-password".to_string()
                }
            });
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "authenticate",
                    "payload": {
                        "user": user,
                        "service": svc,
                        "flash_capable": false
                    }
                }),
                15,
            )?;
            let p = &resp["payload"];
            let outcome = p["outcome"].as_str().unwrap_or("unknown");
            if resp["ok"].as_bool().unwrap_or(false) && outcome == "unlocked" {
                let extra = match (p["camera_ms"].as_u64(), p["inference_ms"].as_u64()) {
                    (Some(c), Some(i)) => format!(" camera={c}ms inference={i}ms"),
                    _ => String::new(),
                };
                println!(
                    "Verification succeeded: user={} similarity={:.4} pad_score={:.4} frames={} latency={}ms{}",
                    p["user"].as_str().unwrap_or(&user),
                    p["similarity"].as_f64().unwrap_or(0.0),
                    p["pad_score"].as_f64().unwrap_or(0.0),
                    p["frames"].as_u64().unwrap_or(0),
                    p["latency_ms"].as_u64().unwrap_or(0),
                    extra,
                );
                Ok(EXIT_OK)
            } else {
                let reason = p["reason"]
                    .as_str()
                    .or_else(|| resp["error"].as_str())
                    .unwrap_or(outcome);
                if outcome == "spoof_denied"
                    && let Some(score) = p["pad_score"].as_f64()
                {
                    if let Some(thr) = p["pad_threshold"].as_f64() {
                        eprintln!(
                            "Verification failed: outcome=spoof_denied (pad_score={score:.4} < threshold={thr:.4}; lighting may be too dim or backlit — add light in front of you)"
                        );
                    } else {
                        eprintln!(
                            "Verification failed: outcome=spoof_denied (pad_score={score:.4}; {reason})"
                        );
                    }
                } else if outcome == "no_match"
                    && let Some(sim) = p["similarity"].as_f64()
                {
                    let pad_info = p["pad_score"]
                        .as_f64()
                        .map(|s| format!(", pad_score={s:.4}"))
                        .unwrap_or_default();
                    eprintln!(
                        "Verification failed: outcome=no_match (similarity={sim:.4}{pad_info}; {reason})"
                    );
                } else {
                    eprintln!("Verification failed: outcome={outcome} ({reason})");
                }
                match outcome {
                    "device_error" | "permission_denied" => Ok(EXIT_UNAVAILABLE),
                    _ => Ok(EXIT_REJECTED),
                }
            }
        }
        Commands::List { socket } => {
            let sock = resolve_socket(&cli.config, socket.as_ref(), "ctl.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({"verb": "list", "payload": {}}),
                5,
            )?;
            if !resp["ok"].as_bool().unwrap_or(false) {
                eprintln!(
                    "list failed: {}",
                    resp["error"].as_str().unwrap_or("unknown_error")
                );
                return Ok(EXIT_UNAVAILABLE);
            }
            if let Some(users) = resp["payload"]["users"].as_array() {
                for u in users {
                    if let Some(s) = u.as_str() {
                        println!("{s}");
                    }
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Delete { user, socket } => {
            if let Err(e) = validate_username(&user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "ctl.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "delete",
                    "payload": { "user": user }
                }),
                5,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                println!("Deleted template for '{user}'");
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("delete_failed");
                eprintln!("Delete failed: {err}");
                if err == "permission_denied" {
                    Ok(EXIT_UNAVAILABLE)
                } else {
                    Ok(EXIT_REJECTED)
                }
            }
        }
        Commands::Pause { user, socket } => {
            let target_user = user
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default();
            if let Err(e) = validate_username(&target_user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "auth.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "set_paused",
                    "payload": { "user": target_user, "paused": true }
                }),
                5,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                println!("Miru paused for '{target_user}'");
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("set_paused_failed");
                eprintln!("Failed: {err}");
                Ok(EXIT_UNAVAILABLE)
            }
        }
        Commands::Resume { user, socket } => {
            let target_user = user
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default();
            if let Err(e) = validate_username(&target_user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "auth.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "set_paused",
                    "payload": { "user": target_user, "paused": false }
                }),
                5,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                println!("Miru resumed for '{target_user}'");
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("set_paused_failed");
                eprintln!("Failed: {err}");
                Ok(EXIT_UNAVAILABLE)
            }
        }
        Commands::Attention { mode, user, socket } => {
            let target_user = user
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default();
            if let Err(e) = validate_username(&target_user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let enable = matches!(mode, AttentionMode::On);
            let sock = resolve_socket(&cli.config, socket.as_ref(), "auth.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "set_attention",
                    "payload": { "user": target_user, "require_attention": enable }
                }),
                5,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                println!(
                    "Miru attention gate {} for '{}'",
                    if enable { "enabled" } else { "disabled" },
                    target_user
                );
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("set_attention_failed");
                eprintln!("Failed: {err}");
                if err == "attention_model_unavailable" {
                    Ok(EXIT_REJECTED)
                } else {
                    Ok(EXIT_UNAVAILABLE)
                }
            }
        }
        Commands::Ir { mode, user, socket } => {
            let target_user = user
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default();
            if let Err(e) = validate_username(&target_user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let use_ir = matches!(mode, IrMode::On);
            let sock = resolve_socket(&cli.config, socket.as_ref(), "auth.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "set_ir",
                    "payload": { "user": target_user, "use_ir": use_ir }
                }),
                5,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                let active = resp["payload"]["camera_modality"]
                    .as_str()
                    .unwrap_or(if use_ir { "ir" } else { "rgb" });
                let avail = resp["payload"]["ir_available"].as_bool().unwrap_or(false);
                if use_ir {
                    if avail {
                        println!(
                            "Miru IR camera (experimental) enabled for '{}' (active_modality={active})",
                            target_user
                        );
                    } else {
                        println!(
                            "Miru IR preference enabled for '{}' (no IR camera currently detected; using {active})",
                            target_user
                        );
                    }
                } else {
                    println!(
                        "Miru IR camera disabled for '{}' (active_modality={active})",
                        target_user
                    );
                }
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("set_ir_failed");
                eprintln!("Failed: {err}");
                Ok(EXIT_UNAVAILABLE)
            }
        }
        Commands::WatchUi { socket, user } => {
            let target_user = user
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default();
            if let Err(e) = validate_username(&target_user) {
                eprintln!("Invalid username: {e}");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let sock = resolve_socket(&cli.config, socket.as_ref(), "ui.sock")?;
            let mut stream = UnixStream::connect(&sock).map_err(|e| {
                eprintln!("Daemon unavailable ({}): {e}", sock.display());
                EXIT_UNAVAILABLE
            })?;
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let req = serde_json::json!({
                "verb": "subscribe",
                "payload": { "user": target_user }
            });
            let line = format!("{req}\n");
            if let Err(e) = stream.write_all(line.as_bytes()).and_then(|_| stream.flush()) {
                eprintln!("Socket write failed ({}): {e}", sock.display());
                return Ok(EXIT_UNAVAILABLE);
            }

            let mut reader = BufReader::new(stream);
            let mut stdout = std::io::stdout().lock();
            let mut resp_line = String::new();
            let mut subscribed = false;
            loop {
                resp_line.clear();
                match reader.read_line(&mut resp_line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = resp_line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                            if !subscribed && val.get("event").is_none() {
                                if !val["ok"].as_bool().unwrap_or(false) {
                                    let err = val["error"].as_str().unwrap_or("subscribe_failed");
                                    eprintln!("watch-ui subscribe failed: {err}");
                                    return Ok(EXIT_UNAVAILABLE);
                                }
                                subscribed = true;
                                continue;
                            }
                            if val.get("event").is_some() {
                                if writeln!(stdout, "{trimmed}").is_err() || stdout.flush().is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            Ok(EXIT_OK)
        }
        Commands::SetupPam { service } => {
            if unsafe { libc::geteuid() } != 0 {
                eprintln!("setup-pam requires root (run with sudo or pkexec)");
                return Ok(EXIT_UNAVAILABLE);
            }
            if !has_pam_module() {
                eprintln!("PAM module pam_miru.so is not installed in any standard security directory");
                return Ok(EXIT_UNAVAILABLE);
            }
            let pam_dir = Path::new("/etc/pam.d");
            let authselect_dir = Path::new("/etc/authselect");
            let backup_dir = Path::new("/etc/miru/backup");
            let authselect_avail = is_authselect_available(authselect_dir);

            let use_authselect = match service.as_deref() {
                Some("authselect") => {
                    if !authselect_avail {
                        eprintln!("authselect is not available or not active on this host");
                        return Ok(EXIT_USAGE_CONFIG);
                    }
                    true
                }
                None => authselect_avail,
                Some(svc) => {
                    if let Err(e) = validate_username(svc) {
                        eprintln!("Invalid PAM service '{svc}': {e}");
                        return Ok(EXIT_USAGE_CONFIG);
                    }
                    let target = pam_dir.join(svc);
                    if symlink_points_into(&target, authselect_dir) {
                        if !authselect_avail {
                            eprintln!("{} points into {} but authselect is unavailable", target.display(), authselect_dir.display());
                            return Ok(EXIT_UNAVAILABLE);
                        }
                        true
                    } else {
                        false
                    }
                }
            };

            if use_authselect {
                return setup_authselect_pam(authselect_dir, backup_dir);
            }

            let vendor_pam_dir = Path::new("/usr/lib/pam.d");
            let resolved = match setup_direct_pam_in(
                pam_dir,
                vendor_pam_dir,
                backup_dir,
                service.as_deref(),
            ) {
                Ok(r) => r,
                Err((code, msg)) => {
                    eprintln!("{msg}");
                    return Ok(code);
                }
            };
            let pam_path = pam_dir.join(&resolved.service);
            if resolved.from_vendor {
                println!(
                    "Wired pam_miru.so into {} (copied from {})",
                    pam_path.display(),
                    vendor_pam_dir.join(&resolved.service).display()
                );
            } else {
                println!("Wired pam_miru.so into {}", pam_path.display());
            }
            println!();
            println!("{}", lockscreen_hookup_guide(&resolved.service));
            Ok(EXIT_OK)
        }
        Commands::UnwirePam { service } => {
            if unsafe { libc::geteuid() } != 0 {
                eprintln!("unwire-pam requires root (run with sudo or pkexec)");
                return Ok(EXIT_UNAVAILABLE);
            }
            let pam_dir = Path::new("/etc/pam.d");
            let authselect_dir = Path::new("/etc/authselect");
            let backup_dir = Path::new("/etc/miru/backup");
            let cur_raw = if service.is_none() && is_authselect_available(authselect_dir) {
                read_authselect_current_raw().ok()
            } else {
                None
            };
            if should_unwire_authselect_in(
                pam_dir,
                authselect_dir,
                backup_dir,
                service.as_deref(),
                cur_raw.as_deref(),
            ) {
                if !is_authselect_available(authselect_dir) {
                    eprintln!("authselect is not available to restore profile");
                    return Ok(EXIT_UNAVAILABLE);
                }
                return unwire_authselect_pam(backup_dir);
            }

            match unwire_direct_pam_in(pam_dir, backup_dir, service.as_deref()) {
                Ok((svc, true)) => {
                    println!(
                        "Removed {} (restored {} to vendor default)",
                        pam_dir.join(&svc).display(),
                        pam_dir.display()
                    );
                    Ok(EXIT_OK)
                }
                Ok((svc, false)) => {
                    println!("Removed pam_miru.so from {}", pam_dir.join(&svc).display());
                    Ok(EXIT_OK)
                }
                Err((code, msg)) => {
                    eprintln!("{msg}");
                    Ok(code)
                }
            }
        }
        Commands::MigrateTpmKey { tcti, sealed_path } => {
            let cfg = load_config(&cli.config)?;
            let dst_sealed = sealed_path.unwrap_or_else(|| {
                resolve_sealed_key_path(&cfg.paths.master_key_path, &cfg.paths.templates_dir)
            });
            let tcti_spec = tcti.unwrap_or_else(resolve_tcti_from_env);
            let backend = Tss2EsysBackend::new(tcti_spec);
            match migrate_plaintext_key_with_backend(
                &cfg.paths.master_key_path,
                &dst_sealed,
                &backend,
            ) {
                Ok(loaded) => {
                    println!(
                        "Migrated master key to {} ({})",
                        dst_sealed.display(),
                        loaded.storage
                    );
                    Ok(EXIT_OK)
                }
                Err(e) => {
                    eprintln!("TPM key migration failed: {e}");
                    Ok(EXIT_UNAVAILABLE)
                }
            }
        }
        Commands::Prewarm { reason, socket } => {
            let sock = resolve_socket(&cli.config, socket.as_ref(), "ctl.sock")?;
            let resp = send_socket_request(
                &sock,
                &serde_json::json!({
                    "verb": "prewarm",
                    "payload": { "reason": reason.as_str() }
                }),
                5,
            )?;
            if resp["ok"].as_bool().unwrap_or(false) {
                println!(
                    "Prewarmed camera (ttl={}ms)",
                    resp["payload"]["ttl_ms"].as_u64().unwrap_or(0)
                );
                Ok(EXIT_OK)
            } else {
                let err = resp["error"].as_str().unwrap_or("prewarm_failed");
                eprintln!("Prewarm rejected: {err}");
                match err {
                    "device_error" | "permission_denied" => Ok(EXIT_UNAVAILABLE),
                    _ => Ok(EXIT_REJECTED),
                }
            }
        }
        Commands::Bench { frames, device } => {
            if frames == 0 {
                eprintln!("--frames must be > 0");
                return Ok(EXIT_USAGE_CONFIG);
            }
            let mut cfg = load_config(&cli.config)?;
            if let Some(dev) = device {
                cfg.camera.device = Some(dev);
            }
            let engine = InferenceEngine::from_config(&cfg).map_err(|e| {
                eprintln!("InferenceEngine init failed: {e}");
                EXIT_UNAVAILABLE
            })?;

            let t_open = Instant::now();
            let mut cam = CameraSession::open(&cfg.camera).map_err(|e| {
                eprintln!("Camera open failed: {e}");
                EXIT_UNAVAILABLE
            })?;
            let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
            let dev_path = cam.pin_info().device_path.clone();

            let t_f1 = Instant::now();
            let f1 = cam.next_fresh_frame(4000).map_err(|e| {
                eprintln!("Cold frame f1 capture failed: {e}");
                EXIT_UNAVAILABLE
            })?;
            let f1_cap_ms = t_f1.elapsed().as_secs_f64() * 1000.0;
            let f1_inf = engine
                .infer_frame_with_attention_and_modality(
                    &f1.rgb,
                    f1.width,
                    f1.height,
                    f1.modality,
                    true,
                )
                .map_err(|e| {
                    eprintln!("Inference failed on f1: {e}");
                    EXIT_UNAVAILABLE
                })?;
            let bench_pad_threshold = engine.pad_threshold_for_modality(f1.modality);

            let mut cap_ms_vec = Vec::with_capacity(frames);
            let mut inf_ms_vec = Vec::with_capacity(frames);
            let mut det_ms_vec = Vec::with_capacity(frames);
            let mut rec_ms_vec = Vec::with_capacity(frames);
            let mut pad_ms_vec = Vec::with_capacity(frames);
            let mut pad_scores: Vec<f64> = Vec::with_capacity(frames + 1);
            let mut pad_pass_count = 0usize;
            let mut sample_bbox: Option<[f32; 4]> = None;
            let mut sample_kps5: Option<[[f32; 2]; 5]> = None;
            let mut sample_models: Vec<(String, f32)> = Vec::new();
            let mut detected_count = usize::from(f1_inf.is_some());
            if let Some(ref inf) = f1_inf {
                pad_scores.push(inf.pad_score as f64);
                if inf.pad_score >= bench_pad_threshold {
                    pad_pass_count += 1;
                }
                sample_bbox = Some(inf.detection.bbox_xyxy);
                sample_kps5 = Some(inf.detection.kps5);
                sample_models = inf.pad_model_probs.clone();
            }

            for _ in 0..frames {
                let tc = Instant::now();
                let frm = match cam.next_frame(2000) {
                    Ok(f) => f,
                    Err(face_core::capture::CaptureError::EndOfStream) => break,
                    Err(e) => {
                        cam.close();
                        eprintln!("Frame capture error: {e}");
                        return Ok(EXIT_UNAVAILABLE);
                    }
                };
                cap_ms_vec.push(tc.elapsed().as_secs_f64() * 1000.0);

                let ti = Instant::now();
                match engine.infer_frame_with_attention_and_modality(
                    &frm.rgb,
                    frm.width,
                    frm.height,
                    frm.modality,
                    true,
                ) {
                    Ok(Some(inf)) => {
                        detected_count += 1;
                        inf_ms_vec.push(inf.total_ms);
                        det_ms_vec.push(inf.det_ms);
                        rec_ms_vec.push(inf.rec_ms);
                        pad_ms_vec.push(inf.pad_ms);
                        pad_scores.push(inf.pad_score as f64);
                        if inf.pad_score >= engine.pad_threshold_for_modality(frm.modality) {
                            pad_pass_count += 1;
                        }
                        if sample_bbox.is_none() {
                            sample_bbox = Some(inf.detection.bbox_xyxy);
                            sample_kps5 = Some(inf.detection.kps5);
                            sample_models = inf.pad_model_probs.clone();
                        }
                    }
                    Ok(None) => {
                        inf_ms_vec.push(ti.elapsed().as_secs_f64() * 1000.0);
                    }
                    Err(e) => {
                        cam.close();
                        eprintln!("Inference error: {e}");
                        return Ok(EXIT_UNAVAILABLE);
                    }
                }
            }

            // Synchronously close camera and verify fd closure
            cam.close();
            let self_pid = std::process::id() as i32;
            let self_still_holds = device_holders(&dev_path)
                .into_iter()
                .any(|(pid, _)| pid == self_pid);

            cap_ms_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            inf_ms_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            det_ms_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            rec_ms_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            pad_ms_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

            println!("device: {}", dev_path.display());
            println!("modality: {}", f1.modality.as_str());
            println!("open_ms: {open_ms:.2}");
            println!("cold_f1_ms: {f1_cap_ms:.2}");
            println!(
                "steady_capture_ms: p50={:.2} p95={:.2} (n={})",
                percentile(&cap_ms_vec, 0.50),
                percentile(&cap_ms_vec, 0.95),
                cap_ms_vec.len()
            );
            println!(
                "steady_infer_ms: p50={:.2} p95={:.2} | det_p50={:.2} rec_p50={:.2} pad_p50={:.2} (faces_detected={}/{})",
                percentile(&inf_ms_vec, 0.50),
                percentile(&inf_ms_vec, 0.95),
                percentile(&det_ms_vec, 0.50),
                percentile(&rec_ms_vec, 0.50),
                percentile(&pad_ms_vec, 0.50),
                detected_count,
                cap_ms_vec.len() + 1
            );
            pad_scores.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            println!(
                "pad_score: p50={:.4} threshold={:.4} pass={}/{} models={:?}",
                percentile(&pad_scores, 0.50),
                bench_pad_threshold,
                pad_pass_count,
                detected_count,
                sample_models
            );
            if let Some(bb) = sample_bbox {
                println!(
                    "sample_face: frame={}x{} bbox=[{:.1},{:.1},{:.1},{:.1}] kps5={:?}",
                    f1.width, f1.height, bb[0], bb[1], bb[2], bb[3], sample_kps5
                );
            }
            println!("camera_fd_closed: {}", !self_still_holds);
            if self_still_holds {
                eprintln!("ERROR: camera fd still held by this process after close()");
                return Ok(EXIT_UNAVAILABLE);
            }
            Ok(EXIT_OK)
        }
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            let code = if e.use_stderr() {
                EXIT_USAGE_CONFIG
            } else {
                EXIT_OK
            };
            return ExitCode::from(code);
        }
    };

    match run(cli) {
        Ok(code) | Err(code) => ExitCode::from(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), n));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pam_module_discovery_checks_all_distro_paths() {
        let tmp = TempDirGuard::new("miru_cli_mod_test");
        let missing = tmp.path().join("missing/pam_miru.so");
        let missing_s = missing.to_string_lossy().into_owned();
        assert!(!has_pam_module_in(&[&missing_s]));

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
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"elf").unwrap();
            let ps = p.to_string_lossy().into_owned();
            assert!(has_pam_module_in(&[&missing_s, &ps]), "failed for {rel}");
            std::fs::remove_file(&p).unwrap();
        }

        // Ensure canonical list contains all 9 required multi-distro paths
        for required in [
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
            assert!(PAM_MODULE_PATHS.contains(&required), "missing {required}");
        }
    }

    #[test]
    fn candidate_auto_detect_order_prefers_lockers_then_greeters() {
        assert_eq!(
            PAM_CANDIDATES,
            &[
                "omarchy-lock-password",
                "hyprlock",
                "swaylock",
                "cosmic-greeter",
                "cinnamon-screensaver",
                "gdm-password",
                "sddm",
                "kde",
            ]
        );

        let tmp = TempDirGuard::new("miru_cli_cand_test");
        let pam_dir = tmp.path().join("etc/pam.d");
        let vendor_dir = tmp.path().join("usr/lib/pam.d");
        std::fs::create_dir_all(&pam_dir).unwrap();
        std::fs::create_dir_all(&vendor_dir).unwrap();

        std::fs::write(pam_dir.join("kde"), "auth include system-auth\n").unwrap();
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, None),
            Some(ResolvedPamService {
                service: "kde".to_string(),
                from_vendor: false,
            })
        );

        std::fs::write(pam_dir.join("gdm-password"), "@include common-auth\n").unwrap();
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, None),
            Some(ResolvedPamService {
                service: "gdm-password".to_string(),
                from_vendor: false,
            })
        );

        std::fs::write(pam_dir.join("cinnamon-screensaver"), "@include common-auth\n").unwrap();
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, None),
            Some(ResolvedPamService {
                service: "cinnamon-screensaver".to_string(),
                from_vendor: false,
            })
        );

        std::fs::write(pam_dir.join("cosmic-greeter"), "@include common-auth\n").unwrap();
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, None),
            Some(ResolvedPamService {
                service: "cosmic-greeter".to_string(),
                from_vendor: false,
            })
        );

        // Explicit service overrides auto-detect order
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, Some("kde")),
            Some(ResolvedPamService {
                service: "kde".to_string(),
                from_vendor: false,
            })
        );
        assert!(resolve_pam_service_in(&pam_dir, &vendor_dir, Some("../etc/passwd")).is_none());
    }

    #[test]
    fn inject_direct_pam_handles_include_common_auth_and_is_idempotent() {
        let ubuntu_gdm = "\
#%PAM-1.0
auth    requisite       pam_nologin.so
auth    required        pam_succeed_if.so user != root quiet_success
@include common-auth
auth    optional        pam_gnome_keyring.so
";
        let wired = inject_direct_pam(ubuntu_gdm, "auth       sufficient                  pam_miru.so");
        let lines: Vec<&str> = wired.lines().collect();
        let miru_idx = lines.iter().position(|l| l.contains("pam_miru.so")).unwrap();
        let nologin_idx = lines.iter().position(|l| l.contains("pam_nologin.so")).unwrap();
        let succeed_idx = lines.iter().position(|l| l.contains("pam_succeed_if.so")).unwrap();
        let common_idx = lines.iter().position(|l| l.contains("@include common-auth")).unwrap();
        assert!(nologin_idx < miru_idx);
        assert!(succeed_idx < miru_idx);
        assert_eq!(miru_idx + 1, common_idx);

        // Idempotent when re-run and strips legacy pam_faceunlock.so / pam_glance.so
        let with_legacy = format!(
            "auth sufficient pam_faceunlock.so\nauth sufficient pam_glance.so\n{wired}"
        );
        let rewired = inject_direct_pam(&with_legacy, "auth       sufficient                  pam_miru.so");
        assert_eq!(rewired, wired);
        assert_eq!(rewired.matches("pam_miru.so").count(), 1);

        // Strip cleans up cleanly
        let unwired = strip_pam_miru(&rewired);
        assert_eq!(unwired, ubuntu_gdm);
    }

    #[test]
    fn inject_direct_pam_falls_back_to_pam_header_or_line_zero() {
        let arch_pam = "#%PAM-1.0\nauth required pam_unix.so\n";
        let wired = inject_direct_pam(arch_pam, "auth       sufficient                  pam_miru.so");
        let lines: Vec<&str> = wired.lines().collect();
        assert_eq!(lines[0], "#%PAM-1.0");
        assert_eq!(lines[1], "auth       sufficient                  pam_miru.so");
        assert_eq!(lines[2], "auth required pam_unix.so");

        let bare = "auth required pam_unix.so\n";
        let wired_bare = inject_direct_pam(bare, "auth       sufficient                  pam_miru.so");
        let bare_lines: Vec<&str> = wired_bare.lines().collect();
        assert_eq!(bare_lines[0], "auth       sufficient                  pam_miru.so");
        assert_eq!(bare_lines[1], "auth required pam_unix.so");
    }

    #[test]
    fn inject_authselect_pam_inserts_before_fprintd_unix_or_conditional_auth() {
        let fedora_tpl = "\
# Generated by authselect
auth        required                                     pam_env.so
auth        required                                     pam_faildelay.so delay=2000000
{if \"with-fingerprint\":auth        sufficient                                   pam_fprintd.so}
auth        sufficient                                   pam_unix.so try_first_pass
";
        let wired = inject_authselect_pam(fedora_tpl);
        let lines: Vec<&str> = wired.lines().collect();
        let miru_idx = lines.iter().position(|l| l.contains("pam_miru.so")).unwrap();
        let fprintd_idx = lines.iter().position(|l| l.contains("pam_fprintd.so")).unwrap();
        let env_idx = lines.iter().position(|l| l.contains("pam_env.so")).unwrap();
        assert!(env_idx < miru_idx);
        assert_eq!(miru_idx + 1, fprintd_idx);

        // Re-running is idempotent
        assert_eq!(inject_authselect_pam(&wired), wired);

        // Without fprintd, inserts before conditional {if ...:auth or pam_unix.so
        let no_fprintd = "\
auth        required                                     pam_env.so
{if not \"without-nullok\":auth sufficient pam_unix.so}
";
        let wired2 = inject_authselect_pam(no_fprintd);
        let l2: Vec<&str> = wired2.lines().collect();
        assert_eq!(l2[1], AUTHSELECT_PAM_LINE);
        assert!(l2[2].contains("pam_unix.so"));
    }

    #[test]
    fn authselect_raw_parsing_backup_and_restore_planning() {
        assert_eq!(
            parse_authselect_raw("local with-silent-lastlog with-fingerprint\n"),
            Some((
                "local".to_string(),
                vec![
                    "with-silent-lastlog".to_string(),
                    "with-fingerprint".to_string()
                ]
            ))
        );
        assert_eq!(parse_authselect_raw("   \n"), None);

        // First setup on stock profile backs up original and creates custom/miru from it
        let p1 = plan_authselect_setup("sssd with-mkhomedir", None).unwrap();
        assert_eq!(p1.backup_to_write.as_deref(), Some("sssd with-mkhomedir"));
        assert_eq!(p1.create_base_profile.as_deref(), Some("sssd"));
        assert_eq!(p1.select_features, vec!["with-mkhomedir"]);

        // Re-run when already custom/miru preserves backup and uses backed-up base
        let p2 = plan_authselect_setup("custom/miru with-mkhomedir", Some("sssd with-mkhomedir\n"))
            .unwrap();
        assert_eq!(p2.backup_to_write, None);
        assert_eq!(p2.create_base_profile.as_deref(), Some("sssd"));
        assert_eq!(p2.select_features, vec!["with-mkhomedir"]);

        // Restore uses backup or defaults to local
        assert_eq!(
            plan_authselect_restore(Some("sssd with-mkhomedir\n")),
            ("sssd".to_string(), vec!["with-mkhomedir".to_string()])
        );
        assert_eq!(plan_authselect_restore(None), ("local".to_string(), vec![]));
        assert_eq!(
            plan_authselect_restore(Some("custom/miru")),
            ("local".to_string(), vec![])
        );
    }

    #[test]
    fn symlink_and_unwire_authselect_detection() {
        let tmp = TempDirGuard::new("miru_cli_authsel_test");
        let pam_dir = tmp.path().join("etc/pam.d");
        let authsel_dir = tmp.path().join("etc/authselect");
        let backup_dir = tmp.path().join("etc/miru/backup");
        std::fs::create_dir_all(&pam_dir).unwrap();
        std::fs::create_dir_all(&authsel_dir).unwrap();
        std::fs::create_dir_all(&backup_dir).unwrap();

        std::fs::write(authsel_dir.join("password-auth"), "auth required pam_unix.so\n").unwrap();
        std::os::unix::fs::symlink(
            authsel_dir.join("password-auth"),
            pam_dir.join("password-auth"),
        )
        .unwrap();
        std::fs::write(pam_dir.join("gdm-password"), "auth substack password-auth\n").unwrap();

        assert!(symlink_points_into(&pam_dir.join("password-auth"), &authsel_dir));
        assert!(!symlink_points_into(&pam_dir.join("gdm-password"), &authsel_dir));

        assert!(should_unwire_authselect_in(
            &pam_dir,
            &authsel_dir,
            &backup_dir,
            Some("password-auth"),
            None,
        ));
        assert!(!should_unwire_authselect_in(
            &pam_dir,
            &authsel_dir,
            &backup_dir,
            Some("gdm-password"),
            None,
        ));
        assert!(should_unwire_authselect_in(
            &pam_dir,
            &authsel_dir,
            &backup_dir,
            None,
            Some("custom/miru with-silent-lastlog"),
        ));
    }

    #[test]
    fn authselect_create_profile_omits_overwrite_and_cleans_existing_custom_dir() {
        let args = authselect_create_profile_args("local");
        assert!(!args.contains(&"--overwrite"));
        assert_eq!(
            args,
            [
                "create-profile",
                "miru",
                "-b",
                "local",
                "--symlink-meta",
                "--symlink-nsswitch",
                "--symlink-dconf",
            ]
        );

        let tmp = TempDirGuard::new("miru_cli_authsel_clean_test");
        let custom_dir = tmp.path().join("custom/miru");
        // Missing dir succeeds
        prepare_authselect_custom_dir(&custom_dir).unwrap();

        // Existing dir with files is cleanly removed
        std::fs::create_dir_all(&custom_dir).unwrap();
        std::fs::write(custom_dir.join("password-auth"), "stale\n").unwrap();
        assert!(custom_dir.exists());
        prepare_authselect_custom_dir(&custom_dir).unwrap();
        assert!(!custom_dir.exists());
    }

    #[test]
    fn vendor_usr_lib_pam_fallback_and_unwire_cleanup() {
        let tmp = TempDirGuard::new("miru_cli_vendor_pam_test");
        let pam_dir = tmp.path().join("etc/pam.d");
        let vendor_dir = tmp.path().join("usr/lib/pam.d");
        let backup_dir = tmp.path().join("etc/miru/backup");
        std::fs::create_dir_all(&pam_dir).unwrap();
        std::fs::create_dir_all(&vendor_dir).unwrap();

        let kde_vendor = "#%PAM-1.0\nauth include system-auth\n";
        std::fs::write(vendor_dir.join("kde"), kde_vendor).unwrap();

        // 1. Auto-detect falls back to /usr/lib/pam.d/kde when /etc/pam.d/ has no candidates
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, None),
            Some(ResolvedPamService {
                service: "kde".to_string(),
                from_vendor: true,
            })
        );

        // 2. /etc/pam.d/ takes priority over /usr/lib/pam.d/ across all PAM_CANDIDATES
        std::fs::write(pam_dir.join("sddm"), "#%PAM-1.0\nauth include system-login\n").unwrap();
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, None),
            Some(ResolvedPamService {
                service: "sddm".to_string(),
                from_vendor: false,
            })
        );

        // 3. Explicit --service kde falls back to /usr/lib/pam.d/kde even when /etc/pam.d/sddm exists
        assert_eq!(
            resolve_pam_service_in(&pam_dir, &vendor_dir, Some("kde")),
            Some(ResolvedPamService {
                service: "kde".to_string(),
                from_vendor: true,
            })
        );

        // 4. Wiring from /usr/lib/pam.d/kde copies file, creates marker, and injects pam_miru.so
        let resolved =
            setup_direct_pam_in(&pam_dir, &vendor_dir, &backup_dir, Some("kde")).unwrap();
        assert!(resolved.from_vendor);
        assert_eq!(resolved.service, "kde");
        assert!(pam_dir.join("kde").is_file());
        let marker = vendor_marker_path(&backup_dir, "kde");
        assert!(marker.is_file());
        let wired_kde = std::fs::read_to_string(pam_dir.join("kde")).unwrap();
        assert!(wired_kde.contains("pam_miru.so allow_setuid service=kde"));
        assert!(wired_kde.contains("auth include system-auth"));
        assert_eq!(
            std::fs::read_to_string(backup_dir.join("pam.service"))
                .unwrap()
                .trim(),
            "kde"
        );

        // Re-running setup-pam is idempotent and preserves vendor marker (no pre-miru clutter)
        let resolved_again =
            setup_direct_pam_in(&pam_dir, &vendor_dir, &backup_dir, Some("kde")).unwrap();
        assert!(!resolved_again.from_vendor);
        assert!(marker.is_file());
        assert!(!backup_dir.join("pam.kde.pre-miru").exists());
        assert_eq!(
            std::fs::read_to_string(pam_dir.join("kde")).unwrap(),
            wired_kde
        );

        // 5. unwire-pam (with no --service) uses pam.service, removes /etc/pam.d/kde + marker,
        //    leaves /etc/pam.d/sddm and /usr/lib/pam.d/kde untouched.
        let (unwired_svc, removed_copy) = unwire_direct_pam_in(&pam_dir, &backup_dir, None).unwrap();
        assert_eq!(unwired_svc, "kde");
        assert!(removed_copy);
        assert!(!pam_dir.join("kde").exists());
        assert!(!marker.exists());
        assert!(!backup_dir.join("pam.service").exists());
        assert!(pam_dir.join("sddm").is_file());
        assert_eq!(
            std::fs::read_to_string(vendor_dir.join("kde")).unwrap(),
            kde_vendor
        );
    }

    #[test]
    fn lockscreen_hookup_guide_covers_all_targets() {
        let targets = [
            ("gdm-password", "GNOME / GDM"),
            ("cinnamon-screensaver", "Cinnamon"),
            ("cosmic-greeter", "COSMIC"),
            ("sddm", "SDDM"),
            ("kde", "KDE Plasma"),
            ("authselect", "authselect"),
            ("hyprlock", "Hyprlock"),
            ("omarchy-lock-password", "Omarchy"),
        ];
        for (target, expected_label) in targets {
            let guide = lockscreen_hookup_guide_inner(target, false);
            assert!(
                guide.contains(expected_label),
                "missing label '{expected_label}' in guide for {target}:\n{guide}"
            );
            assert!(
                guide.contains("no custom lock screen needed"),
                "missing PAM plug-in assurance in guide for {target}"
            );
            assert!(
                guide.contains("empty password field"),
                "missing empty password trigger hint in guide for {target}"
            );
            assert!(
                guide.contains("instant fallback"),
                "missing password fallback note in guide for {target}"
            );
            assert!(
                guide.contains("miru-enroll --user <user>")
                    && guide.contains("sudo miru enroll --user <user>"),
                "missing enroll instructions in guide for {target}"
            );
            assert!(
                guide.contains("miru-indicator &"),
                "missing miru-indicator hint in guide for {target}"
            );
            assert!(
                guide.contains("miru status") && guide.contains("sudo miru unwire-pam"),
                "missing status/unwire commands in guide for {target}"
            );
        }

        // Issue #2 regression: Omarchy 4.x Quickshell lock does not trigger
        // omarchy-lock-password on empty password, so guide must be accurate
        // and cover omarchy-lock-fingerprint too.
        let omarchy4_pw = lockscreen_hookup_guide_inner("omarchy-lock-password", true);
        assert!(
            omarchy4_pw.contains("Quickshell") && omarchy4_pw.contains("omarchy-lock-fingerprint"),
            "Omarchy 4.x guide should explain Quickshell behavior:\n{omarchy4_pw}"
        );
        assert!(
            !omarchy4_pw.contains("empty password field"),
            "Omarchy 4.x guide must not mislead users with empty-password hint:\n{omarchy4_pw}"
        );
        let omarchy4_fp = lockscreen_hookup_guide_inner("omarchy-lock-fingerprint", true);
        assert!(
            omarchy4_fp.contains("omarchy-lock-fingerprint") && omarchy4_fp.contains("backs off"),
            "omarchy-lock-fingerprint guide should describe wake-biometric and backoff:\n{omarchy4_fp}"
        );

        let generic = lockscreen_hookup_guide("my-custom-pam");
        assert!(generic.contains("my-custom-pam"));
        assert!(generic.contains("sudo miru unwire-pam"));
    }

    #[test]
    fn cli_parses_ir_on_and_off_subcommands() {
        let on = Cli::try_parse_from(["miru", "ir", "on", "--user", "alice"]).unwrap();
        assert!(matches!(
            on.command,
            Commands::Ir {
                mode: IrMode::On,
                user: Some(ref u),
                ..
            } if u == "alice"
        ));
        let off = Cli::try_parse_from(["miru", "ir", "off", "--socket", "/tmp/auth.sock"]).unwrap();
        assert!(matches!(
            off.command,
            Commands::Ir {
                mode: IrMode::Off,
                user: None,
                socket: Some(ref s),
            } if s == Path::new("/tmp/auth.sock")
        ));
    }
}
