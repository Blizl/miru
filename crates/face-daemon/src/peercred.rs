use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// Reads kernel `SO_PEERCRED` `(pid, uid, gid)` from a connected `UnixStream`.
pub fn get_peer_cred(stream: &tokio::net::UnixStream) -> io::Result<PeerCred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a valid `libc::ucred` and `len` is initialized to its byte size.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PeerCred {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// Resolves a username to its UID via `getpwnam_r`.
pub fn passwd_uid(username: &str) -> Option<u32> {
    let c_name = CString::new(username).ok()?;
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    // SAFETY: `sysconf(_SC_GETPW_R_SIZE_MAX)` is safe to query.
    let init_len = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buf_len = if init_len > 0 { init_len as usize } else { 4096 };

    for _ in 0..4 {
        let mut buf = vec![0u8; buf_len];
        let mut result: *mut libc::passwd = ptr::null_mut();
        // SAFETY: `c_name`, `pwd`, `buf`, and `result` are valid pointers.
        let rc = unsafe {
            libc::getpwnam_r(
                c_name.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE {
            buf_len = buf_len.saturating_mul(2);
            continue;
        }
        if rc == 0 && !result.is_null() {
            // SAFETY: `getpwnam_r` initialized `pwd` when `rc == 0 && !result.is_null()`.
            let pwd = unsafe { pwd.assume_init() };
            return Some(pwd.pw_uid);
        }
        return None;
    }
    None
}

/// Determines the active desktop session UID from logind seat0, if available.
pub fn seat0_active_uid() -> Option<u32> {
    let raw = fs::read_to_string(Path::new("/run/systemd/seats/seat0")).ok()?;
    for line in raw.lines() {
        if let Some(val) = line.strip_prefix("ACTIVE_UID=")
            && let Ok(uid) = val.trim().parse::<u32>()
        {
            return Some(uid);
        }
    }
    None
}

/// Returns true if `cred.uid` is permitted to connect to `ui.sock`.
///
/// Permits `cred.uid == 0` (root / isolated tests), the active seat0 session UID,
/// or the daemon's own effective UID (when launched unprivileged in isolated tests).
pub fn is_ui_peer_allowed(cred: PeerCred) -> bool {
    if cred.uid == 0 {
        return true;
    }
    // SAFETY: `geteuid()` is thread-safe and infallible.
    let daemon_euid = unsafe { libc::geteuid() };
    if daemon_euid != 0 && cred.uid == daemon_euid {
        return true;
    }
    if let Some(active_uid) = seat0_active_uid() {
        return cred.uid == active_uid;
    }
    false
}
