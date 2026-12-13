use std::ffi::{CStr, CString};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::{CameraConfig, CameraModality, CameraPinMode};

pub const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
pub const V4L2_CAP_VIDEO_CAPTURE_MPLANE: u32 = 0x0000_1000;
pub const V4L2_CAP_META_CAPTURE: u32 = 0x0080_0000;
pub const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;

pub const PHYSICAL_CAMERA_DRIVERS: &[&str] = &[
    "qcom-camss",
    "camss",
    "msm",
    "msm_vidc",
    "ipu6",
    "intel-ipu6",
    "ipu3-cio2",
    "rkisp1",
    "unicam",
    "bcm2835-unicam",
    "tegra-video",
    "sun6i-csi",
    "imx-media",
    "imx7-mipi-csis",
    "uvcvideo",
];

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
    #[error("rejected virtual camera on {device} ({reason})")]
    VirtualCameraRejected { device: String, reason: String },
    #[error(
        "device {device} lacks V4L2_CAP_VIDEO_CAPTURE[_MPLANE] | V4L2_CAP_STREAMING (caps=0x{caps:x})"
    )]
    MissingCaptureCap { device: String, caps: u32 },
    #[error("sysfs node not found for {0}")]
    SysfsNotFound(PathBuf),
    #[error("unexpected driver on {device}: got '{driver}'")]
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
    #[error("platform camera mismatch on {device}: {detail}")]
    PlatformMismatch { device: String, detail: String },
    #[error("no pinned physical USB camera found matching {vid}:{pid}")]
    NoMatchingDevice { vid: String, pid: String },
    #[error("no pinned physical platform/MIPI camera found")]
    NoMatchingPlatformDevice,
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
pub struct SysfsPlatformInfo {
    pub driver: String,
    pub card: Option<String>,
    pub sysfs_path: String,
    pub is_usb: bool,
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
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

pub fn is_virtual_camera_name(s: &str) -> bool {
    if is_loopback_name(s) {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    [
        "vivid",
        "obs-virtual",
        "obs virtual",
        "droidcam",
        "iriun",
        "vcam",
        "dummy video",
        "screencast",
        "xdg-desktop-portal",
        "virtual camera",
        "virtual video",
        "virtual-camera",
        "virtual_camera",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
}

pub fn is_allowlisted_physical_driver(driver: &str) -> bool {
    let norm = driver.trim().to_ascii_lowercase();
    !norm.is_empty()
        && !is_virtual_camera_name(&norm)
        && PHYSICAL_CAMERA_DRIVERS.iter().any(|&d| d == norm)
}

pub fn is_virtual_sysfs_path(resolved_dev: &Path, sysfs_root: &Path) -> bool {
    if resolved_dev.starts_with("/sys/devices/virtual") {
        return true;
    }
    let canon_root = fs::canonicalize(sysfs_root).unwrap_or_else(|_| sysfs_root.to_path_buf());
    if let Ok(rel) = resolved_dev.strip_prefix(&canon_root)
        && rel.starts_with("devices/virtual")
    {
        return true;
    }
    if let Ok(rel) = resolved_dev.strip_prefix(sysfs_root)
        && rel.starts_with("devices/virtual")
    {
        return true;
    }
    let comps: Vec<_> = resolved_dev.components().collect();
    comps
        .windows(2)
        .any(|w| w[0].as_os_str() == "devices" && w[1].as_os_str() == "virtual")
}

pub fn is_ir_or_depth_sensor_name(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    for pat in [
        "infrared",
        "ir camera",
        "ir-camera",
        "ir_camera",
        "(ir)",
        "depth",
        "ov7251",
        "ov9282",
    ] {
        if lower.contains(pat) {
            return true;
        }
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "ir" | "grey" | "y8" | "y10" | "y12" | "y16" | "z16"))
}

pub fn is_ir_or_depth_format_name(fmt: &str) -> bool {
    let upper = fmt.trim().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GREY" | "Y8" | "Y10" | "Y12" | "Y16" | "Z16" | "R8" | "R16" | "GRAY8" | "GRAY16_LE"
    )
}

pub fn is_capture_capable_caps(caps: u32) -> bool {
    let has_video = (caps & (V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_VIDEO_CAPTURE_MPLANE)) != 0;
    let has_streaming = (caps & V4L2_CAP_STREAMING) != 0;
    has_video && has_streaming
}

/// Issues `VIDIOC_QUERYCAP` on an open V4L2 fd and enforces capture capability and virtual/loopback rejection.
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

    if reject_loopback {
        if is_loopback_name(&driver) || is_loopback_name(&card) {
            return Err(PinError::V4l2LoopbackRejected {
                device: device_label.display().to_string(),
                driver,
            });
        }
        if is_virtual_camera_name(&driver) || is_virtual_camera_name(&card) {
            return Err(PinError::VirtualCameraRejected {
                device: device_label.display().to_string(),
                reason: format!("virtual V4L2 device driver='{driver}' card='{card}'"),
            });
        }
    }

    let effective_caps = if cap.device_caps != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    if !is_capture_capable_caps(effective_caps) {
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

fn read_sysfs_driver_and_card(sys_v4l: &Path) -> (String, Option<String>, PathBuf) {
    let dev_link = sys_v4l.join("device");
    let resolved_dev = fs::canonicalize(&dev_link).unwrap_or_else(|_| dev_link.clone());

    let card = fs::read_to_string(sys_v4l.join("name"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut driver = String::new();
    for candidate in [&dev_link, &resolved_dev] {
        let uevent = fs::read_to_string(candidate.join("uevent")).unwrap_or_default();
        for line in uevent.lines() {
            if let Some(val) = line.strip_prefix("DRIVER=") {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    driver = trimmed.to_string();
                    break;
                }
            }
        }
        if !driver.is_empty() {
            break;
        }
        let driver_link = candidate.join("driver");
        if let Ok(resolved) = fs::read_link(&driver_link)
            && let Some(name) = resolved.file_name()
        {
            let s = name.to_string_lossy().trim().to_string();
            if !s.is_empty() {
                driver = s;
                break;
            }
        }
    }

    (driver, card, resolved_dev)
}

fn read_usb_ids_near(resolved_dev: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let mut cur = Some(resolved_dev);
    for _ in 0..8 {
        let Some(dir) = cur else { break };
        let vid_p = dir.join("idVendor");
        let pid_p = dir.join("idProduct");
        if vid_p.is_file() && pid_p.is_file() {
            let vid = fs::read_to_string(&vid_p)
                .ok()
                .map(|s| s.trim().to_ascii_lowercase());
            let pid = fs::read_to_string(&pid_p)
                .ok()
                .map(|s| s.trim().to_ascii_lowercase());
            let serial = fs::read_to_string(dir.join("serial"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return (vid, pid, serial);
        }
        cur = dir.parent();
    }
    (None, None, None)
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

    let (driver, card, resolved_dev) = read_sysfs_driver_and_card(&sys_v4l);

    if reject_loopback {
        if is_loopback_name(&driver) || card.as_deref().is_some_and(is_loopback_name) {
            return Err(PinError::V4l2LoopbackRejected {
                device: dev_name.to_string(),
                driver,
            });
        }
        if is_virtual_camera_name(&driver) || card.as_deref().is_some_and(is_virtual_camera_name) {
            return Err(PinError::VirtualCameraRejected {
                device: dev_name.to_string(),
                reason: format!(
                    "virtual sysfs device driver='{driver}' card='{}'",
                    card.as_deref().unwrap_or("")
                ),
            });
        }
        if is_virtual_sysfs_path(&resolved_dev, sysfs_root) {
            return Err(PinError::VirtualCameraRejected {
                device: dev_name.to_string(),
                reason: format!("sysfs device resolves under virtual bus: {}", resolved_dev.display()),
            });
        }
    }

    if driver != "uvcvideo" {
        return Err(PinError::DriverMismatch {
            device: dev_name.to_string(),
            driver,
        });
    }

    let (vid, pid, serial) = read_usb_ids_near(&resolved_dev);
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

/// Verifies `/sys/class/video4linux/<dev_name>` for an allowlisted physical MIPI/SoC/UVC camera,
/// rejecting virtual/loopback devices and `/sys/devices/virtual` backing paths.
pub fn verify_sysfs_platform_pin(
    dev_name: &str,
    expected_driver: Option<&str>,
    expected_sysfs_path: Option<&str>,
    reject_virtual: bool,
    sysfs_root: &Path,
) -> Result<SysfsPlatformInfo, PinError> {
    let sys_v4l = sysfs_root
        .join("class")
        .join("video4linux")
        .join(dev_name);
    if !sys_v4l.exists() {
        return Err(PinError::SysfsNotFound(sys_v4l));
    }

    let (driver, card, resolved_dev) = read_sysfs_driver_and_card(&sys_v4l);

    if reject_virtual {
        if is_loopback_name(&driver) || card.as_deref().is_some_and(is_loopback_name) {
            return Err(PinError::V4l2LoopbackRejected {
                device: dev_name.to_string(),
                driver,
            });
        }
        if is_virtual_camera_name(&driver) || card.as_deref().is_some_and(is_virtual_camera_name) {
            return Err(PinError::VirtualCameraRejected {
                device: dev_name.to_string(),
                reason: format!(
                    "virtual sysfs device driver='{driver}' card='{}'",
                    card.as_deref().unwrap_or("")
                ),
            });
        }
        if is_virtual_sysfs_path(&resolved_dev, sysfs_root) {
            return Err(PinError::VirtualCameraRejected {
                device: dev_name.to_string(),
                reason: format!("sysfs device resolves under virtual bus: {}", resolved_dev.display()),
            });
        }
    }

    if !is_allowlisted_physical_driver(&driver) {
        return Err(PinError::DriverMismatch {
            device: dev_name.to_string(),
            driver,
        });
    }

    if let Some(exp_drv) = expected_driver
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("libcamera"))
        && !driver.eq_ignore_ascii_case(exp_drv)
    {
        return Err(PinError::DriverMismatch {
            device: dev_name.to_string(),
            driver,
        });
    }

    if let Some(exp_sys) = expected_sysfs_path.map(str::trim).filter(|s| !s.is_empty()) {
        let exp_canon = fs::canonicalize(exp_sys).unwrap_or_else(|_| PathBuf::from(exp_sys));
        if resolved_dev != exp_canon && resolved_dev != Path::new(exp_sys) {
            return Err(PinError::PlatformMismatch {
                device: dev_name.to_string(),
                detail: format!(
                    "sysfs path mismatch: got '{}', expected '{}'",
                    resolved_dev.display(),
                    exp_canon.display()
                ),
            });
        }
    }

    let is_usb = driver.eq_ignore_ascii_case("uvcvideo");
    let (vendor_id, product_id, serial) = if is_usb {
        read_usb_ids_near(&resolved_dev)
    } else {
        (None, None, None)
    };

    Ok(SysfsPlatformInfo {
        driver,
        card,
        sysfs_path: resolved_dev.display().to_string(),
        is_usb,
        vendor_id,
        product_id,
        serial,
    })
}

pub fn scan_sysfs_video_nodes(sysfs_root: &Path) -> Result<Vec<String>, PinError> {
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
    Ok(names)
}

pub fn has_uvcvideo_device_in_sysfs(sysfs_root: &Path, reject_virtual: bool) -> bool {
    let Ok(names) = scan_sysfs_video_nodes(sysfs_root) else {
        return false;
    };
    names.into_iter().any(|name| {
        verify_sysfs_platform_pin(&name, Some("uvcvideo"), None, reject_virtual, sysfs_root).is_ok()
    })
}

pub fn has_platform_camera_in_sysfs(sysfs_root: &Path, reject_virtual: bool) -> bool {
    let Ok(names) = scan_sysfs_video_nodes(sysfs_root) else {
        return false;
    };
    names.into_iter().any(|name| {
        verify_sysfs_platform_pin(&name, None, None, reject_virtual, sysfs_root)
            .is_ok_and(|info| !info.is_usb)
    })
}

pub fn default_sysfs_root(config: &CameraConfig) -> &Path {
    #[cfg(feature = "test-camera")]
    {
        config
            .mock_sysfs_dir
            .as_deref()
            .unwrap_or_else(|| Path::new("/sys"))
    }
    #[cfg(not(feature = "test-camera"))]
    {
        let _ = config;
        Path::new("/sys")
    }
}

/// Verifies a V4L2 device path (capability + sysfs USB or physical platform pin) and returns an `OwnedFd` + `PinnedDeviceInfo`.
pub fn open_pinned_device_with_sysfs(
    config: &CameraConfig,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let has_platform_fields = config.has_explicit_platform_pin();
    let usb_forced = config.pin_mode == CameraPinMode::Usb
        || (config.pin_mode == CameraPinMode::Auto
            && config.has_explicit_usb_pin
            && !has_platform_fields);
    let platform_forced = config.pin_mode == CameraPinMode::Platform
        || (config.pin_mode == CameraPinMode::Auto && has_platform_fields);

    if let Some(dev_str) = config.device.as_deref().filter(|s| !s.trim().is_empty()) {
        let dev_path = Path::new(dev_str);
        let dev_name = dev_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("video0");

        if usb_forced {
            return open_and_verify_single(
                dev_path,
                &config.vendor_id,
                &config.product_id,
                config.serial.as_deref(),
                config.reject_v4l2loopback,
                sysfs_root,
            );
        }
        if platform_forced {
            return open_and_verify_platform_single(
                dev_path,
                config.driver.as_deref(),
                config.bus_info.as_deref(),
                config.sysfs_path.as_deref(),
                config.reject_v4l2loopback,
                sysfs_root,
            );
        }

        // Auto without explicit USB or platform pins:
        // Check sysfs first so virtual/loopback devices fail closed and uvcvideo still enforces USB pin when non-empty.
        let plat_probe = verify_sysfs_platform_pin(
            dev_name,
            None,
            None,
            config.reject_v4l2loopback,
            sysfs_root,
        )?;
        if plat_probe.is_usb
            && (!config.vendor_id.trim().is_empty() || !config.product_id.trim().is_empty())
        {
            return open_and_verify_single(
                dev_path,
                &config.vendor_id,
                &config.product_id,
                config.serial.as_deref(),
                config.reject_v4l2loopback,
                sysfs_root,
            );
        }
        return open_and_verify_platform_single(
            dev_path,
            None,
            None,
            None,
            config.reject_v4l2loopback,
            sysfs_root,
        );
    }

    let names = scan_sysfs_video_nodes(sysfs_root)?;

    if usb_forced {
        return scan_and_open_usb(&names, config, sysfs_root);
    }
    if platform_forced {
        return scan_and_open_platform(&names, config, sysfs_root);
    }

    // Auto without explicit USB or platform pins:
    let usb_present = has_uvcvideo_device_in_sysfs(sysfs_root, config.reject_v4l2loopback);
    let plat_present = has_platform_camera_in_sysfs(sysfs_root, config.reject_v4l2loopback);

    #[cfg(target_arch = "aarch64")]
    {
        if plat_present
            && let Ok(res) = scan_and_open_platform(&names, config, sysfs_root)
        {
            return Ok(res);
        }
        if usb_present || !plat_present {
            return scan_and_open_usb(&names, config, sysfs_root);
        }
        Err(PinError::NoMatchingPlatformDevice)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        if usb_present || !plat_present {
            return scan_and_open_usb(&names, config, sysfs_root);
        }
        scan_and_open_platform(&names, config, sysfs_root)
    }
}

fn scan_and_open_usb(
    names: &[String],
    config: &CameraConfig,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let mut matching: Vec<(&String, bool)> = Vec::new();
    for name in names {
        if verify_sysfs_pin(
            name,
            &config.vendor_id,
            &config.product_id,
            config.serial.as_deref(),
            config.reject_v4l2loopback,
            sysfs_root,
        )
        .is_ok()
        {
            let card = fs::read_to_string(
                sysfs_root
                    .join("class")
                    .join("video4linux")
                    .join(name)
                    .join("name"),
            )
            .unwrap_or_default();
            let is_ir = is_ir_or_depth_sensor_name(&card) || is_ir_or_depth_sensor_name(name);
            matching.push((name, is_ir));
        }
    }
    if config.modality == CameraModality::Ir {
        matching.sort_by_key(|(_, is_ir)| !*is_ir);
    } else {
        matching.sort_by_key(|(_, is_ir)| *is_ir);
    }
    for (name, _) in matching {
        let dev_path = PathBuf::from("/dev").join(name);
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

    Err(PinError::NoMatchingDevice {
        vid: config.vendor_id.clone(),
        pid: config.product_id.clone(),
    })
}

fn scan_and_open_platform(
    names: &[String],
    config: &CameraConfig,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let mut candidates: Vec<(&String, bool)> = Vec::new();
    for name in names {
        if let Ok(info) = verify_sysfs_platform_pin(
            name,
            config.driver.as_deref(),
            config.sysfs_path.as_deref(),
            config.reject_v4l2loopback,
            sysfs_root,
        ) {
            if info.is_usb && config.driver.as_deref() != Some("uvcvideo") {
                continue;
            }
            let is_ir = info
                .card
                .as_deref()
                .is_some_and(is_ir_or_depth_sensor_name)
                || is_ir_or_depth_sensor_name(name);
            candidates.push((name, is_ir));
        }
    }
    if config.modality == CameraModality::Ir {
        candidates.sort_by_key(|(_, is_ir)| !*is_ir);
    } else {
        candidates.sort_by_key(|(_, is_ir)| *is_ir);
    }

    for (name, _) in candidates {
        let dev_path = PathBuf::from("/dev").join(name);
        if let Ok(res) = open_and_verify_platform_single(
            &dev_path,
            config.driver.as_deref(),
            config.bus_info.as_deref(),
            config.sysfs_path.as_deref(),
            config.reject_v4l2loopback,
            sysfs_root,
        ) {
            return Ok(res);
        }
    }

    Err(PinError::NoMatchingPlatformDevice)
}

pub fn open_pinned_device(config: &CameraConfig) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let sysfs_root = default_sysfs_root(config);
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

/// Verifies physical platform/MIPI device pin on an explicit path and optional sysfs root without keeping the fd open.
pub fn verify_platform_device_pin(
    device: &Path,
    expected_driver: Option<&str>,
    expected_bus_info: Option<&str>,
    expected_sysfs_path: Option<&str>,
    reject_virtual: bool,
    sysfs_root: Option<&Path>,
) -> Result<PinnedDeviceInfo, PinError> {
    let root = sysfs_root.unwrap_or_else(|| Path::new("/sys"));
    let (_fd, info) = open_and_verify_platform_single(
        device,
        expected_driver,
        expected_bus_info,
        expected_sysfs_path,
        reject_virtual,
        root,
    )?;
    Ok(info)
}

fn open_char_device(dev_path: &Path) -> Result<OwnedFd, PinError> {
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
    Ok(owned_fd)
}

fn open_and_verify_single(
    dev_path: &Path,
    expected_vid: &str,
    expected_pid: &str,
    expected_serial: Option<&str>,
    reject_loopback: bool,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let owned_fd = open_char_device(dev_path)?;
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

fn open_and_verify_platform_single(
    dev_path: &Path,
    expected_driver: Option<&str>,
    expected_bus_info: Option<&str>,
    expected_sysfs_path: Option<&str>,
    reject_virtual: bool,
    sysfs_root: &Path,
) -> Result<(OwnedFd, PinnedDeviceInfo), PinError> {
    let owned_fd = open_char_device(dev_path)?;
    let v4l_cap = query_v4l2_capability(owned_fd.as_raw_fd(), dev_path, reject_virtual)?;

    if let Some(exp_bus) = expected_bus_info.map(str::trim).filter(|s| !s.is_empty())
        && v4l_cap.bus_info != exp_bus
    {
        return Err(PinError::PlatformMismatch {
            device: dev_path.display().to_string(),
            detail: format!(
                "bus_info mismatch: got '{}', expected '{exp_bus}'",
                v4l_cap.bus_info
            ),
        });
    }

    let dev_name = dev_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("video0");
    let sysfs_info = verify_sysfs_platform_pin(
        dev_name,
        expected_driver,
        expected_sysfs_path,
        reject_virtual,
        sysfs_root,
    )?;

    if let Some(exp_drv) = expected_driver
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("libcamera"))
        && !v4l_cap.driver.eq_ignore_ascii_case(exp_drv)
        && !sysfs_info.driver.eq_ignore_ascii_case(exp_drv)
    {
        return Err(PinError::DriverMismatch {
            device: dev_path.display().to_string(),
            driver: v4l_cap.driver,
        });
    }

    Ok((
        owned_fd,
        PinnedDeviceInfo {
            device_path: dev_path.to_path_buf(),
            driver: v4l_cap.driver,
            card: v4l_cap.card,
            bus_info: v4l_cap.bus_info,
            vendor_id: sysfs_info.vendor_id.unwrap_or_default(),
            product_id: sysfs_info.product_id.unwrap_or_default(),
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
