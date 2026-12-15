use std::ffi::{CStr, CString};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

use core::ffi::{c_char, c_int, c_void};
use serde::Deserialize;

const PAM_SUCCESS: c_int = 0;
const PAM_AUTH_ERR: c_int = 7;
const PAM_AUTHINFO_UNAVAIL: c_int = 9;
const PAM_IGNORE: c_int = 25;

const PAM_SILENT: c_int = 0x8000;

const PAM_SERVICE: c_int = 1;
const PAM_TTY: c_int = 3;
const PAM_RHOST: c_int = 4;
const PAM_CONV: c_int = 5;
const PAM_AUTHTOK: c_int = 6;

const PAM_TEXT_INFO: c_int = 4;

const DEFAULT_SOCKET_PATH: &str = "/run/miru/auth.sock";
const DEFAULT_TIMEOUT_SECS: u64 = 10;
const MAX_SERVICES: usize = 8;
const MAX_AUTH_RESPONSE_BYTES: usize = 64 * 1024;

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_get_item(pamh: *const c_void, item_type: c_int, item: *mut *const c_void) -> c_int;
    fn pam_get_user(pamh: *mut c_void, user: *mut *const c_char, prompt: *const c_char) -> c_int;
}

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = unsafe extern "C" fn(
    num_msg: c_int,
    msg: *const *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<PamConvFn>,
    appdata_ptr: *mut c_void,
}

#[derive(Debug, Clone)]
struct ModuleArgs {
    socket: String,
    timeout_secs: u64,
    allow_setuid: bool,
    services: Vec<String>,
    no_flash: bool,
    allow_user_socket: bool,
    debug: bool,
}

impl Default for ModuleArgs {
    fn default() -> Self {
        Self {
            socket: DEFAULT_SOCKET_PATH.to_string(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            allow_setuid: false,
            services: Vec::new(),
            no_flash: false,
            allow_user_socket: false,
            debug: false,
        }
    }
}

fn parse_module_args(raw_args: &[&str]) -> ModuleArgs {
    let mut args = ModuleArgs::default();
    for &arg in raw_args {
        if let Some(val) = arg.strip_prefix("socket=") {
            if !val.is_empty() {
                args.socket = val.to_string();
            }
        } else if let Some(val) = arg.strip_prefix("timeout=") {
            if let Ok(secs) = val.parse::<u64>() {
                args.timeout_secs = secs.clamp(1, 60);
            }
        } else if arg == "allow_setuid" {
            args.allow_setuid = true;
        } else if let Some(val) = arg.strip_prefix("service=") {
            if !val.is_empty() && args.services.len() < MAX_SERVICES {
                args.services.push(val.to_string());
            }
        } else if arg == "no_flash" {
            args.no_flash = true;
        } else if arg == "allow_user_socket" {
            args.allow_user_socket = true;
        } else if arg == "debug" {
            args.debug = true;
        }
    }
    args
}

unsafe fn extract_c_args(argc: c_int, argv: *const *const c_char) -> Vec<String> {
    if argc <= 0 || argv.is_null() {
        return Vec::new();
    }
    let count = argc as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: `argv` has `argc` elements per PAM contract.
        let ptr = unsafe { *argv.add(i) };
        if !ptr.is_null() {
            // SAFETY: PAM module args are NUL-terminated C strings.
            if let Ok(s) = unsafe { CStr::from_ptr(ptr) }.to_str() {
                out.push(s.to_string());
            }
        }
    }
    out
}

unsafe fn has_nonempty_pam_item(pamh: *const c_void, item_type: c_int) -> bool {
    let mut ptr: *const c_void = ptr::null();
    // SAFETY: `pamh` is valid PAM handle.
    let rc = unsafe { pam_get_item(pamh, item_type, &mut ptr) };
    if rc != PAM_SUCCESS || ptr.is_null() {
        return false;
    }
    // SAFETY: PAM string items are NUL-terminated C strings.
    !unsafe { CStr::from_ptr(ptr.cast::<c_char>()) }
        .to_bytes()
        .is_empty()
}

unsafe fn get_pam_str_item(pamh: *const c_void, item_type: c_int) -> Option<String> {
    let mut ptr: *const c_void = ptr::null();
    // SAFETY: `pamh` is valid PAM handle.
    let rc = unsafe { pam_get_item(pamh, item_type, &mut ptr) };
    if rc != PAM_SUCCESS || ptr.is_null() {
        return None;
    }
    // SAFETY: PAM string items are NUL-terminated C strings.
    let cstr = unsafe { CStr::from_ptr(ptr.cast::<c_char>()) };
    Some(cstr.to_string_lossy().into_owned())
}

fn emit_pam_info(pamh: *const c_void, message: &str) {
    let mut conv_ptr: *const c_void = ptr::null();
    // SAFETY: `pamh` is a valid PAM handle.
    let rc = unsafe { pam_get_item(pamh, PAM_CONV, &mut conv_ptr) };
    if rc != PAM_SUCCESS || conv_ptr.is_null() {
        return;
    }
    // SAFETY: `PAM_CONV` points to `struct pam_conv`.
    let conv = unsafe { &*(conv_ptr.cast::<PamConv>()) };
    let Some(conv_fn) = conv.conv else {
        return;
    };
    let Ok(c_msg) = CString::new(message) else {
        return;
    };
    let msg_struct = PamMessage {
        msg_style: PAM_TEXT_INFO,
        msg: c_msg.as_ptr(),
    };
    let msg_arr: [*const PamMessage; 1] = [&msg_struct];
    let mut resp: *mut PamResponse = ptr::null_mut();
    // SAFETY: calling application-provided PAM conversation callback with 1 message.
    let conv_rc = unsafe { conv_fn(1, msg_arr.as_ptr(), &mut resp, conv.appdata_ptr) };
    if conv_rc == PAM_SUCCESS && !resp.is_null() {
        // SAFETY: per Linux-PAM convention, application allocates `resp` array with malloc.
        unsafe {
            if !(*resp).resp.is_null() {
                libc::free((*resp).resp.cast::<c_void>());
            }
            libc::free(resp.cast::<c_void>());
        }
    }
}

fn is_local_tty(tty: &str) -> bool {
    tty.starts_with("/dev/tty")
        || tty.starts_with("/dev/pts/")
        || tty.starts_with("tty")
        || tty.starts_with("pts/")
}

fn is_batch_comm(comm: &str) -> bool {
    matches!(
        comm.trim(),
        "cron" | "crond" | "atd" | "anacron"
    )
}

fn has_local_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

fn lstat_path(path: &Path) -> Option<libc::stat> {
    let c_path = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `st` is valid `libc::stat`.
    let rc = unsafe { libc::lstat(c_path.as_ptr(), &mut st) };
    if rc == 0 { Some(st) } else { None }
}

fn validate_socket_security(sock_path: &Path, allow_user_socket: bool) -> Result<(), &'static str> {
    let path_str = sock_path.to_str().ok_or("non-utf8 socket path")?;
    if path_str.is_empty() || path_str.len() >= 107 {
        return Err("invalid socket path length");
    }
    let parent = sock_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or("socket path missing parent directory")?;

    // SAFETY: `getuid()` / `geteuid()` are infallible.
    let ruid = unsafe { libc::getuid() };
    let euid = unsafe { libc::geteuid() };

    let parent_st = lstat_path(parent).ok_or("failed to lstat socket parent directory")?;
    if (parent_st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err("socket parent is not a directory");
    }
    if (parent_st.st_mode & 0o022) != 0 {
        return Err("socket parent directory is group/world writable");
    }
    let parent_owner_ok = if allow_user_socket {
        parent_st.st_uid == 0 || (parent_st.st_uid == ruid && ruid == euid)
    } else {
        parent_st.st_uid == 0
    };
    if !parent_owner_ok {
        return Err("untrusted socket parent directory owner");
    }

    let sock_st = lstat_path(sock_path).ok_or("failed to lstat auth socket")?;
    if (sock_st.st_mode & libc::S_IFMT) != libc::S_IFSOCK {
        return Err("auth socket path is not a unix socket");
    }
    let sock_owner_ok = if allow_user_socket {
        sock_st.st_uid == 0 || (sock_st.st_uid == ruid && ruid == euid)
    } else {
        sock_st.st_uid == 0
    };
    if !sock_owner_ok {
        return Err("untrusted auth socket owner");
    }

    Ok(())
}

#[derive(Debug, Deserialize)]
struct AuthResponse {
    ok: bool,
    #[serde(default)]
    payload: Option<AuthResponsePayload>,
}

#[derive(Debug, Deserialize)]
struct AuthResponsePayload {
    #[serde(default)]
    outcome: String,
}

fn map_daemon_response(line: &str) -> c_int {
    let Ok(resp) = serde_json::from_str::<AuthResponse>(line.trim()) else {
        return PAM_AUTHINFO_UNAVAIL;
    };
    let outcome = resp
        .payload
        .as_ref()
        .map(|p| p.outcome.as_str())
        .unwrap_or("");
    if resp.ok && outcome == "unlocked" {
        return PAM_SUCCESS;
    }
    match outcome {
        "no_match" | "spoof_denied" | "flash_failed" | "locked_out" | "timed_out" => PAM_AUTH_ERR,
        "no_face" | "no_attention" => PAM_IGNORE,
        "device_error" | "permission_denied" | "modality_mismatch" | "ir_emitter_off" => {
            PAM_AUTHINFO_UNAVAIL
        }
        _ => PAM_AUTHINFO_UNAVAIL,
    }
}

macro_rules! dbg_log {
    ($args:expr, $($tt:tt)*) => {
        if $args.debug {
            let _ = writeln!(std::io::stderr(), "[pam_miru] {}", format_args!($($tt)*));
        }
    };
}

fn read_auth_response_line(
    stream: &mut UnixStream,
    deadline: Instant,
    args: &ModuleArgs,
) -> Option<String> {
    let mut resp_buf: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    loop {
        let now = Instant::now();
        if now >= deadline {
            dbg_log!(args, "daemon response deadline exceeded");
            return None;
        }
        let remaining = deadline.saturating_duration_since(now);
        let sock_timeout = remaining.max(Duration::from_millis(1));
        if let Err(e) = stream.set_read_timeout(Some(sock_timeout)) {
            dbg_log!(args, "set_read_timeout failed: {e}");
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => {
                if resp_buf.is_empty() {
                    dbg_log!(args, "daemon closed socket without response");
                    return None;
                }
                break;
            }
            Ok(n) => {
                if let Some(nl_pos) = chunk[..n].iter().position(|&b| b == b'\n') {
                    if resp_buf.len() + nl_pos > MAX_AUTH_RESPONSE_BYTES {
                        dbg_log!(args, "daemon response exceeded {} bytes", MAX_AUTH_RESPONSE_BYTES);
                        return None;
                    }
                    resp_buf.extend_from_slice(&chunk[..nl_pos]);
                    break;
                }
                if resp_buf.len() + n > MAX_AUTH_RESPONSE_BYTES {
                    dbg_log!(args, "daemon response exceeded {} bytes", MAX_AUTH_RESPONSE_BYTES);
                    return None;
                }
                resp_buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) => {
                dbg_log!(args, "socket read failed: {e}");
                return None;
            }
        }
    }
    match String::from_utf8(resp_buf) {
        Ok(s) => Some(s),
        Err(_) => {
            dbg_log!(args, "daemon response was not valid UTF-8");
            None
        }
    }
}

fn pam_sm_authenticate_inner(
    pamh: *mut c_void,
    flags: c_int,
    argc: c_int,
    argv: *const *const c_char,
) -> c_int {
    if pamh.is_null() {
        return PAM_AUTHINFO_UNAVAIL;
    }

    // SAFETY: `argc`/`argv` come from libpam.
    let raw_args = unsafe { extract_c_args(argc, argv) };
    let str_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
    let args = parse_module_args(&str_refs);

    // 1. Pre-check PAM_AUTHTOK: never stall when caller already supplied a password.
    // SAFETY: `pamh` is valid.
    if unsafe { has_nonempty_pam_item(pamh, PAM_AUTHTOK) } {
        dbg_log!(args, "PAM_AUTHTOK already set; returning PAM_IGNORE");
        return PAM_IGNORE;
    }

    // 2. Reject remote sessions.
    // SAFETY: `pamh` is valid.
    if let Some(rhost) = unsafe { get_pam_str_item(pamh, PAM_RHOST) }
        && !rhost.is_empty()
        && rhost != "localhost"
    {
        dbg_log!(args, "remote PAM_RHOST='{}'; returning PAM_IGNORE", rhost);
        return PAM_IGNORE;
    }

    // 3. Setuid guard.
    // SAFETY: `getuid()` / `geteuid()` are infallible.
    let ruid = unsafe { libc::getuid() };
    let euid = unsafe { libc::geteuid() };
    if ruid != euid && !args.allow_setuid {
        dbg_log!(args, "setuid mismatch without allow_setuid; returning PAM_IGNORE");
        return PAM_IGNORE;
    }

    // 4. Service allowlist check.
    // SAFETY: `pamh` is valid.
    let service = unsafe { get_pam_str_item(pamh, PAM_SERVICE) }.unwrap_or_default();
    if !args.services.is_empty() && !args.services.iter().any(|s| s == &service) {
        dbg_log!(args, "service '{}' not in allowlist; returning PAM_IGNORE", service);
        return PAM_IGNORE;
    }

    // 5. Root-caller safety rule.
    if euid == 0 || ruid == 0 {
        let comm = fs::read_to_string("/proc/self/comm").unwrap_or_default();
        if is_batch_comm(&comm) {
            dbg_log!(args, "rejected batch caller '{}'; returning PAM_IGNORE", comm.trim());
            return PAM_IGNORE;
        }
        // SAFETY: `pamh` is valid.
        let tty = unsafe { get_pam_str_item(pamh, PAM_TTY) }.unwrap_or_default();
        let explicit_svc_match = !args.services.is_empty();
        if !is_local_tty(&tty) && !has_local_display() && !explicit_svc_match {
            dbg_log!(
                args,
                "root caller lacks local TTY ('{}'), display, or explicit service= match; returning PAM_IGNORE",
                tty
            );
            return PAM_IGNORE;
        }
    }

    // 6. Retrieve target username.
    let mut user_ptr: *const c_char = ptr::null();
    // SAFETY: `pamh` and `user_ptr` are valid.
    let user_rc = unsafe { pam_get_user(pamh, &mut user_ptr, ptr::null()) };
    if user_rc != PAM_SUCCESS || user_ptr.is_null() {
        dbg_log!(args, "pam_get_user failed ({user_rc})");
        return PAM_AUTHINFO_UNAVAIL;
    }
    // SAFETY: `pam_get_user` returns a NUL-terminated username on PAM_SUCCESS.
    let user = unsafe { CStr::from_ptr(user_ptr) }
        .to_string_lossy()
        .into_owned();
    if user.is_empty() {
        return PAM_AUTHINFO_UNAVAIL;
    }

    // 7. Validate socket parent directory and socket ownership (no symlinks).
    let sock_path = Path::new(&args.socket);
    if let Err(reason) = validate_socket_security(sock_path, args.allow_user_socket) {
        dbg_log!(args, "socket security check failed ({}): {reason}", args.socket);
        return PAM_AUTHINFO_UNAVAIL;
    }

    // 8. Emit info prompt for lock-screen UI recognition.
    if (flags & PAM_SILENT) == 0 {
        emit_pam_info(pamh, "Miru: look at the camera");
    }

    // 9. Connect to auth.sock with monotonic wall-clock deadline across write + read.
    let mut stream = match UnixStream::connect(sock_path) {
        Ok(s) => s,
        Err(e) => {
            dbg_log!(args, "connect({}) failed: {e}", args.socket);
            return PAM_AUTHINFO_UNAVAIL;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(args.timeout_secs);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(args.timeout_secs)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(args.timeout_secs)));

    let req = serde_json::json!({
        "verb": "authenticate",
        "payload": {
            "user": user,
            "service": service,
            "flash_capable": !args.no_flash,
        }
    });
    let line = format!("{req}\n");
    if let Err(e) = stream.write_all(line.as_bytes()).and_then(|_| stream.flush()) {
        dbg_log!(args, "socket write failed: {e}");
        return PAM_AUTHINFO_UNAVAIL;
    }

    let Some(resp_line) = read_auth_response_line(&mut stream, deadline, &args) else {
        return PAM_AUTHINFO_UNAVAIL;
    };
    let mapped = map_daemon_response(&resp_line);
    dbg_log!(args, "daemon response='{}' -> pam_rc={mapped}", resp_line.trim());
    mapped
}

#[unsafe(no_mangle)]
pub extern "C" fn pam_sm_authenticate(
    pamh: *mut c_void,
    flags: c_int,
    argc: c_int,
    argv: *const *const c_char,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pam_sm_authenticate_inner(pamh, flags, argc, argv)
    }))
    .unwrap_or(PAM_AUTHINFO_UNAVAIL)
}

#[unsafe(no_mangle)]
pub extern "C" fn pam_sm_setcred(
    _pamh: *mut c_void,
    _flags: c_int,
    _argc: c_int,
    _argv: *const *const c_char,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| PAM_SUCCESS))
        .unwrap_or(PAM_AUTHINFO_UNAVAIL)
}

#[unsafe(no_mangle)]
pub extern "C" fn pam_sm_acct_mgmt(
    _pamh: *mut c_void,
    _flags: c_int,
    _argc: c_int,
    _argv: *const *const c_char,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| PAM_IGNORE)).unwrap_or(PAM_IGNORE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    #[test]
    fn parses_module_args() {
        let args = parse_module_args(&[
            "socket=/tmp/test.sock",
            "timeout=5",
            "allow_setuid",
            "service=omarchy-lock-password",
            "service=faceunlock-test",
            "no_flash",
            "allow_user_socket",
            "debug",
        ]);
        assert_eq!(args.socket, "/tmp/test.sock");
        assert_eq!(args.timeout_secs, 5);
        assert!(args.allow_setuid);
        assert_eq!(args.services, vec!["omarchy-lock-password", "faceunlock-test"]);
        assert!(args.no_flash);
        assert!(args.allow_user_socket);
        assert!(args.debug);
    }

    #[test]
    fn maps_all_daemon_outcomes_per_contract() {
        assert_eq!(
            map_daemon_response(r#"{"ok":true,"payload":{"outcome":"unlocked"}}"#),
            PAM_SUCCESS
        );
        for fail_out in [
            "no_match",
            "spoof_denied",
            "flash_failed",
            "locked_out",
            "timed_out",
        ] {
            let s = format!(r#"{{"ok":false,"payload":{{"outcome":"{fail_out}"}}}}"#);
            assert_eq!(map_daemon_response(&s), PAM_AUTH_ERR, "outcome={fail_out}");
        }
        for ignore_out in ["no_face", "no_attention"] {
            let s = format!(r#"{{"ok":false,"payload":{{"outcome":"{ignore_out}"}}}}"#);
            assert_eq!(map_daemon_response(&s), PAM_IGNORE, "outcome={ignore_out}");
        }
        for unavail_out in [
            "device_error",
            "permission_denied",
            "modality_mismatch",
            "ir_emitter_off",
        ] {
            let s = format!(r#"{{"ok":false,"payload":{{"outcome":"{unavail_out}"}}}}"#);
            assert_eq!(
                map_daemon_response(&s),
                PAM_AUTHINFO_UNAVAIL,
                "outcome={unavail_out}"
            );
        }
        assert_eq!(map_daemon_response("not json"), PAM_AUTHINFO_UNAVAIL);
    }

    #[test]
    fn validates_socket_parent_permissions_and_ownership() {
        let dir = std::env::temp_dir().join(format!("face_pam_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let sock = dir.join("auth.sock");
        let _listener = UnixListener::bind(&sock).unwrap();

        // Without allow_user_socket, non-root owner fails when running as non-root.
        let ruid = unsafe { libc::getuid() };
        if ruid != 0 {
            assert!(validate_socket_security(&sock, false).is_err());
            assert!(validate_socket_security(&sock, true).is_ok());
        }

        // Group/world-writable parent directory must always be rejected.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(validate_socket_security(&sock, true).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trickle_socket_aborts_within_monotonic_deadline() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(250));
                if server.write_all(b" ").is_err() {
                    break;
                }
            }
        });

        let args = ModuleArgs::default();
        let start = Instant::now();
        let deadline = start + Duration::from_millis(600);
        let res = read_auth_response_line(&mut client, deadline, &args);
        let elapsed = start.elapsed();
        drop(client);
        let _ = handle.join();

        assert!(res.is_none());
        assert!(
            elapsed < Duration::from_millis(1200),
            "trickle read took too long: {elapsed:?}"
        );
    }

    #[test]
    fn oversized_response_is_rejected_without_unbounded_alloc() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let chunk = vec![b'A'; 16 * 1024];
            for _ in 0..8 {
                if server.write_all(&chunk).is_err() {
                    break;
                }
            }
            let _ = server.write_all(b"\n");
        });

        let args = ModuleArgs::default();
        let deadline = Instant::now() + Duration::from_secs(2);
        let res = read_auth_response_line(&mut client, deadline, &args);
        drop(client);
        let _ = handle.join();

        assert!(res.is_none());
    }
}
