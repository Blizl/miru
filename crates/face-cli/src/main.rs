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
use face_core::store::validate_username;
use serde_json::Value;

const EXIT_OK: u8 = 0;
const EXIT_REJECTED: u8 = 1;
const EXIT_USAGE_CONFIG: u8 = 2;
const EXIT_UNAVAILABLE: u8 = 3;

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

fn resolve_pam_service(explicit: Option<&str>) -> Option<String> {
    if let Some(svc) = explicit {
        if validate_username(svc).is_ok() && Path::new("/etc/pam.d").join(svc).is_file() {
            return Some(svc.to_string());
        }
        return None;
    }
    for &svc in &[
        "omarchy-lock-password",
        "hyprlock",
        "swaylock",
        "gdm-password",
        "sddm",
        "kde",
    ] {
        if Path::new("/etc/pam.d").join(svc).is_file() {
            return Some(svc.to_string());
        }
    }
    None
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
                    let split = match (cam, inf) {
                        (Some(c), Some(i)) => format!(" [camera={c}ms miru={i}ms]"),
                        _ => String::new(),
                    };
                    match (sim, pad) {
                        (Some(s), Some(p)) => println!("last_verdict: {outcome} (sim={s:.3} pad={p:.2} {lat}ms{split})"),
                        (None, Some(p)) => println!("last_verdict: {outcome} (pad={p:.2} {lat}ms{split})"),
                        _ => println!("last_verdict: {outcome} ({lat}ms{split})"),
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
                println!(
                    "Enrolled user '{}' ({} captures kept) -> {}",
                    p["user"].as_str().unwrap_or(&user),
                    p["captures"].as_u64().unwrap_or(0),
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
                eprintln!("Verification failed: outcome={outcome} ({reason})");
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
            let has_mod = Path::new("/usr/lib/security/pam_miru.so").is_file()
                || Path::new("/lib/security/pam_miru.so").is_file()
                || Path::new("/lib64/security/pam_miru.so").is_file();
            if !has_mod {
                eprintln!("PAM module pam_miru.so is not installed in /usr/lib/security/");
                return Ok(EXIT_UNAVAILABLE);
            }
            let svc = match resolve_pam_service(service.as_deref()) {
                Some(s) => s,
                None => {
                    eprintln!("Could not detect a lock-screen PAM service in /etc/pam.d/ (pass --service <name>)");
                    return Ok(EXIT_USAGE_CONFIG);
                }
            };
            let pam_path = PathBuf::from("/etc/pam.d").join(&svc);
            let backup_dir = Path::new("/etc/miru/backup");
            let _ = std::fs::create_dir_all(backup_dir);
            let backup_path = backup_dir.join(format!("pam.{svc}.pre-miru"));
            if !backup_path.exists() {
                if let Err(e) = std::fs::copy(&pam_path, &backup_path) {
                    eprintln!("Failed to back up {}: {e}", pam_path.display());
                    return Ok(EXIT_UNAVAILABLE);
                }
            }
            let raw = match std::fs::read_to_string(&pam_path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Failed to read {}: {e}", pam_path.display());
                    return Ok(EXIT_UNAVAILABLE);
                }
            };
            let mut out: Vec<String> = Vec::new();
            let mut inserted = false;
            for line in raw.lines() {
                if line.contains("pam_miru.so")
                    || line.contains("pam_faceunlock.so")
                    || line.contains("pam_glance.so")
                {
                    continue;
                }
                out.push(line.to_string());
                if !inserted && line.trim_start().starts_with("#%PAM") {
                    out.push("auth       sufficient                  pam_miru.so".to_string());
                    inserted = true;
                }
            }
            if !inserted {
                out.insert(
                    0,
                    "auth       sufficient                  pam_miru.so".to_string(),
                );
            }
            let content = format!("{}\n", out.join("\n"));
            let tmp_path = pam_path.with_extension("miru.tmp");
            if let Err(e) = std::fs::write(&tmp_path, content)
                .and_then(|_| std::fs::rename(&tmp_path, &pam_path))
            {
                let _ = std::fs::remove_file(&tmp_path);
                eprintln!("Failed to write {}: {e}", pam_path.display());
                return Ok(EXIT_UNAVAILABLE);
            }
            let _ = std::fs::write(backup_dir.join("pam.service"), format!("{svc}\n"));
            println!("Wired pam_miru.so into {}", pam_path.display());
            Ok(EXIT_OK)
        }
        Commands::UnwirePam { service } => {
            if unsafe { libc::geteuid() } != 0 {
                eprintln!("unwire-pam requires root (run with sudo or pkexec)");
                return Ok(EXIT_UNAVAILABLE);
            }
            let svc = match resolve_pam_service(service.as_deref()) {
                Some(s) => s,
                None => {
                    eprintln!("Could not detect a lock-screen PAM service in /etc/pam.d/ (pass --service <name>)");
                    return Ok(EXIT_USAGE_CONFIG);
                }
            };
            let pam_path = PathBuf::from("/etc/pam.d").join(&svc);
            let raw = match std::fs::read_to_string(&pam_path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Failed to read {}: {e}", pam_path.display());
                    return Ok(EXIT_UNAVAILABLE);
                }
            };
            let filtered: Vec<&str> = raw
                .lines()
                .filter(|l| !l.contains("pam_miru.so"))
                .collect();
            let content = format!("{}\n", filtered.join("\n"));
            let tmp_path = pam_path.with_extension("miru.tmp");
            if let Err(e) = std::fs::write(&tmp_path, content)
                .and_then(|_| std::fs::rename(&tmp_path, &pam_path))
            {
                let _ = std::fs::remove_file(&tmp_path);
                eprintln!("Failed to write {}: {e}", pam_path.display());
                return Ok(EXIT_UNAVAILABLE);
            }
            println!("Removed pam_miru.so from {}", pam_path.display());
            Ok(EXIT_OK)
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
            let f1_inf = engine.infer_frame(&f1.rgb, f1.width, f1.height).map_err(|e| {
                eprintln!("Inference failed on f1: {e}");
                EXIT_UNAVAILABLE
            })?;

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
                if inf.pad_score >= engine.pad_threshold() {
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
                match engine.infer_frame(&frm.rgb, frm.width, frm.height) {
                    Ok(Some(inf)) => {
                        detected_count += 1;
                        inf_ms_vec.push(inf.total_ms);
                        det_ms_vec.push(inf.det_ms);
                        rec_ms_vec.push(inf.rec_ms);
                        pad_ms_vec.push(inf.pad_ms);
                        pad_scores.push(inf.pad_score as f64);
                        if inf.pad_score >= engine.pad_threshold() {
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
                engine.pad_threshold(),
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
