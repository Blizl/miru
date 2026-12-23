use std::fs;
#[cfg(feature = "test-camera")]
use std::io::Cursor;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

#[cfg(feature = "test-camera")]
use face_core::camera_pin::PinnedDeviceInfo;
use face_core::camera_pin::{
    PHYSICAL_CAMERA_DRIVERS, PinError, V4L2_CAP_META_CAPTURE,
    V4L2_CAP_STREAMING, V4L2_CAP_VIDEO_CAPTURE, V4L2_CAP_VIDEO_CAPTURE_MPLANE,
    has_platform_camera_in_sysfs, has_uvcvideo_device_in_sysfs, is_allowlisted_physical_driver,
    is_capture_capable_caps, is_direct_v4l2_platform_driver, is_ir_or_depth_format_name,
    is_ir_or_depth_sensor_name, is_loopback_name, is_virtual_camera_name, is_virtual_sysfs_path,
    open_pinned_device_with_sysfs, verify_sysfs_platform_pin,
};
#[cfg(feature = "test-camera")]
use face_core::capture::{
    CamStreamFormat, LibcameraCamera, PipewireCamera, discover_libcamera_cameras_from_output,
};
use face_core::capture::{
    CaptureError, FrameModality, V4L2_PIX_FMT_BGR24, V4L2_PIX_FMT_GREY,
    V4L2_PIX_FMT_NV12, V4L2_PIX_FMT_NV12M, V4L2_PIX_FMT_NV21, V4L2_PIX_FMT_NV21M,
    V4L2_PIX_FMT_RGB24, V4L2_PIX_FMT_UYVY, V4L2_PIX_FMT_YU12, V4L2_PIX_FMT_YU12M,
    V4L2_PIX_FMT_YUYV, bgr24_to_rgb24, decode_v4l2_planes_to_rgb24,
    filter_and_rank_libcamera_cameras, grey8_to_rgb24, is_supported_v4l2_pixfmt_for_modality,
    nv12_to_rgb24, nv21_to_rgb24, parse_cam_list_output, parse_cam_negotiated_format,
    parse_gst_device_monitor_output, parse_libcamera_location_property, parse_pw_dump_cameras,
    parse_pw_dump_cameras_with_sysfs, resolve_pipewire_runtime_dir_in, rgb24_to_rgb24,
    select_meaningful_stderr_line, select_pipewire_camera,
    should_prefer_v4l2_in_platform_chain, should_try_platform_backend_for_auto_device,
    uyvy_to_rgb24, yu12_to_rgb24,
    yuyv_to_rgb24_strided,
};
#[cfg(feature = "test-camera")]
use face_core::capture::{CameraSession, ReplayCamera};
use face_core::config::{
    CameraBackend, CameraConfig, CameraModality, CameraPinMode, FaceConfig, PadModality,
    SecurityConfig,
};

fn base_toml_with_camera(camera_section: &str) -> String {
    format!(
        r#"
[paths]
socket_dir = "/run/miru"
templates_dir = "/var/lib/miru/templates"
master_key_path = "/etc/miru/master.key"
models_dir = "/var/lib/miru/models"

[camera]
{camera_section}

[recognition]
model_path = "/var/lib/miru/models/w600k_r50.onnx"
detector_path = "/var/lib/miru/models/scrfd_2.5g_bnkps.onnx"
"#
    )
}

fn create_usb_sysfs_node(
    sysfs_root: &Path,
    dev_name: &str,
    bus_rel: &str,
    driver: &str,
    vid: &str,
    pid: &str,
    serial: Option<&str>,
    card_name: &str,
) {
    let dev_dir = sysfs_root.join("devices").join(bus_rel);
    let iface_dir = dev_dir.join("1.0");
    let v4l_dir = sysfs_root.join("class").join("video4linux").join(dev_name);
    fs::create_dir_all(&iface_dir).unwrap();
    fs::create_dir_all(&v4l_dir).unwrap();
    fs::write(dev_dir.join("idVendor"), format!("{vid}\n")).unwrap();
    fs::write(dev_dir.join("idProduct"), format!("{pid}\n")).unwrap();
    if let Some(ser) = serial {
        fs::write(dev_dir.join("serial"), format!("{ser}\n")).unwrap();
    }
    fs::write(iface_dir.join("uevent"), format!("DRIVER={driver}\n")).unwrap();
    fs::write(v4l_dir.join("name"), format!("{card_name}\n")).unwrap();
    symlink(&iface_dir, v4l_dir.join("device")).unwrap();
}

fn create_platform_sysfs_node(
    sysfs_root: &Path,
    dev_name: &str,
    plat_rel: &str,
    driver: &str,
    card_name: &str,
) -> PathBuf {
    let dev_dir = sysfs_root.join("devices").join(plat_rel);
    let v4l_dir = sysfs_root.join("class").join("video4linux").join(dev_name);
    fs::create_dir_all(&dev_dir).unwrap();
    fs::create_dir_all(&v4l_dir).unwrap();
    fs::write(dev_dir.join("uevent"), format!("DRIVER={driver}\n")).unwrap();
    fs::write(v4l_dir.join("name"), format!("{card_name}\n")).unwrap();
    symlink(&dev_dir, v4l_dir.join("device")).unwrap();
    fs::canonicalize(&dev_dir).unwrap()
}

// ============================================================================
// 1. Config backward compatibility, explicit USB pin tracking, & ORT SHA-256
// ============================================================================

#[test]
fn config_backward_compat_explicit_usb_pin_and_arch_ort_sha256() {
    // Legacy config without new fields or explicit vendor_id/product_id
    let legacy_auto = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
device = "/dev/video0"
width = 640
height = 480
fps = 30
reject_v4l2loopback = true
"#,
    ))
    .expect("parse legacy config without explicit vendor/product");
    assert_eq!(legacy_auto.camera.backend, CameraBackend::Auto);
    assert_eq!(legacy_auto.camera.pin_mode, CameraPinMode::Auto);
    assert_eq!(legacy_auto.camera.vendor_id, "32ac");
    assert_eq!(legacy_auto.camera.product_id, "001c");
    assert!(!legacy_auto.camera.has_explicit_usb_pin);
    assert!(!legacy_auto.camera.has_explicit_platform_pin());

    // Legacy config explicitly pinning USB vendor_id / product_id
    let explicit_usb = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
vendor_id = "046d"
product_id = "085c"
"#,
    ))
    .expect("parse explicit USB pin config");
    assert!(explicit_usb.camera.has_explicit_usb_pin);
    assert!(!explicit_usb.camera.has_explicit_platform_pin());
    assert_eq!(explicit_usb.camera.vendor_id, "046d");
    assert_eq!(explicit_usb.camera.product_id, "085c");

    // Partial explicit USB pin (vendor_id only) also sets has_explicit_usb_pin
    let partial_usb = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
vendor_id = "32ac"
"#,
    ))
    .expect("parse partial USB pin config");
    assert!(partial_usb.camera.has_explicit_usb_pin);

    // Snapdragon platform / libcamera / PipeWire config parsing
    let mipi_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
backend = "libcamera"
pin_mode = "platform"
driver = "qcom-camss"
bus_info = "platform:acb3000.isp"
sysfs_path = "/sys/devices/platform/soc@0/acb3000.isp"
libcamera_id = "/base/soc@0/cci@ac4a000/i2c-bus@0/camera@36"
"#,
    ))
    .expect("parse MIPI platform config");
    assert_eq!(mipi_cfg.camera.backend, CameraBackend::Libcamera);
    assert_eq!(mipi_cfg.camera.pin_mode, CameraPinMode::Platform);
    assert!(!mipi_cfg.camera.has_explicit_usb_pin);
    assert!(mipi_cfg.camera.has_explicit_platform_pin());
    assert_eq!(mipi_cfg.camera.driver.as_deref(), Some("qcom-camss"));
    assert_eq!(
        mipi_cfg.camera.libcamera_id.as_deref(),
        Some("/base/soc@0/cci@ac4a000/i2c-bus@0/camera@36")
    );

    let pw_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(r#"backend = "pipewire""#))
        .expect("parse pipewire backend config");
    assert_eq!(pw_cfg.camera.backend, CameraBackend::Pipewire);
    assert!(pw_cfg.camera.has_explicit_platform_pin());

    // Arch-aware ORT 1.32.0 SHA-256 default
    let sec = SecurityConfig::default();
    #[cfg(target_arch = "x86_64")]
    assert_eq!(
        sec.ort_dylib_sha256,
        "6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f"
    );
    #[cfg(target_arch = "aarch64")]
    assert_eq!(
        sec.ort_dylib_sha256,
        "49852228a93995158b2a813d4df487d47a1b76b0eaa894507ef49e91b6d7954a"
    );
}

// ============================================================================
// 2. Integrated MIPI/SoC (qcom-camss) platform pinning vs fail-closed USB pin
// ============================================================================

#[test]
fn qcom_camss_platform_pinning_vs_fail_closed_usb_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path();

    let camss_canon = create_platform_sysfs_node(
        sysfs,
        "video99",
        "platform/soc@0/acb3000.isp",
        "qcom-camss",
        "Qualcomm Camera Subsystem",
    );

    // 2a. Platform pin succeeds on qcom-camss without any USB idVendor/idProduct
    let info = verify_sysfs_platform_pin(
        "video99",
        Some("qcom-camss"),
        Some(&camss_canon.display().to_string()),
        true,
        sysfs,
    )
    .expect("qcom-camss platform sysfs pin should succeed");
    assert_eq!(info.driver, "qcom-camss");
    assert!(!info.is_usb);
    assert!(info.vendor_id.is_none());
    assert!(has_platform_camera_in_sysfs(sysfs, true));
    assert!(!has_uvcvideo_device_in_sysfs(sysfs, true));

    // 2b. Driver mismatch & sysfs_path mismatch must fail closed
    let drv_err = verify_sysfs_platform_pin("video99", Some("ipu6"), None, true, sysfs);
    assert!(matches!(drv_err, Err(PinError::DriverMismatch { .. })));

    let path_err = verify_sysfs_platform_pin(
        "video99",
        Some("qcom-camss"),
        Some("/sys/devices/platform/other.isp"),
        true,
        sysfs,
    );
    assert!(matches!(path_err, Err(PinError::PlatformMismatch { .. })));

    // 2c. Unallowlisted driver must fail closed
    create_platform_sysfs_node(
        sysfs,
        "video98",
        "platform/soc@0/unknown.dev",
        "totally-unknown-drv",
        "Unknown Sensor",
    );
    let unk_err = verify_sysfs_platform_pin("video98", None, None, true, sysfs);
    assert!(matches!(unk_err, Err(PinError::DriverMismatch { .. })));

    // 2d. Explicit USB pin (046d:0825 or 32ac:001c) MUST fail closed and NEVER fall back to qcom-camss
    let mut usb_cfg = CameraConfig::default();
    usb_cfg.pin_mode = CameraPinMode::Usb;
    usb_cfg.vendor_id = "046d".to_string();
    usb_cfg.product_id = "0825".to_string();
    usb_cfg.has_explicit_usb_pin = true;
    // Use nonexistent device node name so we never open any host /dev/video*
    usb_cfg.device = Some("/dev/miru_nonexistent_video99".to_string());
    let usb_fail = open_pinned_device_with_sysfs(&usb_cfg, sysfs);
    assert!(usb_fail.is_err(), "USB pin must fail closed when only qcom-camss exists");

    // 2e. Mismatched USB camera (046d:0825 when 32ac:001c is expected) in sysfs must fail closed
    let tmp_usb = tempfile::tempdir().unwrap();
    create_usb_sysfs_node(
        tmp_usb.path(),
        "video97",
        "usb3/3-1",
        "uvcvideo",
        "046d",
        "0825",
        None,
        "Logitech C270",
    );
    assert!(has_uvcvideo_device_in_sysfs(tmp_usb.path(), true));
    let mut cfg_32ac = CameraConfig::default();
    cfg_32ac.has_explicit_usb_pin = true;
    let res_usb = open_pinned_device_with_sysfs(&cfg_32ac, tmp_usb.path());
    assert!(matches!(res_usb, Err(PinError::NoMatchingDevice { .. })));

    // Verify all documented MIPI drivers are allowlisted
    for drv in PHYSICAL_CAMERA_DRIVERS {
        assert!(is_allowlisted_physical_driver(drv), "driver {drv} should be allowlisted");
    }
    assert!(!is_allowlisted_physical_driver("v4l2loopback"));
    assert!(!is_allowlisted_physical_driver("vivid"));

    // V4L2 capability bitmask checks (single-planar & MPLANE + streaming vs meta-only)
    assert!(is_capture_capable_caps(V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING));
    assert!(is_capture_capable_caps(V4L2_CAP_VIDEO_CAPTURE_MPLANE | V4L2_CAP_STREAMING));
    assert!(!is_capture_capable_caps(V4L2_CAP_META_CAPTURE | V4L2_CAP_STREAMING));
    assert!(!is_capture_capable_caps(V4L2_CAP_VIDEO_CAPTURE));
}

#[cfg(feature = "test-camera")]
#[test]
fn replay_camera_supports_qcom_camss_platform_pin_and_rejects_usb_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path().join("sysfs");
    let seq_ok = tmp.path().join("seq_camss");
    fs::create_dir_all(&seq_ok).unwrap();

    create_platform_sysfs_node(
        &sysfs,
        "video99",
        "platform/soc@0/acb3000.isp",
        "qcom-camss",
        "Surface Camera Front",
    );

    // Create a minimal 8x8 PNG frame
    let img = image::RgbImage::from_raw(8, 8, vec![120u8; 8 * 8 * 3]).unwrap();
    img.save(seq_ok.join("001.png")).unwrap();
    fs::write(
        seq_ok.join("manifest.json"),
        r#"{"driver": "qcom-camss", "frames": ["001.png"]}"#,
    )
    .unwrap();

    let mut cfg = CameraConfig::default();
    cfg.device = Some("/dev/video99".to_string());
    cfg.pin_mode = CameraPinMode::Platform;
    cfg.driver = Some("qcom-camss".to_string());
    cfg.mock_sysfs_dir = Some(sysfs.clone());
    cfg.test_sequence_dir = Some(seq_ok.clone());

    let mut sess = CameraSession::open(&cfg).expect("open qcom-camss replay session");
    assert_eq!(sess.pin_info().driver, "qcom-camss");
    let frame = sess.next_frame(1000).expect("read frame");
    assert_eq!((frame.width, frame.height), (8, 8));
    sess.close();

    // If explicit USB pin 32ac:001c is active, qcom-camss platform node must fail closed
    let mut usb_cfg = CameraConfig::default();
    usb_cfg.device = Some("/dev/video99".to_string());
    usb_cfg.has_explicit_usb_pin = true;
    usb_cfg.mock_sysfs_dir = Some(sysfs);
    usb_cfg.test_sequence_dir = Some(seq_ok);
    let err = ReplayCamera::open(&usb_cfg, usb_cfg.test_sequence_dir.as_deref().unwrap());
    assert!(matches!(err, Err(CaptureError::Pin(PinError::DriverMismatch { .. }))));
}

// ============================================================================
// 3. Virtual / loopback rejection across V4L2, libcamera, and PipeWire
// ============================================================================

#[test]
fn virtual_and_loopback_rejection_across_all_backends() {
    for virtual_name in [
        "v4l2loopback",
        "V4L2 Loopback",
        "loopback-cam",
        "vivid",
        "obs-virtual-cam",
        "OBS Virtual Camera",
        "DroidCam",
        "Iriun Webcam",
        "vcam",
        "Dummy video device (0x0000)",
        "ScreenCast",
        "xdg-desktop-portal",
    ] {
        assert!(
            is_virtual_camera_name(virtual_name),
            "expected virtual rejection for {virtual_name:?}"
        );
    }
    assert!(is_loopback_name("v4l2loopback"));
    assert!(!is_virtual_camera_name("qcom-camss"));
    assert!(!is_virtual_camera_name("Surface Camera Front"));
    assert!(!is_virtual_camera_name("HD Pro Webcam C922"));

    // 3a. Sysfs /sys/devices/virtual symlink rejection (even if driver/name is spoofed)
    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path();
    let virt_target = sysfs.join("devices/virtual/video4linux/video9");
    let v4l_node = sysfs.join("class/video4linux/video9");
    fs::create_dir_all(&virt_target).unwrap();
    fs::create_dir_all(&v4l_node).unwrap();
    fs::write(virt_target.join("uevent"), "DRIVER=qcom-camss\n").unwrap();
    fs::write(v4l_node.join("name"), "Spoofed Physical Camera\n").unwrap();
    symlink(&virt_target, v4l_node.join("device")).unwrap();

    assert!(is_virtual_sysfs_path(&fs::canonicalize(&virt_target).unwrap(), sysfs));
    let v_err = verify_sysfs_platform_pin("video9", None, None, true, sysfs);
    assert!(matches!(v_err, Err(PinError::VirtualCameraRejected { .. })));
    assert!(!has_platform_camera_in_sysfs(sysfs, true));

    // 3b. libcamera parser & filter rejects v4l2loopback / vivid / virtual / screencast
    let cam_out = "\
Available cameras:
1: Virtual Camera (v4l2loopback-0)
2: vivid (vivid-000)
3: OBS Virtual Camera (obs-virtual-0)
4: Internal Front RGB (/base/soc@0/cci@ac4a000/i2c-bus@0/ov5693@36)
";
    let parsed_cam = parse_cam_list_output(cam_out);
    assert_eq!(parsed_cam.len(), 4);
    let cfg = CameraConfig::default();
    let filtered = filter_and_rank_libcamera_cameras(parsed_cam, &cfg).expect("keep physical cam");
    assert_eq!(filtered.len(), 1);
    assert_eq!(
        filtered[0].id,
        "/base/soc@0/cci@ac4a000/i2c-bus@0/ov5693@36"
    );

    // If ONLY virtual cameras exist in libcamera, filter returns error
    let only_virt = parse_cam_list_output("1: Dummy video device (/sys/devices/virtual/video0)\n");
    let only_virt_err = filter_and_rank_libcamera_cameras(only_virt, &cfg);
    assert!(matches!(
        only_virt_err,
        Err(CaptureError::Pin(PinError::VirtualCameraRejected { .. }))
    ));

    // gst-device-monitor-1.0 parser + filter rejects virtual even without test-camera feature
    let gst_out = "\
Device found:
  name  : Internal Front RGB
  class : Video/Source
  properties:
    api.libcamera.location = \"front\"
  gst-launch-1.0 libcamerasrc camera-name=\"/base/soc@0/camera@36\" ! ...

Device found:
  name  : v4l2loopback virtual cam
  class : Video/Source
  gst-launch-1.0 libcamerasrc camera-name=\"v4l2loopback-0\" ! ...
";
    let gst_parsed = parse_gst_device_monitor_output(gst_out);
    let gst_filtered = filter_and_rank_libcamera_cameras(gst_parsed, &cfg).unwrap();
    assert_eq!(gst_filtered.len(), 1);
    assert_eq!(gst_filtered[0].id, "/base/soc@0/camera@36");

    // 3c. PipeWire pw-dump parser rejects v4l2loopback, vivid, ScreenCast, xdg-desktop-portal, and /sys/devices/virtual
    let pw_json = serde_json::json!([
        {
            "id": 40,
            "type": "PipeWire:Interface:Node",
            "info": { "props": { "media.class": "Video/Source", "node.name": "v4l2_input.video9", "node.description": "Spoofed PipeWire", "api.v4l2.path": "/dev/video9" } }
        },
        {
            "id": 41,
            "type": "PipeWire:Interface:Node",
            "info": { "props": { "media.class": "Video/Source", "node.name": "xdg-desktop-portal-screencast", "media.role": "Screen", "node.description": "ScreenCast" } }
        },
        {
            "id": 42,
            "type": "PipeWire:Interface:Node",
            "info": { "props": { "media.class": "Video/Source", "node.name": "vivid-node", "api.v4l2.cap.driver": "vivid" } }
        },
        {
            "id": 43,
            "type": "PipeWire:Interface:Node",
            "info": { "props": {
                "media.class": "Video/Source",
                "object.serial": 9001,
                "node.name": "libcamera_input._base_soc_0_camera_36",
                "node.description": "Surface Front RGB",
                "api.libcamera.path": "/base/soc@0/cci@ac4a000/i2c-bus@0/ov5693@36"
            } }
        }
    ])
    .to_string();
    let pw_nodes = parse_pw_dump_cameras_with_sysfs(&pw_json, true, sysfs)
        .expect("physical PipeWire node kept");
    assert_eq!(pw_nodes.len(), 1);
    assert_eq!(pw_nodes[0].node_id, 43);
    assert_eq!(pw_nodes[0].target_object(), "9001");

    // PipeWire with only virtual/screencast nodes must fail closed
    let pw_only_virt = serde_json::json!([
        {
            "id": 50,
            "type": "PipeWire:Interface:Node",
            "info": { "props": { "media.class": "Video/Source", "node.name": "obs-virtual-cam", "node.description": "OBS Virtual" } }
        }
    ])
    .to_string();
    let pw_err = parse_pw_dump_cameras(&pw_only_virt, true);
    assert!(matches!(
        pw_err,
        Err(CaptureError::Pin(PinError::VirtualCameraRejected { .. }))
    ));
}

#[cfg(feature = "test-camera")]
#[test]
fn libcamera_discovery_from_output_rejects_virtual_and_parses_gst_fallback() {
    let gst_out = r#"
Device found:
  name  : Internal Front RGB
  class : Video/Source
  properties:
    api.libcamera.location = "front"
  gst-launch-1.0 libcamerasrc camera-name="/base/soc@0/camera@36" ! ...

Device found:
  name  : v4l2loopback virtual cam
  class : Video/Source
  gst-launch-1.0 libcamerasrc camera-name="v4l2loopback-0" ! ...
"#;
    let cfg = CameraConfig::default();
    let cams = discover_libcamera_cameras_from_output("", Some(gst_out), &cfg)
        .expect("gst-device-monitor fallback should parse physical cam");
    assert_eq!(cams.len(), 1);
    assert_eq!(cams[0].id, "/base/soc@0/camera@36");
    assert_eq!(cams[0].location.as_deref(), Some("front"));
}

// ============================================================================
// 4. IR / depth sensor filtering vs RGB preference
// ============================================================================

#[test]
fn ir_and_depth_sensors_deprioritized_and_ir_formats_rejected() {
    for ir_name in [
        "Integrated IR Camera",
        "Surface IR (ov7251)",
        "ov9282",
        "Infrared Sensor",
        "Depth Camera",
        "Camera GREY",
    ] {
        assert!(
            is_ir_or_depth_sensor_name(ir_name),
            "expected IR/depth detection for {ir_name:?}"
        );
    }
    assert!(!is_ir_or_depth_sensor_name("Surface Camera Front RGB"));
    assert!(!is_ir_or_depth_sensor_name("HD Pro Webcam C922"));

    for fmt in ["GREY", "Y8", "Y10", "Y16", "Z16", "R8", "GRAY8"] {
        assert!(is_ir_or_depth_format_name(fmt), "expected IR format {fmt}");
    }
    assert!(!is_ir_or_depth_format_name("NV12"));
    assert!(!is_ir_or_depth_format_name("RGB888"));

    // libcamera ranking prefers front RGB over rear RGB and IR ov7251
    let cam_out = "\
1: ov7251 IR Front (/base/soc@0/i2c-bus@1/ov7251@60)
2: Rear Camera (/base/soc@0/i2c-bus@2/imx563@1a)
3: Front RGB Camera (/base/soc@0/i2c-bus@0/ov5693@36)
";
    let parsed = parse_cam_list_output(cam_out);
    let ranked = filter_and_rank_libcamera_cameras(parsed, &CameraConfig::default()).unwrap();
    assert_eq!(ranked[0].model, "Front RGB Camera");
    assert_eq!(ranked[1].model, "Rear Camera");
    assert_eq!(ranked[2].model, "ov7251 IR Front");

    // PipeWire ranking prefers RGB over IR
    let pw_json = serde_json::json!([
        {
            "id": 10,
            "type": "PipeWire:Interface:Node",
            "info": { "props": { "media.class": "Video/Source", "node.name": "cam_ir_ov7251", "node.description": "Infrared Camera" } }
        },
        {
            "id": 20,
            "type": "PipeWire:Interface:Node",
            "info": { "props": { "media.class": "Video/Source", "node.name": "cam_front_rgb", "node.description": "Front RGB Camera" } }
        }
    ])
    .to_string();
    let pw_nodes = parse_pw_dump_cameras(&pw_json, true).unwrap();
    let selected = select_pipewire_camera(&pw_nodes, &CameraConfig::default()).unwrap();
    assert_eq!(selected.node_name, "cam_front_rgb");

    #[cfg(feature = "test-camera")]
    {
        // Raw/IR-only format in LibcameraCamera mock stream must be rejected
        let dummy_pin = PinnedDeviceInfo {
            device_path: PathBuf::from("/base/soc@0/ov7251"),
            driver: "libcamera".to_string(),
            card: "ov7251 IR".to_string(),
            bus_info: "/base/soc@0/ov7251".to_string(),
            vendor_id: String::new(),
            product_id: String::new(),
            serial: None,
            capabilities: V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING,
        };
        let ir_err = LibcameraCamera::open_with_mock_stream(
            dummy_pin,
            CamStreamFormat {
                width: 4,
                height: 4,
                pixelformat: "GREY".to_string(),
                stride: Some(4),
            },
            Cursor::new(vec![0u8; 16]),
        );
        assert!(matches!(ir_err, Err(CaptureError::UnsupportedPixelFormat(0))));
    }
}

// ============================================================================
// 5. Stride-aware V4L2 MPLANE / YUV / BGR converters & mock streaming/cleanup
// ============================================================================

#[test]
fn v4l2_stride_aware_color_converters_and_mplane_decoding() {
    let w = 4u32;
    let h = 2u32;

    // 5a. BGR24 with row padding stride=16 (12 useful bytes + 4 padding bytes per row)
    let mut bgr_padded = vec![0xAAu8; 16 * 2];
    for y in 0..2 {
        for x in 0..4 {
            let off = y * 16 + x * 3;
            bgr_padded[off] = 10;     // B
            bgr_padded[off + 1] = 20; // G
            bgr_padded[off + 2] = 30; // R
        }
    }
    let rgb_from_bgr = bgr24_to_rgb24(&bgr_padded, w, h, 16);
    assert_eq!(rgb_from_bgr.len(), (w * h * 3) as usize);
    assert_eq!(&rgb_from_bgr[0..3], &[30, 20, 10]);
    assert_eq!(&rgb_from_bgr[12..15], &[30, 20, 10]);

    let rgb_from_mplane_bgr =
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_BGR24, w, h, &[&bgr_padded], &[16]).unwrap();
    assert_eq!(rgb_from_mplane_bgr, rgb_from_bgr);

    // RGB24 stride padding
    let mut rgb_padded = vec![0x55u8; 16 * 2];
    rgb_padded[0..3].copy_from_slice(&[200, 100, 50]);
    rgb_padded[16..19].copy_from_slice(&[10, 20, 30]);
    let rgb_tight = rgb24_to_rgb24(&rgb_padded, w, h, 16);
    assert_eq!(&rgb_tight[0..3], &[200, 100, 50]);
    assert_eq!(&rgb_tight[12..15], &[10, 20, 30]);
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_RGB24, w, h, &[&rgb_padded], &[16]).unwrap(),
        rgb_tight
    );

    // 5b. YUYV & UYVY with stride=12 (8 useful bytes + 4 padding bytes)
    // Neutral mid-gray: Y=128, U=128, V=128 -> R=G=B ~ 130
    let mut yuyv_padded = vec![0u8; 12 * 2];
    let mut uyvy_padded = vec![0u8; 12 * 2];
    for y in 0..2 {
        for pair in 0..2 {
            let o = y * 12 + pair * 4;
            yuyv_padded[o..o + 4].copy_from_slice(&[235, 128, 16, 128]); // bright white, black
            uyvy_padded[o..o + 4].copy_from_slice(&[128, 235, 128, 16]);
        }
    }
    let rgb_yuyv = yuyv_to_rgb24_strided(&yuyv_padded, w, h, 12);
    let rgb_uyvy = uyvy_to_rgb24(&uyvy_padded, w, h, 12);
    assert_eq!(rgb_yuyv, rgb_uyvy);
    assert!(rgb_uyvy[0] >= 250 && rgb_uyvy[1] >= 250 && rgb_uyvy[2] >= 250);
    assert!(rgb_uyvy[3] <= 5 && rgb_uyvy[4] <= 5 && rgb_uyvy[5] <= 5);
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_YUYV, w, h, &[&yuyv_padded], &[12]).unwrap(),
        rgb_yuyv
    );
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_UYVY, w, h, &[&uyvy_padded], &[12]).unwrap(),
        rgb_uyvy
    );

    // 5c. NV12 / NV12M / NV21 / NV21M / YU12 / YU12M with stride=8 (w=4 + 4 pad)
    let y_plane = vec![235u8; 8 * 2]; // bright Y=235
    let uv_plane_nv12 = vec![128u8; 8]; // neutral UV
    let mut uv_red_nv12 = vec![0u8; 8];
    for x in (0..4).step_by(2) {
        uv_red_nv12[x] = 90;  // U
        uv_red_nv12[x + 1] = 240; // V -> strong red
    }
    let mut vu_red_nv21 = vec![0u8; 8];
    for x in (0..4).step_by(2) {
        vu_red_nv21[x] = 240; // V
        vu_red_nv21[x + 1] = 90;  // U
    }

    let rgb_nv12 = nv12_to_rgb24(&y_plane, &uv_red_nv12, w, h, 8, 8);
    let rgb_nv21 = nv21_to_rgb24(&y_plane, &vu_red_nv21, w, h, 8, 8);
    assert_eq!(rgb_nv12, rgb_nv21);
    assert!(rgb_nv12[0] > 200 && rgb_nv12[2] < 180, "expected reddish pixel: {:?}", &rgb_nv12[0..3]);

    // MPLANE NV12M & NV21M (2 separate planes) vs single-plane packed NV12/NV21
    assert_eq!(
        decode_v4l2_planes_to_rgb24(
            V4L2_PIX_FMT_NV12M,
            w,
            h,
            &[&y_plane, &uv_red_nv12],
            &[8, 8]
        )
        .unwrap(),
        rgb_nv12
    );
    assert_eq!(
        decode_v4l2_planes_to_rgb24(
            V4L2_PIX_FMT_NV21M,
            w,
            h,
            &[&y_plane, &vu_red_nv21],
            &[8, 8]
        )
        .unwrap(),
        rgb_nv21
    );
    let mut packed_nv12 = y_plane.clone();
    packed_nv12.extend_from_slice(&uv_plane_nv12);
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_NV12, w, h, &[&packed_nv12], &[8]).unwrap(),
        nv12_to_rgb24(&y_plane, &uv_plane_nv12, w, h, 8, 8)
    );
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_NV21, w, h, &[&packed_nv12], &[8]).unwrap(),
        nv21_to_rgb24(&y_plane, &uv_plane_nv12, w, h, 8, 8)
    );

    // 5d. YU12 / YU12M (3 separate planes with padded strides)
    let u_plane = vec![90u8; 4]; // stride 4 for chroma (w/2 = 2)
    let v_plane = vec![240u8; 4];
    let rgb_yu12 = yu12_to_rgb24(&y_plane, &u_plane, &v_plane, w, h, 8, 4, 4);
    assert_eq!(rgb_yu12, rgb_nv12);
    assert_eq!(
        decode_v4l2_planes_to_rgb24(
            V4L2_PIX_FMT_YU12M,
            w,
            h,
            &[&y_plane, &u_plane, &v_plane],
            &[8, 4, 4]
        )
        .unwrap(),
        rgb_yu12
    );
    let mut packed_yu12 = y_plane.clone();
    packed_yu12.extend_from_slice(&vec![90u8; 4]);
    packed_yu12.extend_from_slice(&vec![240u8; 4]);
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_YU12, w, h, &[&packed_yu12], &[8]).unwrap(),
        yu12_to_rgb24(&y_plane, &[90u8; 4], &[240u8; 4], w, h, 8, 4, 4)
    );
}

#[test]
fn cam_negotiated_format_and_pipewire_runtime_resolution() {
    // Verify `cam` stderr/stdout negotiated format parser
    let cam_log = "INFO Camera camera_manager.cpp: libcamera v0.3.2\n\
                   Stream configuration adjusted to 640x480-BGR888\n\
                   stride: 1984\n";
    let parsed_fmt = parse_cam_negotiated_format(cam_log).expect("parse cam format");
    assert_eq!(parsed_fmt.width, 640);
    assert_eq!(parsed_fmt.height, 480);
    assert_eq!(parsed_fmt.pixelformat, "BGR888");
    assert_eq!(parsed_fmt.stride, Some(1984));

    // PipeWire runtime dir resolution (env + seat0 fallback)
    let tmp_pw = tempfile::tempdir().unwrap();
    let seats = tmp_pw.path().join("seats");
    let run_user = tmp_pw.path().join("run_user");
    let uid_dir = run_user.join("1000");
    fs::create_dir_all(&seats).unwrap();
    fs::create_dir_all(&uid_dir).unwrap();
    fs::write(seats.join("seat0"), "ACTIVE_UID=1000\n").unwrap();
    fs::write(uid_dir.join("pipewire-0"), "").unwrap();
    let resolved_pw = resolve_pipewire_runtime_dir_in(None, None, &seats, &run_user);
    assert_eq!(resolved_pw.as_deref(), Some(uid_dir.as_path()));
}

#[cfg(feature = "test-camera")]
#[test]
fn mock_libcamera_and_pipewire_streaming_and_cleanup() {
    // Mock LibcameraCamera stream with BGR888 + stride padding (width=4, height=2, stride=16)
    let mut bgr_frames = Vec::new();
    for frame_idx in 0..2u8 {
        let mut row_buf = vec![0u8; 16 * 2];
        for y in 0..2 {
            for x in 0..4 {
                let off = y * 16 + x * 3;
                row_buf[off] = 10 + frame_idx;     // B
                row_buf[off + 1] = 20 + frame_idx; // G
                row_buf[off + 2] = 30 + frame_idx; // R
            }
        }
        bgr_frames.extend_from_slice(&row_buf);
    }

    let lc_pin = PinnedDeviceInfo {
        device_path: PathBuf::from("/base/soc@0/camera@36"),
        driver: "qcom-camss".to_string(),
        card: "Front RGB".to_string(),
        bus_info: "/base/soc@0/camera@36".to_string(),
        vendor_id: String::new(),
        product_id: String::new(),
        serial: None,
        capabilities: V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING,
    };
    let mut lc = LibcameraCamera::open_with_mock_stream(
        lc_pin,
        CamStreamFormat {
            width: 4,
            height: 2,
            pixelformat: "BGR888".to_string(),
            stride: Some(16),
        },
        Cursor::new(bgr_frames),
    )
    .expect("open mock LibcameraCamera");

    let f0 = lc.next_frame(500).expect("lc frame 0");
    assert_eq!((f0.width, f0.height, f0.sequence), (4, 2, 0));
    assert_eq!(&f0.rgb[0..3], &[30, 20, 10]);
    let (f1, dropped) = lc.next_latest_frame_counted(500).expect("lc frame 1");
    assert_eq!(dropped, 0);
    assert_eq!(f1.sequence, 1);
    assert_eq!(&f1.rgb[0..3], &[31, 21, 11]);
    assert!(matches!(lc.next_frame(500), Err(CaptureError::EndOfStream)));
    lc.close();

    // Mock PipewireCamera stream + close cleanup
    let pw_pin = PinnedDeviceInfo {
        device_path: PathBuf::from("libcamera_input.front"),
        driver: "pipewire".to_string(),
        card: "Surface Front RGB".to_string(),
        bus_info: "pipewire:9001".to_string(),
        vendor_id: String::new(),
        product_id: String::new(),
        serial: None,
        capabilities: V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING,
    };
    let pw_rgb = vec![42u8; 4 * 2 * 3];
    let mut pw = PipewireCamera::open_with_mock_stream(pw_pin, 4, 2, Cursor::new(pw_rgb));
    let pf0 = pw.next_frame(500).expect("pw frame 0");
    assert_eq!((pf0.width, pf0.height, pf0.rgb.len()), (4, 2, 24));
    assert_eq!(&pf0.rgb[0..3], &[42, 42, 42]);
    assert!(matches!(pw.next_frame(500), Err(CaptureError::EndOfStream)));
    pw.close();
}

#[test]
fn auto_device_platform_dispatch_regression() {
    let offline_auto_cfg = || {
        FaceConfig::from_toml_str(&base_toml_with_camera(
            r#"
device = "/dev/video0"
backend = "auto"
pin_mode = "auto"
"#,
        ))
        .expect("parse offline auto config")
        .camera
    };

    // 1. qcom-camss physical node on video0 with auto/offline config -> true (dispatches to libcamera/platform chain)
    let tmp_camss = tempfile::tempdir().unwrap();
    create_platform_sysfs_node(
        tmp_camss.path(),
        "video0",
        "platform/soc@0/acb3000.isp",
        "qcom-camss",
        "Qualcomm Camera Subsystem",
    );
    let cfg_auto = offline_auto_cfg();
    assert!(!cfg_auto.has_explicit_usb_pin);
    assert!(
        should_try_platform_backend_for_auto_device(&cfg_auto, tmp_camss.path()),
        "expected qcom-camss on video0 with auto config to dispatch to platform backend chain"
    );

    // 2. Explicit USB pin (046d:0825) even when video0 is qcom-camss -> false (must fail closed)
    let cfg_explicit_usb = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
device = "/dev/video0"
backend = "auto"
pin_mode = "auto"
vendor_id = "046d"
product_id = "0825"
"#,
    ))
    .expect("parse explicit USB pin config")
    .camera;
    assert!(cfg_explicit_usb.has_explicit_usb_pin);
    assert!(
        !should_try_platform_backend_for_auto_device(&cfg_explicit_usb, tmp_camss.path()),
        "explicit USB pin must not dispatch to platform backend chain even if video0 is qcom-camss"
    );

    // 3. v4l2loopback or /sys/devices/virtual on video0 -> false (must fail closed via V4l2Camera)
    let tmp_loop = tempfile::tempdir().unwrap();
    let loop_dev = tmp_loop.path().join("class/video4linux/video0/device");
    fs::create_dir_all(&loop_dev).unwrap();
    fs::write(loop_dev.join("uevent"), "DRIVER=v4l2loopback\n").unwrap();
    assert!(
        !should_try_platform_backend_for_auto_device(&cfg_auto, tmp_loop.path()),
        "v4l2loopback on video0 must return false so V4l2Camera fails closed"
    );

    let tmp_virt = tempfile::tempdir().unwrap();
    let virt_target = tmp_virt.path().join("devices/virtual/video4linux/video0");
    let v4l_virt = tmp_virt.path().join("class/video4linux/video0");
    fs::create_dir_all(&virt_target).unwrap();
    fs::create_dir_all(&v4l_virt).unwrap();
    fs::write(virt_target.join("uevent"), "DRIVER=qcom-camss\n").unwrap();
    symlink(&virt_target, v4l_virt.join("device")).unwrap();
    assert!(
        !should_try_platform_backend_for_auto_device(&cfg_auto, tmp_virt.path()),
        "/sys/devices/virtual symlink on video0 must return false"
    );

    // 4. uvcvideo on video0 -> false (enforces USB pinning)
    let tmp_uvc = tempfile::tempdir().unwrap();
    create_usb_sysfs_node(
        tmp_uvc.path(),
        "video0",
        "usb3/3-1",
        "uvcvideo",
        "046d",
        "085c",
        None,
        "HD Pro Webcam C922",
    );
    assert!(
        !should_try_platform_backend_for_auto_device(&cfg_auto, tmp_uvc.path()),
        "uvcvideo on video0 must return false to enforce USB pinning"
    );
}

#[test]
fn ir_modality_extensibility_preserves_rgb_defaults() {
    let rgb_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(r#"device = "/dev/video0""#))
        .expect("parse default modality");
    assert_eq!(rgb_cfg.camera.modality, CameraModality::Rgb);

    let ir_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
device = "/dev/video2"
modality = "ir"
"#,
    ))
    .expect("parse ir modality");
    assert_eq!(ir_cfg.camera.modality, CameraModality::Ir);

    let auto_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(r#"modality = "auto""#))
        .expect("parse auto modality");
    assert_eq!(auto_cfg.camera.modality, CameraModality::Auto);
    assert_eq!(PadModality::default(), PadModality::Rgb);

    // GREY format rejected under RGB-only default, allowed under IR and Auto.
    assert!(!is_supported_v4l2_pixfmt_for_modality(
        V4L2_PIX_FMT_GREY,
        CameraModality::Rgb
    ));
    assert!(is_supported_v4l2_pixfmt_for_modality(
        V4L2_PIX_FMT_GREY,
        CameraModality::Ir
    ));
    assert!(is_supported_v4l2_pixfmt_for_modality(
        V4L2_PIX_FMT_GREY,
        CameraModality::Auto
    ));

    // Strided GREY -> 3-channel RGB24 replication.
    let grey_padded = [10u8, 20, 30, 0xFF, 40, 50, 60, 0xFF];
    let rep = grey8_to_rgb24(&grey_padded, 3, 2, 4);
    assert_eq!(
        rep,
        vec![
            10, 10, 10, 20, 20, 20, 30, 30, 30, 40, 40, 40, 50, 50, 50, 60, 60, 60
        ]
    );
    assert_eq!(
        decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_GREY, 3, 2, &[&grey_padded], &[4]).unwrap(),
        rep
    );

    // Libcamera ranking prioritizes IR sensor when CameraModality::Ir, while RGB stays first for Rgb.
    let cam_out = "\
1: ov7251 IR Front (/base/soc@0/i2c-bus@1/ov7251@60)
2: Front RGB Camera (/base/soc@0/i2c-bus@0/ov5693@36)
";
    let parsed_rgb = filter_and_rank_libcamera_cameras(
        parse_cam_list_output(cam_out),
        &rgb_cfg.camera,
    )
    .unwrap();
    assert_eq!(parsed_rgb[0].model, "Front RGB Camera");

    let parsed_ir = filter_and_rank_libcamera_cameras(
        parse_cam_list_output(cam_out),
        &ir_cfg.camera,
    )
    .unwrap();
    assert_eq!(parsed_ir[0].model, "ov7251 IR Front");

    #[cfg(feature = "test-camera")]
    {
        let tmp = tempfile::tempdir().unwrap();
        let img = image::RgbImage::from_raw(4, 4, vec![99u8; 4 * 4 * 3]).unwrap();
        img.save(tmp.path().join("001.png")).unwrap();
        fs::write(
            tmp.path().join("manifest.json"),
            r#"{"frames": ["001.png"], "modality": "ir_gray8"}"#,
        )
        .unwrap();
        let mut rep_cfg = CameraConfig::default();
        rep_cfg.modality = CameraModality::Ir;
        rep_cfg.test_sequence_dir = Some(tmp.path().to_path_buf());
        let mut sess = CameraSession::open(&rep_cfg).unwrap();
        let frm = sess.next_frame(500).unwrap();
        assert_eq!(frm.modality, FrameModality::IrGray8);
        sess.close();
    }
}

// ============================================================================
// 11. Surface Pro 11 (x1e80100) regressions: Issues #1 & #3
// ============================================================================

#[test]
fn surface_pro_11_internal_back_camera_never_beats_front() {
    // Exact `cam -l` fixture from Surface Pro 11 (x1e80100) where both cameras
    // contain "Internal" and the rear sensor is enumerated first.
    let cam_out = "\
Available cameras:
1: Internal back camera (/base/soc@0/cci@ac15000/i2c-bus@1/camera@10)
2: 'vd55g0' (/base/soc@0/cci@ac15000/i2c-bus@0/camera@60)
3: Internal front camera (/base/soc@0/cci@ac16000/i2c-bus@1/camera@1a)
";
    let parsed = parse_cam_list_output(cam_out);
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].location.as_deref(), Some("back"));
    assert_eq!(parsed[1].location.as_deref(), None);
    assert_eq!(parsed[2].location.as_deref(), Some("front"));

    let ranked = filter_and_rank_libcamera_cameras(parsed, &CameraConfig::default()).unwrap();
    assert_eq!(
        ranked[0].id,
        "/base/soc@0/cci@ac16000/i2c-bus@1/camera@1a",
        "Front camera must always rank first even when 'Internal back camera' is listed first"
    );
    assert_eq!(
        ranked.last().unwrap().id,
        "/base/soc@0/cci@ac15000/i2c-bus@1/camera@10",
        "Rear camera must rank last"
    );

    // Authoritative Location properties from `cam -c <id> -p` / `cam -l -p`
    assert_eq!(
        parse_libcamera_location_property("Location = CameraLocationFront\nModel = imx681\n"),
        Some("front".to_string())
    );
    assert_eq!(
        parse_libcamera_location_property("Location = CameraLocationBack\nModel = ov13858\n"),
        Some("back".to_string())
    );
    assert_eq!(
        parse_libcamera_location_property("Location = CameraLocationExternal\n"),
        Some("external".to_string())
    );

    // Indented Location line overrides ambiguous sensor name in `cam -l -p`
    let cam_lp = "\
1: 'ov13858' (/base/soc@0/cci@ac15000/i2c-bus@1/camera@10)
    Location = CameraLocationBack
2: 'imx681' (/base/soc@0/cci@ac16000/i2c-bus@1/camera@1a)
    Location = CameraLocationFront
";
    let ranked_lp =
        filter_and_rank_libcamera_cameras(parse_cam_list_output(cam_lp), &CameraConfig::default())
            .unwrap();
    assert_eq!(ranked_lp[0].id, "/base/soc@0/cci@ac16000/i2c-bus@1/camera@1a");
    assert_eq!(ranked_lp[0].location.as_deref(), Some("front"));
    assert_eq!(ranked_lp[1].location.as_deref(), Some("back"));
}

#[test]
fn stderr_selector_skips_benign_mesa_shader_cache_notice() {
    let stderr = "\
Failed to create /root/.cache for shader cache (Read-only file system)---disabling.
[0:01:02.123456] INFO Camera camera_manager.cpp:325 libcamera v0.7.2
[0:01:02.456789] ERROR DmaBufAllocator dma_buf_allocator.cpp:251 Could not allocate buffer: dma-heap allocation failure
";
    let chosen = select_meaningful_stderr_line(stderr).expect("error line");
    assert!(
        chosen.contains("DmaBufAllocator") && chosen.contains("dma-heap allocation failure"),
        "Expected real DMA allocation error instead of Mesa cache notice, got: {chosen}"
    );
}

// ============================================================================
// 12. Apple Silicon (apple-isp) & Intel Mac (facetimehd) regression: Issue #5
// ============================================================================

#[test]
fn apple_silicon_apple_isp_platform_pin_and_v4l2_first_dispatch() {
    assert!(is_allowlisted_physical_driver("apple-isp"));
    assert!(is_allowlisted_physical_driver("facetimehd"));
    assert!(is_direct_v4l2_platform_driver("apple-isp"));
    assert!(is_direct_v4l2_platform_driver("facetimehd"));
    assert!(!is_direct_v4l2_platform_driver("qcom-camss"));

    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path();

    // Exact sysfs layout from M1 MacBook Pro (Issue #5)
    let isp_canon = create_platform_sysfs_node(
        sysfs,
        "video0",
        "platform/soc/22a000000.isp",
        "apple-isp",
        "FaceTime HD Camera",
    );

    let info = verify_sysfs_platform_pin(
        "video0",
        Some("apple-isp"),
        Some(&isp_canon.display().to_string()),
        true,
        sysfs,
    )
    .expect("apple-isp platform sysfs pin should succeed");
    assert_eq!(info.driver, "apple-isp");
    assert_eq!(info.card.as_deref(), Some("FaceTime HD Camera"));
    assert!(!info.is_usb);
    assert!(has_platform_camera_in_sysfs(sysfs, true));

    // Driver mismatch and sysfs path mismatch still fail closed
    assert!(matches!(
        verify_sysfs_platform_pin("video0", Some("qcom-camss"), None, true, sysfs),
        Err(PinError::DriverMismatch { .. })
    ));
    assert!(matches!(
        verify_sysfs_platform_pin(
            "video0",
            Some("apple-isp"),
            Some("/sys/devices/platform/soc/999999.isp"),
            true,
            sysfs,
        ),
        Err(PinError::PlatformMismatch { .. })
    ));

    // Spoofed apple-isp under /sys/devices/virtual must still be rejected
    let virt_tmp = tempfile::tempdir().unwrap();
    let virt_target = virt_tmp.path().join("devices/virtual/video4linux/video0");
    let virt_v4l = virt_tmp.path().join("class/video4linux/video0");
    fs::create_dir_all(&virt_target).unwrap();
    fs::create_dir_all(&virt_v4l).unwrap();
    fs::write(virt_target.join("uevent"), "DRIVER=apple-isp\n").unwrap();
    fs::write(virt_v4l.join("name"), "FaceTime HD Camera\n").unwrap();
    symlink(&virt_target, virt_v4l.join("device")).unwrap();
    assert!(matches!(
        verify_sysfs_platform_pin("video0", Some("apple-isp"), None, true, virt_tmp.path()),
        Err(PinError::VirtualCameraRejected { .. })
    ));

    // Exact config from Issue #5 prefers V4L2 before libcamera in backend = "auto"
    let apple_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(&format!(
        r#"
device = "/dev/video0"
backend = "auto"
pin_mode = "platform"
driver = "apple-isp"
sysfs_path = "{}"
modality = "auto"
width = 640
height = 480
fps = 30
reject_v4l2loopback = true
"#,
        isp_canon.display()
    )))
    .expect("parse Apple Silicon config")
    .camera;
    assert!(should_try_platform_backend_for_auto_device(&apple_cfg, sysfs));
    assert!(should_prefer_v4l2_in_platform_chain(&apple_cfg, sysfs));

    // Auto-detected apple-isp without explicit driver field also prefers V4L2
    let auto_cfg = FaceConfig::from_toml_str(&base_toml_with_camera(
        r#"
device = "/dev/video0"
backend = "auto"
pin_mode = "auto"
"#,
    ))
    .expect("parse auto config")
    .camera;
    assert!(should_prefer_v4l2_in_platform_chain(&auto_cfg, sysfs));

    // Explicit libcamera_id overrides V4L2-first preference
    let mut lc_override = apple_cfg.clone();
    lc_override.libcamera_id = Some("/base/soc/isp@22a000000".to_string());
    assert!(!should_prefer_v4l2_in_platform_chain(&lc_override, sysfs));

    // qcom-camss continues to prefer libcamera SoftISP first
    let camss_tmp = tempfile::tempdir().unwrap();
    create_platform_sysfs_node(
        camss_tmp.path(),
        "video0",
        "platform/soc@0/acb3000.isp",
        "qcom-camss",
        "Qualcomm Camera Subsystem",
    );
    assert!(!should_prefer_v4l2_in_platform_chain(&auto_cfg, camss_tmp.path()));

    // Verify Apple Silicon V4L2 device caps (0x04200001) and single-planar 640x480 NV12 decoding
    assert!(is_capture_capable_caps(0x0420_0001));
    let w = 640u32;
    let h = 480u32;
    let mut nv12_buf = vec![180u8; (w * h) as usize];
    nv12_buf.extend(std::iter::repeat_n(128u8, (w * h / 2) as usize));
    let rgb = decode_v4l2_planes_to_rgb24(V4L2_PIX_FMT_NV12, w, h, &[&nv12_buf], &[w]).unwrap();
    assert_eq!(rgb.len(), (w * h * 3) as usize);

    #[cfg(feature = "test-camera")]
    {
        let seq_dir = tmp.path().join("seq_apple");
        fs::create_dir_all(&seq_dir).unwrap();
        let img = image::RgbImage::from_raw(8, 8, vec![128u8; 8 * 8 * 3]).unwrap();
        img.save(seq_dir.join("001.png")).unwrap();
        fs::write(
            seq_dir.join("manifest.json"),
            r#"{"driver": "apple-isp", "frames": ["001.png"]}"#,
        )
        .unwrap();

        let mut replay_cfg = apple_cfg;
        replay_cfg.mock_sysfs_dir = Some(sysfs.to_path_buf());
        replay_cfg.test_sequence_dir = Some(seq_dir);
        let mut sess = CameraSession::open(&replay_cfg).expect("open apple-isp replay session");
        assert_eq!(sess.pin_info().driver, "apple-isp");
        let frame = sess.next_frame(1000).expect("read apple-isp frame");
        assert_eq!((frame.width, frame.height), (8, 8));
        sess.close();
    }
}
