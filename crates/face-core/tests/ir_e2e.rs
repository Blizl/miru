use std::fs;
#[cfg(feature = "test-camera")]
use std::io::Cursor;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
#[cfg(feature = "test-camera")]
use face_core::camera_pin::{
    PinnedDeviceInfo, V4L2_CAP_STREAMING, V4L2_CAP_VIDEO_CAPTURE, is_ir_or_depth_format_name,
};
use face_core::camera_pin::{
    find_ir_video_device_in_sysfs, has_ir_camera_in_sysfs, is_ir_or_depth_sensor_name,
};
#[cfg(feature = "test-camera")]
use face_core::capture::{
    CamStreamFormat, CameraSession, CaptureError, LibcameraCamera, camera_config_for_auto_ir_probe,
};
use face_core::capture::{
    FrameModality, IrStrobeAction, IrStrobeTracker, V4L2_PIX_FMT_GREY, V4L2_PIX_FMT_MJPEG,
    V4L2_PIX_FMT_Y10, V4L2_PIX_FMT_Y12, V4L2_PIX_FMT_Y16, V4L2_PIX_FMT_YUYV,
    decode_v4l2_planes_to_rgb24, detect_ir_camera_available_with_sysfs,
    filter_and_rank_libcamera_cameras, frame_modality_for_v4l2_pixfmt, is_ir_frame_emitter_off,
    is_supported_v4l2_pixfmt_for_modality, negotiate_v4l2_priority, parse_cam_list_output,
    resolve_v4l2_frame_modality, y16_to_rgb24_adaptive,
};
#[cfg(feature = "test-camera")]
use face_core::config::PadModelConfig;
use face_core::config::{CameraConfig, CameraModality, FaceConfig, PadModality};
#[cfg(feature = "test-camera")]
use face_core::inference::InferenceEngine;
#[cfg(feature = "test-camera")]
use face_core::pipeline::{
    NoopFlashCoordinator, ScanDecision, ScanTiming, capture_enrollment_embeddings_with_diag,
    run_verification_scan_timed,
};
use face_core::store::{
    build_enrolled_template, build_enrolled_template_with_modality, load_template, save_template,
    template_modality_for_user,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn create_usb_sysfs_node(
    sysfs_root: &Path,
    dev_name: &str,
    bus_rel: &str,
    driver: &str,
    vid: &str,
    pid: &str,
    card_name: &str,
) {
    let dev_dir = sysfs_root.join("devices").join(bus_rel);
    let iface_dir = dev_dir.join("1.0");
    let v4l_dir = sysfs_root.join("class").join("video4linux").join(dev_name);
    fs::create_dir_all(&iface_dir).unwrap();
    fs::create_dir_all(&v4l_dir).unwrap();
    fs::write(dev_dir.join("idVendor"), format!("{vid}\n")).unwrap();
    fs::write(dev_dir.join("idProduct"), format!("{pid}\n")).unwrap();
    fs::write(iface_dir.join("uevent"), format!("DRIVER={driver}\n")).unwrap();
    fs::write(v4l_dir.join("name"), format!("{card_name}\n")).unwrap();
    symlink(&iface_dir, v4l_dir.join("device")).unwrap();
}

#[test]
fn y16_adaptive_decoding_10bit_12bit_16bit_and_emitter_off() {
    // 1. Dark 10-bit IR stream packed in Y16 (values 20..300 out of 1023) with stride padding.
    let w = 16u32;
    let h = 16u32;
    let stride = 40u32; // 32 bytes active + 8 bytes padding per row
    let mut raw10 = vec![0xEEu8; (stride * h) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let val: u16 = (20 + ((y * 16 + x) as u32 * 280) / 255) as u16;
            let off = y * stride as usize + x * 2;
            raw10[off..off + 2].copy_from_slice(&val.to_le_bytes());
        }
    }
    let rgb10 = y16_to_rgb24_adaptive(&raw10, w, h, stride);
    assert_eq!(rgb10.len(), (w * h * 3) as usize);
    // R == G == B across every pixel, stretched cleanly from ~0 to ~255.
    for px in rgb10.as_chunks::<3>().0 {
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
    }
    assert!(rgb10[0] <= 10, "min pixel should map near 0, got {}", rgb10[0]);
    let last_px = rgb10[rgb10.len() - 3];
    assert!(last_px >= 245, "max pixel should map near 255, got {last_px}");
    assert!(!is_ir_frame_emitter_off(&rgb10));

    // V4L2 decode dispatch matches y16_to_rgb24_adaptive for Y16, Y10, and Y12.
    for fmt in [V4L2_PIX_FMT_Y16, V4L2_PIX_FMT_Y10, V4L2_PIX_FMT_Y12] {
        assert_eq!(
            decode_v4l2_planes_to_rgb24(fmt, w, h, &[&raw10], &[stride]).unwrap(),
            rgb10
        );
        assert!(!is_supported_v4l2_pixfmt_for_modality(fmt, CameraModality::Rgb));
        assert!(is_supported_v4l2_pixfmt_for_modality(fmt, CameraModality::Ir));
        assert!(is_supported_v4l2_pixfmt_for_modality(fmt, CameraModality::Auto));
        assert_eq!(frame_modality_for_v4l2_pixfmt(fmt), FrameModality::IrGray16);
    }
    assert_eq!(
        frame_modality_for_v4l2_pixfmt(V4L2_PIX_FMT_GREY),
        FrameModality::IrGray8
    );

    // 2. 12-bit IR stream packed in Y16 (values 200..2600 out of 4095).
    let mut raw12 = vec![0u8; (w * h * 2) as usize];
    for i in 0..(w * h) as usize {
        let val: u16 = 200 + ((i as u32 * 2400) / 255) as u16;
        raw12[i * 2..i * 2 + 2].copy_from_slice(&val.to_le_bytes());
    }
    let rgb12 = y16_to_rgb24_adaptive(&raw12, w, h, w * 2);
    assert!(rgb12[0] <= 10);
    assert!(rgb12[rgb12.len() - 3] >= 245);
    assert!(!is_ir_frame_emitter_off(&rgb12));

    // 3. Full 16-bit IR stream (values 4000..50000 out of 65535).
    let mut raw16 = vec![0u8; (w * h * 2) as usize];
    for i in 0..(w * h) as usize {
        let val: u16 = 4000 + ((i as u32 * 46000) / 255) as u16;
        raw16[i * 2..i * 2 + 2].copy_from_slice(&val.to_le_bytes());
    }
    let rgb16 = y16_to_rgb24_adaptive(&raw16, w, h, w * 2);
    assert!(rgb16[0] <= 10);
    assert!(rgb16[rgb16.len() - 3] >= 245);
    assert!(!is_ir_frame_emitter_off(&rgb16));

    // 4. All-black and dark-noise 10-bit Y16 frames must NOT be amplified and MUST trigger emitter-off.
    let raw_zero = vec![0u8; (w * h * 2) as usize];
    let rgb_zero = y16_to_rgb24_adaptive(&raw_zero, w, h, w * 2);
    assert!(is_ir_frame_emitter_off(&rgb_zero));

    let mut raw_dark_noise = vec![0u8; (w * h * 2) as usize];
    for i in 0..(w * h) as usize {
        let val: u16 = (i % 7) as u16; // 0..6 dark sensor noise out of 1023
        raw_dark_noise[i * 2..i * 2 + 2].copy_from_slice(&val.to_le_bytes());
    }
    let rgb_dark_noise = y16_to_rgb24_adaptive(&raw_dark_noise, w, h, w * 2);
    assert!(
        is_ir_frame_emitter_off(&rgb_dark_noise),
        "10-bit dark noise must remain dark and trigger emitter-off"
    );

    // Flat dark 8-bit frame -> emitter off; lit face-like 8-bit frame -> emitter on.
    assert!(is_ir_frame_emitter_off(&vec![3u8; 64 * 64 * 3]));
    assert!(is_ir_frame_emitter_off(&vec![8u8; 64 * 64 * 3]));
    let mut lit_ir = vec![0u8; 64 * 64 * 3];
    for y in 16..48 {
        for x in 16..48 {
            let idx = (y * 64 + x) * 3;
            let v = (40 + ((x + y) % 100)) as u8;
            lit_ir[idx] = v;
            lit_ir[idx + 1] = v;
            lit_ir[idx + 2] = v;
        }
    }
    assert!(!is_ir_frame_emitter_off(&lit_ir));

    // 5. Libcamera Y16/R16/R10/R12/GREY/GRAY8 format support under IR vs rejection under RGB.
    #[cfg(feature = "test-camera")]
    {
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
        for fmt_name in ["Y16", "R16", "R10", "R12"] {
            assert!(is_ir_or_depth_format_name(fmt_name));
            // Rejected under Rgb
            let err = LibcameraCamera::open_with_mock_stream_for_modality(
                dummy_pin.clone(),
                CamStreamFormat {
                    width: w,
                    height: h,
                    pixelformat: fmt_name.to_string(),
                    stride: Some(w * 2),
                },
                CameraModality::Rgb,
                Cursor::new(raw12.clone()),
            );
            assert!(matches!(err, Err(CaptureError::UnsupportedPixelFormat(0))));

            // Accepted under Ir and returns IrGray16
            let cam = LibcameraCamera::open_with_mock_stream_for_modality(
                dummy_pin.clone(),
                CamStreamFormat {
                    width: w,
                    height: h,
                    pixelformat: fmt_name.to_string(),
                    stride: Some(w * 2),
                },
                CameraModality::Ir,
                Cursor::new(raw12.clone()),
            )
            .expect("open IR mock libcamera stream");
            assert!(CameraSession::Libcamera(cam).is_ir());

            let mut cam2 = LibcameraCamera::open_with_mock_stream_for_modality(
                dummy_pin.clone(),
                CamStreamFormat {
                    width: w,
                    height: h,
                    pixelformat: fmt_name.to_string(),
                    stride: Some(w * 2),
                },
                CameraModality::Ir,
                Cursor::new(raw12.clone()),
            )
            .unwrap();
            let frm = cam2.next_frame(500).unwrap();
            assert_eq!(frm.modality, FrameModality::IrGray16);
            assert_eq!(frm.rgb, rgb12);
            cam2.close();
        }
        for fmt_name in ["GREY", "GRAY8"] {
            let mut cam = LibcameraCamera::open_with_mock_stream_for_modality(
                dummy_pin.clone(),
                CamStreamFormat {
                    width: 4,
                    height: 4,
                    pixelformat: fmt_name.to_string(),
                    stride: Some(4),
                },
                CameraModality::Ir,
                Cursor::new(vec![77u8; 16]),
            )
            .unwrap();
            let frm = cam.next_frame(500).unwrap();
            assert_eq!(frm.modality, FrameModality::IrGray8);
            assert_eq!(&frm.rgb[0..3], &[77, 77, 77]);
            cam.close();
        }
    }
}

#[test]
fn config_ir_thresholds_backward_compat_and_render_config_passthrough() {
    // 1. Legacy TOML without ir_threshold / ir_cosine_threshold deserializes cleanly.
    let legacy = FaceConfig::from_toml_str(
        r#"
[paths]
[camera]
device = "/dev/video0"
[recognition]
model_path = "/tmp/rec.onnx"
detector_path = "/tmp/det.onnx"
cosine_threshold = 0.45
[pad]
threshold = 2.09
"#,
    )
    .expect("parse legacy config");
    assert_eq!(legacy.pad.ir_threshold, None);
    assert_eq!(legacy.recognition.ir_cosine_threshold, None);
    assert!((legacy.pad.effective_threshold(FrameModality::Rgb) - 2.09).abs() < 1e-6);
    assert!((legacy.pad.effective_threshold(FrameModality::IrGray8) - 2.09).abs() < 1e-6);
    assert!((legacy.recognition.effective_cosine_threshold(FrameModality::IrGray16) - 0.45).abs() < 1e-6);

    // 2. Config with IR thresholds routes cleanly per FrameModality.
    let with_ir = FaceConfig::from_toml_str(
        r#"
[paths]
[camera]
modality = "auto"
[recognition]
model_path = "/tmp/rec.onnx"
detector_path = "/tmp/det.onnx"
cosine_threshold = 0.45
ir_cosine_threshold = 0.36
[pad]
threshold = 2.09
ir_threshold = 1.15
"#,
    )
    .expect("parse IR config");
    assert_eq!(with_ir.camera.modality, CameraModality::Auto);
    assert!((with_ir.pad.effective_threshold(FrameModality::Rgb) - 2.09).abs() < 1e-6);
    assert!((with_ir.pad.effective_threshold(FrameModality::IrGray8) - 1.15).abs() < 1e-6);
    assert!((with_ir.pad.effective_threshold(FrameModality::IrGray16) - 1.15).abs() < 1e-6);
    assert!((with_ir.recognition.effective_cosine_threshold(FrameModality::Rgb) - 0.45).abs() < 1e-6);
    assert!((with_ir.recognition.effective_cosine_threshold(FrameModality::IrGray8) - 0.36).abs() < 1e-6);

    // 3. render_config.py defaults to modality="auto" and passes through ir_threshold,
    //    ir_cosine_threshold, and per-model modality="ir".
    let root = repo_root();
    let tmp = tempfile::tempdir().unwrap();
    let sel_path = tmp.path().join("selection_ir.json");
    let out_cfg = tmp.path().join("rendered.toml");
    let mut sel: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("benchmarks/selection.json")).unwrap(),
    )
    .unwrap();
    sel["recognizer"]["ir_cosine_threshold"] = serde_json::json!(0.38);
    sel["pad"]["ir_threshold"] = serde_json::json!(1.25);
    sel["pad"]["models"].as_array_mut().unwrap().push(serde_json::json!({
        "name": "ir_pad_test",
        "scale": 1.2,
        "input_size": [224, 224],
        "channel_order": "RGB",
        "norm": "half",
        "live_index": 0,
        "weight": 1.0,
        "modality": "ir",
        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    }));
    fs::write(&sel_path, serde_json::to_string_pretty(&sel).unwrap()).unwrap();

    let status = Command::new("python3")
        .arg(root.join("packaging/config/render_config.py"))
        .arg("--selection")
        .arg(&sel_path)
        .arg("--models-dir")
        .arg("/var/lib/miru/models")
        .arg("--output")
        .arg(&out_cfg)
        .status()
        .expect("run render_config.py");
    assert!(status.success());

    let parsed = FaceConfig::load(&out_cfg).expect("load rendered IR config");
    assert_eq!(parsed.camera.modality, CameraModality::Auto);
    assert!((parsed.recognition.ir_cosine_threshold.unwrap() - 0.38).abs() < 1e-4);
    assert!((parsed.pad.ir_threshold.unwrap() - 1.25).abs() < 1e-4);
    assert!(parsed.pad.models.iter().any(|m| m.modality == PadModality::Ir));
    assert!(parsed.pad.models.iter().any(|m| m.modality == PadModality::Rgb));
}

#[test]
fn template_modality_backward_compat_roundtrip_and_helper() {
    let tmp = tempfile::tempdir().unwrap();
    let templates_dir = tmp.path().join("templates");
    fs::create_dir_all(&templates_dir).unwrap();
    let key = [0x5Au8; 32];
    let model_sha = "4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43";

    // 1. Encrypt a legacy FULTMPL1 payload JSON with NO `modality` field -> loads as "rgb".
    let legacy_json = serde_json::json!({
        "username": "legacyuser",
        "model_sha256": model_sha,
        "created_at_unix": 1700000000u64,
        "centroid": vec![0.1f32; 512],
        "embeddings": vec![vec![0.1f32; 512]],
    });
    let plaintext = serde_json::to_vec(&legacy_json).unwrap();
    let mut aad = Vec::new();
    aad.extend_from_slice(b"FULTMPL1");
    aad.extend_from_slice(b"legacyuser");
    aad.extend_from_slice(model_sha.as_bytes());
    let nonce_bytes = [0x11u8; 12];
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .unwrap();
    let mut env = Vec::new();
    env.extend_from_slice(b"FULTMPL1");
    env.extend_from_slice(&1u32.to_le_bytes());
    env.extend_from_slice(&nonce_bytes);
    env.extend_from_slice(&ct);
    let legacy_path = templates_dir.join("legacyuser.bin");
    fs::write(&legacy_path, env).unwrap();
    fs::set_permissions(&legacy_path, fs::Permissions::from_mode(0o600)).unwrap();

    let loaded_legacy = load_template(&templates_dir, &key, "legacyuser", model_sha).unwrap();
    assert_eq!(loaded_legacy.normalized_modality(), "rgb");
    assert_eq!(
        template_modality_for_user(&templates_dir, &key, "legacyuser", model_sha).as_deref(),
        Some("rgb")
    );

    // 2. Save & load IR-tagged template.
    let mut emb = [0.0f32; 512];
    emb[0] = 1.0;
    let ir_tmpl = build_enrolled_template_with_modality("iruser", model_sha, &[emb], "ir").unwrap();
    assert_eq!(ir_tmpl.normalized_modality(), "ir");
    save_template(&templates_dir, &key, &ir_tmpl).unwrap();
    let loaded_ir = load_template(&templates_dir, &key, "iruser", model_sha).unwrap();
    assert_eq!(loaded_ir.normalized_modality(), "ir");
    assert_eq!(
        template_modality_for_user(&templates_dir, &key, "iruser", model_sha).as_deref(),
        Some("ir")
    );
    assert_eq!(
        template_modality_for_user(&templates_dir, &key, "missing", model_sha),
        None
    );

    // Default helper still produces "rgb".
    let rgb_tmpl = build_enrolled_template("rgbuser", model_sha, &[emb]).unwrap();
    assert_eq!(rgb_tmpl.normalized_modality(), "rgb");
}

#[test]
fn ir_camera_detection_sysfs_and_auto_probe_composite_and_dual_pid() {
    // 1. RGB-only USB sysfs -> ir_available = false
    let tmp_rgb = tempfile::tempdir().unwrap();
    create_usb_sysfs_node(
        tmp_rgb.path(),
        "video0",
        "usb1/1-1",
        "uvcvideo",
        "046d",
        "085c",
        "HD Pro Webcam C922",
    );
    let cfg_rgb = CameraConfig::default();
    assert!(!has_ir_camera_in_sysfs(tmp_rgb.path(), true));
    assert!(!detect_ir_camera_available_with_sysfs(&cfg_rgb, tmp_rgb.path()));

    // 2. Composite USB webcam (same VID:PID, video0=RGB, video2=IR)
    let tmp_comp = tempfile::tempdir().unwrap();
    create_usb_sysfs_node(
        tmp_comp.path(),
        "video0",
        "usb1/1-2",
        "uvcvideo",
        "04f2",
        "b75c",
        "Integrated Camera",
    );
    create_usb_sysfs_node(
        tmp_comp.path(),
        "video2",
        "usb1/1-3",
        "uvcvideo",
        "04f2",
        "b75c",
        "Integrated IR Camera",
    );
    assert!(has_ir_camera_in_sysfs(tmp_comp.path(), true));
    assert_eq!(
        find_ir_video_device_in_sysfs(tmp_comp.path(), Some("04f2"), Some("b75c"), true),
        Some(PathBuf::from("/dev/video2"))
    );

    #[cfg(feature = "test-camera")]
    {
        let mut auto_cfg = CameraConfig {
            modality: CameraModality::Auto,
            device: Some("/dev/video0".to_string()),
            vendor_id: "04f2".to_string(),
            product_id: "b75c".to_string(),
            has_explicit_usb_pin: true,
            mock_sysfs_dir: Some(tmp_comp.path().to_path_buf()),
            ..Default::default()
        };
        let probed = camera_config_for_auto_ir_probe(&auto_cfg);
        assert_eq!(probed.modality, CameraModality::Ir);
        assert_eq!(probed.device.as_deref(), Some("/dev/video2"));
        assert_eq!(probed.vendor_id, "04f2");
        assert_eq!(probed.product_id, "b75c");

        // 3. Dual-PID laptop (RGB=04f2:b75c, IR=04f2:b75d)
        let tmp_dual = tempfile::tempdir().unwrap();
        create_usb_sysfs_node(
            tmp_dual.path(),
            "video0",
            "usb1/1-2",
            "uvcvideo",
            "04f2",
            "b75c",
            "Integrated Camera",
        );
        create_usb_sysfs_node(
            tmp_dual.path(),
            "video2",
            "usb1/1-3",
            "uvcvideo",
            "04f2",
            "b75d",
            "Integrated IR Camera",
        );
        auto_cfg.mock_sysfs_dir = Some(tmp_dual.path().to_path_buf());
        let probed_dual = camera_config_for_auto_ir_probe(&auto_cfg);
        assert_eq!(probed_dual.device.as_deref(), Some("/dev/video2"));
        assert_eq!(probed_dual.vendor_id, "04f2");
        assert_eq!(probed_dual.product_id, "b75d");
    }

    // 4. Virtual v4l2loopback pretending to be IR must be rejected.
    let tmp_virt = tempfile::tempdir().unwrap();
    let virt_dev = tmp_virt.path().join("devices/virtual/video4linux/video9");
    let v4l_dir = tmp_virt.path().join("class/video4linux/video9");
    fs::create_dir_all(&virt_dev).unwrap();
    fs::create_dir_all(&v4l_dir).unwrap();
    fs::write(virt_dev.join("uevent"), "DRIVER=v4l2loopback\n").unwrap();
    fs::write(v4l_dir.join("name"), "Integrated IR Camera\n").unwrap();
    symlink(&virt_dev, v4l_dir.join("device")).unwrap();
    assert!(!has_ir_camera_in_sysfs(tmp_virt.path(), true));

    // 5. Libcamera IR sensor naming & Auto/Ir vs Rgb ranking
    for s in ["hm1091", "hm1092", "Mono Front Sensor", "Monochrome IR", "ov7251"] {
        assert!(is_ir_or_depth_sensor_name(s), "expected IR match for {s}");
    }
    let cam_out = "\
1: Front RGB Camera (/base/soc@0/i2c-bus@0/ov5693@36)
2: hm1092 Mono Front (/base/soc@0/i2c-bus@1/hm1092@24)
";
    let parsed = parse_cam_list_output(cam_out);
    let cfg_auto = CameraConfig {
        modality: CameraModality::Auto,
        ..Default::default()
    };
    let ranked_auto = filter_and_rank_libcamera_cameras(parsed.clone(), &cfg_auto).unwrap();
    assert_eq!(ranked_auto[0].model, "hm1092 Mono Front");

    let ranked_rgb = filter_and_rank_libcamera_cameras(parsed, &CameraConfig::default()).unwrap();
    assert_eq!(ranked_rgb[0].model, "Front RGB Camera");
}

#[cfg(feature = "test-camera")]
#[test]
fn replay_ir_pipeline_unlock_mismatch_emitter_off_and_flash_skip_e2e() {
    let root = repo_root();
    let models_dir = root.join("benchmarks/assets/models");
    let sample_face = root.join("benchmarks/assets/datasets/celeba_spoof/test/live/9760_526108.png");
    if !sample_face.is_file() || !models_dir.join("scrfd_2.5g_bnkps.onnx").is_file() {
        eprintln!("[SKIP] local ONNX models or celeba_spoof face sample not present");
        return;
    }

    let sel: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("benchmarks/selection.json")).unwrap(),
    )
    .unwrap();
    let det_name = sel["detector"]["model"].as_str().unwrap();
    let det_sha = sel["detector"]["sha256"].as_str().unwrap();
    let rec_name = sel["recognizer"]["model"].as_str().unwrap();
    let rec_sha = sel["recognizer"]["sha256"].as_str().unwrap();
    let fas_m = &sel["pad"]["models"][0];
    let fas_name = fas_m["name"].as_str().unwrap();
    let fas_sha = fas_m["sha256"].as_str().unwrap();

    let mut cfg = FaceConfig::from_toml_str(&format!(
        r#"
[paths]
models_dir = "{models_dir}"
[camera]
modality = "auto"
[recognition]
model_path = "{models_dir}/{rec_name}.onnx"
model_sha256 = "{rec_sha}"
detector_path = "{models_dir}/{det_name}.onnx"
detector_sha256 = "{det_sha}"
cosine_threshold = 0.45
ir_cosine_threshold = 0.40
min_consecutive_frames = 2
require_attention = false
[pad]
threshold = 2.09
ir_threshold = -10.0
"#,
        models_dir = models_dir.display()
    ))
    .unwrap();
    // RGB-only PAD first -> has_ir_pad_models() == false
    cfg.pad.models = vec![PadModelConfig {
        name: format!("{fas_name}.onnx"),
        path: Some(models_dir.join(format!("{fas_name}.onnx"))),
        scale: 2.7,
        weight: 1.0,
        sha256: fas_sha.to_string(),
        input_size: Some([80, 80]),
        channel_order: None,
        norm: None,
        live_index: Some(1),
        intra_threads: None,
        modality: PadModality::Rgb,
    }];
    let rgb_only_engine = InferenceEngine::from_config(&cfg).unwrap();
    assert!(!rgb_only_engine.has_ir_pad_models());

    // Now tag PAD model as `Any` (supports IR & RGB) -> has_ir_pad_models() == true
    cfg.pad.models[0].modality = PadModality::Any;
    let engine = InferenceEngine::from_config(&cfg).unwrap();
    assert!(engine.has_ir_pad_models());
    assert!((engine.pad_threshold_for_modality(FrameModality::IrGray8) - (-10.0)).abs() < 1e-6);

    // Prepare grayscale IR face PNGs from real face image
    let tmp = tempfile::tempdir().unwrap();
    let ir_seq = tmp.path().join("ir_seq");
    fs::create_dir_all(&ir_seq).unwrap();
    let src_img = image::open(&sample_face).unwrap().to_luma8();
    let (w, h) = src_img.dimensions();
    let mut gray_rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in src_img.pixels() {
        gray_rgb.extend_from_slice(&[p[0], p[0], p[0]]);
    }
    let ir_png = image::RgbImage::from_raw(w, h, gray_rgb).unwrap();
    ir_png.save(ir_seq.join("001.png")).unwrap();
    ir_png.save(ir_seq.join("002.png")).unwrap();
    fs::write(
        ir_seq.join("manifest.json"),
        r#"{"frames": ["001.png", "002.png"], "modality": "ir_gray8"}"#,
    )
    .unwrap();

    cfg.camera.test_sequence_dir = Some(ir_seq.clone());
    assert!(face_core::capture::detect_ir_camera_available(&cfg.camera));

    // Enroll from IR replay
    let mut cam = CameraSession::open(&cfg.camera).unwrap();
    assert!(cam.is_ir());
    let diag = capture_enrollment_embeddings_with_diag(&mut cam, &engine, 2, 5000).unwrap();
    cam.close();
    assert!(!diag.ir_emitter_off);
    assert_eq!(diag.modality, FrameModality::IrGray8);
    assert_eq!(diag.embeddings.len(), 2);

    let ir_tmpl = build_enrolled_template_with_modality(
        "ir_tester",
        &cfg.recognition.model_sha256,
        &diag.embeddings,
        diag.modality.as_str(),
    )
    .unwrap();
    assert_eq!(ir_tmpl.normalized_modality(), "ir");

    // Verify IR replay with flash_active = true & NoopFlashCoordinator:
    // MUST skip screen-flash challenge on IR frames and unlock cleanly!
    let mut cam_v = CameraSession::open(&cfg.camera).unwrap();
    let mut noop_flash = NoopFlashCoordinator;
    let mut timing = ScanTiming::default();
    let dec = run_verification_scan_timed(
        &mut cam_v,
        &engine,
        &cfg,
        &ir_tmpl,
        1,
        true,
        Some(&mut noop_flash),
        None,
        Some(false),
        None,
        &mut timing,
    )
    .unwrap();
    cam_v.close();
    assert_eq!(timing.modality, Some(FrameModality::IrGray8));
    assert!(
        matches!(dec, ScanDecision::Unlocked { flash_verified: false, .. }),
        "IR unlock must skip screen-flash and succeed, got {dec:?}"
    );

    // RGB template against IR camera -> ModalityMismatch
    let rgb_tmpl = build_enrolled_template_with_modality(
        "ir_tester",
        &cfg.recognition.model_sha256,
        &diag.embeddings,
        "rgb",
    )
    .unwrap();
    let mut cam_mm = CameraSession::open(&cfg.camera).unwrap();
    let mut timing_mm = ScanTiming::default();
    let dec_mm = run_verification_scan_timed(
        &mut cam_mm,
        &engine,
        &cfg,
        &rgb_tmpl,
        2,
        false,
        None,
        None,
        Some(false),
        None,
        &mut timing_mm,
    )
    .unwrap();
    cam_mm.close();
    assert!(
        matches!(
            dec_mm,
            ScanDecision::ModalityMismatch {
                ref template_modality,
                ref active_modality,
                ..
            } if template_modality == "rgb" && active_modality == "ir"
        ),
        "expected ModalityMismatch(rgb vs ir), got {dec_mm:?}"
    );

    // Pitch-black IR replay -> IrEmitterOff
    let black_seq = tmp.path().join("black_ir_seq");
    fs::create_dir_all(&black_seq).unwrap();
    let black_img = image::RgbImage::from_raw(64, 64, vec![0u8; 64 * 64 * 3]).unwrap();
    for i in 1..=3 {
        black_img.save(black_seq.join(format!("00{i}.png"))).unwrap();
    }
    fs::write(
        black_seq.join("manifest.json"),
        r#"{"frames": ["001.png", "002.png", "003.png"], "modality": "ir_gray16"}"#,
    )
    .unwrap();
    let mut black_cfg = cfg.clone();
    black_cfg.camera.test_sequence_dir = Some(black_seq);
    let mut cam_blk = CameraSession::open(&black_cfg.camera).unwrap();
    let mut timing_blk = ScanTiming::default();
    let dec_blk = run_verification_scan_timed(
        &mut cam_blk,
        &engine,
        &black_cfg,
        &ir_tmpl,
        3,
        false,
        None,
        None,
        Some(false),
        None,
        &mut timing_blk,
    )
    .unwrap();
    cam_blk.close();
    assert_eq!(timing_blk.modality, Some(FrameModality::IrGray16));
    assert!(
        matches!(dec_blk, ScanDecision::IrEmitterOff { .. }),
        "expected IrEmitterOff for pitch-black IR replay, got {dec_blk:?}"
    );
}

#[cfg(feature = "test-camera")]
#[test]
fn ir_production_selection_and_onnx_model_routing() {
    use face_core::inference::InferenceEngine;

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let models_dir = repo_root.join("models");
    let sel_path = repo_root.join("benchmarks/selection.json");
    let render_py = repo_root.join("packaging/config/render_config.py");
    let ir_onnx = models_dir.join("convnext_tiny_ir_liveness.onnx");
    if !ir_onnx.is_file() || !models_dir.join("dinov2_small_liveness.onnx").is_file() {
        eprintln!("skipping ir_production_selection_and_onnx_model_routing: models absent");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let out_cfg = tmp.path().join("config.toml");
    let status = std::process::Command::new("python3")
        .args([
            render_py.to_str().unwrap(),
            "--selection",
            sel_path.to_str().unwrap(),
            "--models-dir",
            models_dir.to_str().unwrap(),
            "--output",
            out_cfg.to_str().unwrap(),
        ])
        .status()
        .expect("run render_config.py");
    assert!(status.success(), "render_config.py failed");

    let cfg = FaceConfig::load(&out_cfg).expect("load rendered production config");
    assert_eq!(cfg.camera.modality, CameraModality::Auto);
    assert!((cfg.pad.threshold - 2.09).abs() < 1e-4);
    assert!((cfg.pad.effective_threshold(FrameModality::IrGray8) - 0.33779).abs() < 1e-4);
    assert!((cfg.recognition.effective_cosine_threshold(FrameModality::IrGray8) - 0.45).abs() < 1e-4);

    let engine = InferenceEngine::from_config(&cfg).expect("load all 8 SHA-256-verified ONNX models");
    assert!(engine.has_ir_pad_models());
    assert_eq!(engine.pad_model_count_for_modality(FrameModality::Rgb), 4);
    assert_eq!(engine.pad_model_count_for_modality(FrameModality::IrGray8), 1);
    assert_eq!(engine.pad_model_count_for_modality(FrameModality::IrGray16), 1);

    let sample_face = repo_root.join("benchmarks/assets/datasets/celeba_spoof/test/live/9760_526108.png");
    if !sample_face.is_file() {
        return;
    }
    let rgb_img = image::open(&sample_face).unwrap().to_rgb8();
    let (w, h) = rgb_img.dimensions();
    let inf_rgb = engine
        .infer_frame_with_attention_and_modality(rgb_img.as_raw(), w, h, FrameModality::Rgb, false)
        .unwrap()
        .expect("face detected in RGB");
    assert_eq!(inf_rgb.pad_model_probs.len(), 4);
    assert!(
        inf_rgb.pad_score >= cfg.pad.threshold,
        "expected RGB live score >= {}, got {}",
        cfg.pad.threshold,
        inf_rgb.pad_score
    );

    let luma = image::open(&sample_face).unwrap().to_luma8();
    let mut ir_rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in luma.pixels() {
        ir_rgb.extend_from_slice(&[p[0], p[0], p[0]]);
    }
    let inf_ir = engine
        .infer_frame_with_attention_and_modality(&ir_rgb, w, h, FrameModality::IrGray8, false)
        .unwrap()
        .expect("face detected in monochrome IR");
    assert_eq!(inf_ir.pad_model_probs.len(), 1);
    assert_eq!(inf_ir.pad_model_probs[0].0, "convnext_tiny_ir_liveness.onnx");
    assert!(
        inf_ir.pad_score.is_finite() && inf_ir.pad_score >= cfg.pad.effective_threshold(FrameModality::IrGray8),
        "expected IR live score >= {}, got {}",
        cfg.pad.effective_threshold(FrameModality::IrGray8),
        inf_ir.pad_score
    );
}

#[test]
fn yuyv_mjpeg_ir_camera_modality_y16_hot_pixel_and_strobe_tracker() {
    // 1. Hardware IR nodes exposing YUYV/MJPEG (common on ThinkPad/Dell/HP/Lenovo UVC IR)
    //    must be classified as IrGray8 when opened in IR mode, while RGB cards stay Rgb.
    assert_eq!(
        resolve_v4l2_frame_modality(V4L2_PIX_FMT_YUYV, CameraModality::Ir, "Integrated IR Camera"),
        FrameModality::IrGray8
    );
    assert_eq!(
        resolve_v4l2_frame_modality(V4L2_PIX_FMT_MJPEG, CameraModality::Ir, "USB2.0 HD IR UVC WebCam"),
        FrameModality::IrGray8
    );
    assert_eq!(
        resolve_v4l2_frame_modality(V4L2_PIX_FMT_YUYV, CameraModality::Ir, "Integrated Webcam"),
        FrameModality::Rgb
    );
    assert_eq!(
        resolve_v4l2_frame_modality(V4L2_PIX_FMT_YUYV, CameraModality::Rgb, "Integrated IR Camera"),
        FrameModality::Rgb
    );
    assert_eq!(
        resolve_v4l2_frame_modality(V4L2_PIX_FMT_GREY, CameraModality::Auto, "Camera"),
        FrameModality::IrGray8
    );
    assert_eq!(
        resolve_v4l2_frame_modality(V4L2_PIX_FMT_Y16, CameraModality::Auto, "Camera"),
        FrameModality::IrGray16
    );

    // 2. Dark 10-bit Y16 strobe-off frame with a few hot sensor pixels must NOT be stretched
    //    into bright noise; it must remain dark so emitter-off detection catches it.
    let (w, h) = (32u32, 32u32);
    let mut y16_dark = Vec::with_capacity((w * h * 2) as usize);
    for i in 0..(w * h) {
        let v: u16 = if i < 3 {
            120 // 3 isolated hot pixels
        } else {
            ((i % 18) + 2) as u16 // dark noise floor 2..19 out of 1023
        };
        y16_dark.extend_from_slice(&v.to_le_bytes());
    }
    let decoded = y16_to_rgb24_adaptive(&y16_dark, w, h, w * 2);
    assert!(
        is_ir_frame_emitter_off(&decoded),
        "dark Y16 frame with isolated hot pixels should still be classified emitter-off"
    );

    // 3. IrStrobeTracker skips both pitch-black and dim ambient (<45% of peak) strobe-off frames.
    let make_frame = |luma: u8, jitter: u8| -> Vec<u8> {
        let mut buf = Vec::with_capacity(64 * 64 * 3);
        for i in 0..(64 * 64) {
            let v = luma.saturating_add(if i % 2 == 0 { jitter } else { 0 });
            buf.extend_from_slice(&[v, v, v]);
        }
        buf
    };
    let lit = make_frame(130, 10);
    let black = make_frame(0, 0);
    let dim_ambient = make_frame(24, 8); // NOT pitch-black (mean ~28, std ~4), still strobe-off

    let mut tracker = IrStrobeTracker::new(8);
    assert_eq!(tracker.observe(&lit), IrStrobeAction::Process);
    assert_eq!(tracker.observe(&black), IrStrobeAction::SkipDarkFrame);
    assert_eq!(tracker.observe(&lit), IrStrobeAction::Process);
    assert_eq!(tracker.observe(&dim_ambient), IrStrobeAction::SkipDarkFrame);
    assert_eq!(tracker.observe(&lit), IrStrobeAction::Process);
    assert!(!tracker.emitter_never_lit());

    // 4. Sustained dim shift (12+ frames) re-baselines cleanly instead of deadlocking.
    for _ in 0..11 {
        assert_eq!(tracker.observe(&dim_ambient), IrStrobeAction::SkipDarkFrame);
    }
    assert_eq!(tracker.observe(&dim_ambient), IrStrobeAction::Process);

    // 5. Persistent emitter-off from startup aborts at initial_dark_limit.
    let mut dead_tracker = IrStrobeTracker::new(8);
    for _ in 0..7 {
        assert_eq!(dead_tracker.observe(&black), IrStrobeAction::SkipDarkFrame);
    }
    assert_eq!(dead_tracker.observe(&black), IrStrobeAction::EmitterOffAbort);
    assert!(dead_tracker.emitter_never_lit());

    // 6. V4L2 VIDIOC_S_FMT two-pass negotiation: when driver coerces unsupported GREY -> YUYV
    //    but genuinely supports Y16, negotiation must continue and pick exact Y16 instead of
    //    stopping early on coerced YUYV.
    let ir_priority = [
        V4L2_PIX_FMT_GREY,
        V4L2_PIX_FMT_Y16,
        V4L2_PIX_FMT_Y10,
        V4L2_PIX_FMT_YUYV,
    ];
    let mut tried = Vec::new();
    let res = negotiate_v4l2_priority(&ir_priority, CameraModality::Ir, |req| {
        tried.push(req);
        if req == V4L2_PIX_FMT_Y16 {
            Some((V4L2_PIX_FMT_Y16, "y16"))
        } else {
            // Simulate Linux uvcvideo coercing unsupported GREY to default YUYV with rc=0
            Some((V4L2_PIX_FMT_YUYV, "yuyv"))
        }
    });
    assert_eq!(res, Some((V4L2_PIX_FMT_Y16, "y16")));
    assert_eq!(tried, vec![V4L2_PIX_FMT_GREY, V4L2_PIX_FMT_Y16]);

    // And if a camera only supports YUYV (no GREY/Y16/Y10), it cleanly falls back to YUYV.
    let res_fb = negotiate_v4l2_priority(&ir_priority, CameraModality::Ir, |_| {
        Some((V4L2_PIX_FMT_YUYV, "yuyv"))
    });
    assert_eq!(res_fb, Some((V4L2_PIX_FMT_YUYV, "yuyv")));
}
