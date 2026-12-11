use std::ffi::{CStr, CString};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::CameraConfig;

pub const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
pub const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<V4l2Capability>() == 104);

#[derive(Debug, Error)]
pub enum PinError {
    #[error("failed to open video device {path}: {source}")]
    OpenFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("device {0} is not a character device")]
    NotCharDevice(PathBuf),
    #[error("VIDIOC_QUERYCAP failed on {path}: {source}")]
    QueryCapFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("rejected virtual v4l2loopback camera on {device} (driver={driver})")]
    V4l2LoopbackRejected { device: String, driver: String },
    #[error("device {device} lacks V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING (caps=0x{caps:x})")]
    MissingCaptureCap { device: String, caps: u32 },
    #[error("sysfs node not found for {0}")]
    SysfsNotFound(PathBuf),
    #[error("expected uvcvideo driver on {device}, got '{driver}'")]
    DriverMismatch { device: String, driver: String },
    #[error("USB ID mismatch on {device}: got {got_vid}:{got_pid}, expected {exp_vid}:{exp_pid}")]
    UsbMismatch {
        device: String,
        got_vid: String,
        got_pid: String,
        exp_vid: String,
        exp_pid: String,
    },
    #[error("USB serial mismatch on {device}: got {got:?}, expected {expected}")]
    SerialMismatch {
        device: String,
        got: Option<String>,
        expected: String,
    },
    #[error("no pinned physical USB camera found matching {vid}:{pid}")]
    NoMatchingDevice { vid: String, pid: String },
}

#[derive(Debug, Clone)]
pub struct V4l2CapInfo {
    pub driver: String,
    pub card: String,
    pub bus_info: String,
    pub capabilities: u32,
    pub device_caps: u32,
}

#[derive(Debug, Clone)]
pub struct SysfsUsbInfo {
    pub driver: String,
    pub vendor_id: String,
    pub product_id: String,
    pub serial: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PinnedDeviceInfo {
    pub device_path: PathBuf,
    pub driver: String,
    pub card: String,
    pub bus_info: String,
    pub vendor_id: String,
    pub product_id: String,
    pub serial: Option<String>,
    pub capabilities: u32,
}

fn cstr_from_fixed(bytes: &[u8]) -> String {
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..nul]).trim().to_string()
}

pub fn is_loopback_name(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("v4l2loopback") || lower.contains("v4l2 loopback") || lower.contains("loopback")
}

/// Issues `VIDIOC_QUERYCAP` on an open V4L2 fd and enforces capture capability and loopback rejection.
pub fn query_v4l2_capability(
    fd: RawFd,
    device_label: &Path,
    reject_loopback: bool,
) -> Result<V4l2CapInfo, PinError> {
    let mut cap = V4l2Capability {
        driver: [0; 16],
        card: [0; 32],
        bus_info: [0; 32],
        version: 0,
        capabilities: 0,
        device_caps: 0,
        reserved: [0; 3],
    };
    // SAFETY: `cap` matches kernel `struct v4l2_capability`.
    let rc = unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP as _, &mut cap as *mut V4l2Capability) };
    if rc < 0 {
        return Err(PinError::QueryCapFailed {
            path: device_label.to_path_buf(),
            source: std::io::Error::last_os_error(),
        });
    }

    let driver = cstr_from_fixed(&cap.driver);
    let card = cstr_from_fixed(&cap.card);
    let bus_info = cstr_from_fixed(&cap.bus_info);

    if reject_loopback && (is_loopback_name(&driver) || is_loopback_name(&card)) {
        return Err(PinError::V4l2LoopbackRejected {
            device: device_label.display().to_string(),
            driver,
        });
    }

    let effective_caps = if cap.device_caps != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    if (effective_caps & V4L2_CAP_VIDEO_CAPTURE) == 0
        || (effective_caps & V4L2_CAP_STREAMING) == 0
    {
        return Err(PinError::MissingCaptureCap {
            device: device_label.display().to_string(),
            caps: effective_caps,
        });
    }

    Ok(V4l2CapInfo {
        driver,
        card,
        bus_info,
        capabilities: effective_caps,
        device_caps: cap.device_caps,
    })
}

/// Verifies `/sys/class/video4linux/<dev_name>` USB `idVendor`, `idProduct`, optional `serial`, and `uvcvideo` driver.
pub fn verify_sysfs_pin(
    dev_name: &str,
    expected_vid: &str,
    expected_pid: &str,
    expected_serial: Option<&str>,
    reject_loopback: bool,
    sysfs_root: &Path,
) -> Result<SysfsUsbInfo, PinError> {
    let sys_v4l = sysfs_root
        .join("class")
        .join("video4linux")
        .join(dev_name);
    if !sys_v4l.exists() {
        return Err(PinError::SysfsNotFound(sys_v4l));
    }

    let dev_link = sys_v4l.join("device");
    let uevent_path = dev_link.join("uevent");
    let uevent = fs::read_to_string(&uevent_path).unwrap_or_default();
    let mut driver = String::new();
    for line in uevent.lines() {
        if let Some(val) = line.strip_prefix("DRIVER=") {
            driver = val.trim().to_string();
            break;
        }
    }

    if driver.is_empty() {
        let driver_link = dev_link.join("driver");
        if let Ok(resolved) = fs::read_link(&driver_link)
            && let Some(name) = resolved.file_name()
        {
            driver = name.to_string_lossy().to_string();
        }
    }

    if reject_loopback && is_loopback_name(&driver) {
        return Err(PinError::V4l2LoopbackRejected {
            device: dev_name.to_string(),
            driver,
        });
    }

    if driver != "uvcvideo" {
        return Err(PinError::DriverMismatch {
            device: dev_name.to_string(),
            driver,
        });
    }

    let resolved_dev = fs::canonicalize(&dev_link).unwrap_or(dev_link);
    let mut cur = Some(resolved_dev.as_path());
    let mut vid = None;
    let mut pid = None;
    let mut serial = None;
    for _ in 0..8 {
        let Some(dir) = cur else { break };
        let vid_p = dir.join("idVendor");
        let pid_p = dir.join("idProduct");
        if vid_p.is_file() && pid_p.is_file() {
            vid = fs::read_to_string(&vid_p)
                .ok()
                .map(|s| s.trim().to_ascii_lowercase());
            pid = fs::read_to_string(&pid_p)
                .ok()
                .map(|s| s.trim().to_ascii_lowercase());
            serial = fs::read_to_string(dir.join("serial"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            break;
        }
        cur = dir.parent();
    }

    let exp_vid = expected_vid.trim().to_ascii_lowercase();
    let exp_pid = expected_pid.trim().to_ascii_lowercase();
    let got_vid = vid.unwrap_or_default();
    let got_pid = pid.unwrap_or_default();
    if got_vid != exp_vid || got_pid != exp_pid {
        return Err(PinError::UsbMismatch {
            device: dev_name.to_string(),
            got_vid,
            got_pid,
            exp_vid,
            exp_pid,
        });
    }

    if let Some(exp_ser) = expected_serial.map(str::trim).filter(|s| !s.is_empty())
        && serial.as_deref() != Some(exp_ser)
    {
        return Err(PinError::SerialMismatch {
            device: dev_name.to_string(),
            got: serial,
            expected: exp_ser.to_string(),
        });
    }

    Ok(SysfsUsbInfo {
        driver,
        vendor_id: got_vid,
        product_id: got_pid,
        serial,
    })
}

/// Verifies a V4L2 device path (capability + sysfs USB pin) and returns an `OwnedFd` + `PinnedDeviceInfo`.
pub fn open_pinned_device_with_sysfs(
    config: &CameraConfig,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    if let Some(dev_str) = config.device.as_deref().filter(|s| !s.trim().is_empty()) {
        let dev_path = Path::new(dev_str);
        return open_and_verify_single(
            dev_path,
            &config.vendor_id,
            &config.product_id,
            config.serial.as_deref(),
            config.reject_v4l2loopback,
            sysfs_root,
        );
    }

    let v4l_dir = sysfs_root.join("class").join("video4linux");
    let entries = fs::read_dir(&v4l_dir).map_err(|_| PinError::SysfsNotFound(v4l_dir.clone()))?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("video"))
        .collect();
    names.sort_by_key(|n| {
        n.trim_start_matches("video")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });

    for name in names {
        if verify_sysfs_pin(
            &name,
            &config.vendor_id,
            &config.product_id,
            config.serial.as_deref(),
            config.reject_v4l2loopback,
            sysfs_root,
        )
        .is_ok()
        {
            let dev_path = PathBuf::from("/dev").join(&name);
            if let Ok(res) = open_and_verify_single(
                &dev_path,
                &config.vendor_id,
                &config.product_id,
                config.serial.as_deref(),
                config.reject_v4l2loopback,
                sysfs_root,
            ) {
                return Ok(res);
            }
        }
    }

    Err(PinError::NoMatchingDevice {
        vid: config.vendor_id.clone(),
        pid: config.product_id.clone(),
    })
}

pub fn open_pinned_device(config: &CameraConfig) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    #[cfg(feature = "test-camera")]
    let sysfs_root = config
        .mock_sysfs_dir
        .as_deref()
        .unwrap_or_else(|| Path::new("/sys"));
    #[cfg(not(feature = "test-camera"))]
    let sysfs_root = Path::new("/sys");

    open_pinned_device_with_sysfs(config, sysfs_root)
}

/// Verifies device pin on an explicit path and optional sysfs root without keeping the fd open.
pub fn verify_device_pin(
    device: &Path,
    expected_vid: &str,
    expected_pid: &str,
    expected_serial: Option<&str>,
    reject_loopback: bool,
    sysfs_root: Option<&Path>,
) -> Result<PinnedDeviceInfo, PinError> {
    let root = sysfs_root.unwrap_or_else(|| Path::new("/sys"));
    let (_fd, info) = open_and_verify_single(
        device,
        expected_vid,
        expected_pid,
        expected_serial,
        reject_loopback,
        root,
    )?;
    Ok(info)
}

fn open_and_verify_single(
    dev_path: &Path,
    expected_vid: &str,
    expected_pid: &str,
    expected_serial: Option<&str>,
    reject_loopback: bool,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let c_path = CString::new(dev_path.as_os_str().as_encoded_bytes()).map_err(|_| {
        PinError::OpenFailed {
            path: dev_path.to_path_buf(),
            source: std::io::Error::from_raw_os_error(libc::EINVAL),
        }
    })?;

    // Open with O_RDWR | O_CLOEXEC | O_NOFOLLOW to prevent symlink redirection.
    // SAFETY: `c_path` is NUL-terminated.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if raw_fd < 0 {
        return Err(PinError::OpenFailed {
            path: dev_path.to_path_buf(),
            source: std::io::Error::last_os_error(),
        });
    }
    // SAFETY: `raw_fd` is newly opened and owned.
    let owned_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `owned_fd` is valid.
    if unsafe { libc::fstat(owned_fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(PinError::OpenFailed {
            path: dev_path.to_path_buf(),
            source: std::io::Error::last_os_error(),
        });
    }
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFCHR {
        return Err(PinError::NotCharDevice(dev_path.to_path_buf()));
    }

    let v4l_cap = query_v4l2_capability(owned_fd.as_raw_fd(), dev_path, reject_loopback)?;

    let dev_name = dev_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("video0");
    let sysfs_info = verify_sysfs_pin(
        dev_name,
        expected_vid,
        expected_pid,
        expected_serial,
        reject_loopback,
        sysfs_root,
    )?;

    Ok((
        owned_fd,
        PinnedDeviceInfo {
            device_path: dev_path.to_path_buf(),
            driver: v4l_cap.driver,
            card: v4l_cap.card,
            bus_info: v4l_cap.bus_info,
            vendor_id: sysfs_info.vendor_id,
            product_id: sysfs_info.product_id,
            serial: sysfs_info.serial,
            capabilities: v4l_cap.capabilities,
        },
    ))
}

/// Checks `/proc/*/fd` to list any other processes currently holding `device` open.
pub fn device_holders(device: &Path) -> Vec<(i32, String)> {
    let target = fs::canonicalize(device).unwrap_or_else(|_| device.to_path_buf());
    let self_pid = std::process::id() as i32;
    let mut holders = Vec::new();
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return holders;
    };
    for entry in proc_entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<i32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };
        for fd_entry in fds.flatten() {
            if let Ok(link) = fs::canonicalize(fd_entry.path())
                && link == target
            {
                let comm = fs::read_to_string(entry.path().join("comm"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                holders.push((pid, comm));
                break;
            }
        }
    }
    holders
}

#[allow(dead_code)]
fn _cstr_unused(_: &CStr) {}
