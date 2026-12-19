use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use face_core::attention::{
    AttentionRejectReason, check_head_pose, extract_eye_crop_nchw_rgb, parse_eye_open_prob,
};
use face_core::camera_pin::{PinError, device_holders, verify_device_pin, verify_sysfs_pin};
use face_core::capture::{CameraSession, FrameModality};
use face_core::config::{AttentionConfig, FaceConfig, PadModality, PadModelConfig};
use face_core::inference::{
    InferenceEngine, InferenceError, cosine_similarity, silent_face_crop_rgb,
    verify_ort_dylib_sha256,
};
#[cfg(feature = "test-camera")]
use face_core::inference::ScanFrameOutcome;
use face_core::liveness_flash::{
    FaceRois, FlashObservation, FlashPattern, generate_challenge, verify_flash_response,
};
#[cfg(feature = "test-camera")]
use face_core::liveness_flash::FlashChallenge;
#[cfg(feature = "test-camera")]
use face_core::pipeline::{
    FlashCoordinator, ScanDecision, ScanProgress, capture_enrollment_embeddings,
    run_verification_scan,
};
use face_core::store::{
    StoreError, build_enrolled_template, delete_template, list_enrolled_users, load_master_key,
    load_template, save_template,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn load_config_from_selection(models_dir: &Path) -> FaceConfig {
    let root = repo_root();
    let sel_path = root.join("benchmarks/selection.json");
    let sel_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&sel_path).expect("read selection.json"))
            .expect("parse selection.json");

    let det_name = sel_json["detector"]["model"].as_str().unwrap();
    let det_sha = sel_json["detector"]["sha256"].as_str().unwrap();
    let rec_name = sel_json["recognizer"]["model"].as_str().unwrap();
    let rec_sha = sel_json["recognizer"]["sha256"].as_str().unwrap();
    let cos_thresh = sel_json["recognizer"]["cosine_threshold"].as_f64().unwrap() as f32;
    let pad_thresh = sel_json["pad"]["threshold"].as_f64().unwrap() as f32;
    let att_obj = sel_json.get("attention").and_then(|v| v.as_object());
    let att_sha = att_obj
        .and_then(|o| o.get("sha256"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let att_model_name = att_obj
        .and_then(|o| o.get("model"))
        .and_then(|v| v.as_str())
        .unwrap_or("ocec_m");
    let require_attention = !att_sha.is_empty()
        && att_obj
            .and_then(|o| o.get("require_attention_default"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
    let att_section = if !att_sha.is_empty() {
        format!(
            r#"
[attention]
model_path = "{models_dir}/{att_model_name}.onnx"
model_sha256 = "{att_sha}"
"#,
            models_dir = models_dir.display(),
        )
    } else {
        String::new()
    };

    let mut pad_models = Vec::new();
    for m in sel_json["pad"]["models"].as_array().unwrap() {
        let name = m["name"].as_str().unwrap();
        pad_models.push(PadModelConfig {
            name: format!("{name}.onnx"),
            path: Some(models_dir.join(format!("{name}.onnx"))),
            scale: m["scale"].as_f64().unwrap() as f32,
            weight: m["weight"].as_f64().unwrap() as f32,
            sha256: m["sha256"].as_str().unwrap().to_string(),
            input_size: None,
            channel_order: None,
            norm: None,
            live_index: None,
            intra_threads: None,
            modality: PadModality::Rgb,
        });
    }

    let mut cfg = FaceConfig::from_toml_str(&format!(
        r#"
[paths]
socket_dir = "/tmp/faceunlock_test_sock"
templates_dir = "/tmp/faceunlock_test_tmpl"
master_key_path = "/tmp/faceunlock_test_key"
models_dir = "{models_dir}"

[camera]
device = "/dev/video0"
width = 640
height = 480
fps = 30
reject_v4l2loopback = true

[recognition]
model_path = "{models_dir}/{rec_name}.onnx"
model_sha256 = "{rec_sha}"
detector_path = "{models_dir}/{det_name}.onnx"
detector_sha256 = "{det_sha}"
match_strategy = "centroid"
cosine_threshold = {cos_thresh}
min_consecutive_frames = 2
scan_timeout_ms = 5000
no_face_timeout_ms = 2500
require_attention = {require_attention}
{att_section}
[pad]
threshold = {pad_thresh}
"#,
        models_dir = models_dir.display()
    ))
    .expect("parse generated config");
    cfg.pad.models = pad_models;
    cfg
}

#[test]
fn config_parses_render_config_and_template() {
    let root = repo_root();
    let tmp = tempfile::tempdir().unwrap();
    let out_cfg = tmp.path().join("config.toml");

    let status = Command::new("python3")
        .arg(root.join("packaging/config/render_config.py"))
        .arg("--selection")
        .arg(root.join("benchmarks/selection.json"))
        .arg("--models-dir")
        .arg(root.join("benchmarks/assets/models"))
        .arg("--output")
        .arg(&out_cfg)
        .status()
        .expect("run render_config.py");
    assert!(status.success(), "render_config.py failed");

    let cfg = FaceConfig::load(&out_cfg).expect("parse render_config.py output");
    let sel_raw = fs::read_to_string(root.join("benchmarks/selection.json")).unwrap();
    let sel: serde_json::Value = serde_json::from_str(&sel_raw).unwrap();
    let expected_pad_thr = sel["pad"]["threshold"].as_f64().unwrap() as f32;
    let expected_cos_thr = sel["recognizer"]["cosine_threshold"].as_f64().unwrap() as f32;

    assert!((cfg.recognition.cosine_threshold - expected_cos_thr).abs() < 1e-4);
    assert!((cfg.pad.threshold - expected_pad_thr).abs() < 1e-4);
    assert_eq!(cfg.pad.models.len(), 5);

    let resolved: Vec<_> = cfg
        .pad
        .models
        .iter()
        .map(|m| m.resolve(&cfg.paths.models_dir))
        .collect();
    assert_eq!(resolved[0].input_size, [80, 80]);
    assert_eq!(resolved[0].live_index, 1);
    assert_eq!(resolved[1].input_size, [80, 80]);
    assert_eq!(resolved[1].live_index, 1);
    assert_eq!(resolved[2].input_size, [224, 224]);
    assert_eq!(resolved[2].live_index, 0);
    assert_eq!(resolved[3].input_size, [224, 224]);
    assert_eq!(resolved[3].live_index, 0);
    assert_eq!(resolved[4].input_size, [224, 224]);
    assert_eq!(resolved[4].live_index, 0);
    assert_eq!(resolved[4].modality, PadModality::Ir);

    let tmpl_cfg = FaceConfig::load(&root.join("packaging/config/config.toml.template"))
        .expect("parse config.toml.template");
    assert_eq!(tmpl_cfg.camera.width, 640);
    assert!(tmpl_cfg.recognition.require_attention);
    assert_eq!(
        tmpl_cfg.attention.model_sha256,
        "810cf02f9c5a933fde688285aaf4548be0355092bcacbf3ee256ccfd01df6f6e"
    );
    assert!((tmpl_cfg.attention.eye_open_threshold - 0.30).abs() < 1e-6);
    assert!((tmpl_cfg.attention.max_yaw_ratio - 0.30).abs() < 1e-6);
    assert!((tmpl_cfg.attention.min_pitch_ratio - 0.22).abs() < 1e-6);
    assert!((tmpl_cfg.attention.max_pitch_ratio - 0.78).abs() < 1e-6);
    assert!((tmpl_cfg.attention.max_roll_deg - 25.0).abs() < 1e-6);
    assert_eq!(tmpl_cfg.security.attention_intra_threads, 2);
    #[cfg(target_arch = "aarch64")]
    assert_eq!(
        cfg.security.ort_dylib_sha256,
        "49852228a93995158b2a813d4df487d47a1b76b0eaa894507ef49e91b6d7954a"
    );
    #[cfg(not(target_arch = "aarch64"))]
    assert_eq!(
        cfg.security.ort_dylib_sha256,
        "6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f"
    );
}

#[test]
fn attention_config_validation_and_pose_invariants() {
    let root = repo_root();
    let mut cfg = FaceConfig::load(&root.join("packaging/config/config.toml.template"))
        .expect("load template");
    cfg.attention.eye_open_threshold = 1.5;
    assert!(cfg.validate().is_err());

    cfg.attention = AttentionConfig::default();
    cfg.attention.min_pitch_ratio = 0.80;
    cfg.attention.max_pitch_ratio = 0.50;
    assert!(cfg.validate().is_err());

    let att_cfg = AttentionConfig::default();
    let frontal = [
        [100.0, 100.0],
        [160.0, 100.0],
        [130.0, 130.0],
        [110.0, 160.0],
        [150.0, 160.0],
    ];
    let pose = check_head_pose(&frontal, &att_cfg).expect("valid frontal pose");
    assert!(pose.facing_screen);

    let mut averted = frontal;
    averted[2][0] += 25.0;
    assert!(!check_head_pose(&averted, &att_cfg).unwrap().facing_screen);

    let degenerate = [[1.0, 1.0], [2.0, 1.0], [1.5, 2.0], [1.0, 3.0], [2.0, 3.0]];
    assert_eq!(
        check_head_pose(&degenerate, &att_cfg).unwrap_err(),
        AttentionRejectReason::DegenerateLandmarks
    );

    let rgb = vec![128u8; 320 * 240 * 3];
    let crop = extract_eye_crop_nchw_rgb(&rgb, 320, 240, &frontal, 0)
        .unwrap()
        .expect("eye crop");
    assert_eq!(crop.shape(), &[1, 3, 24, 40]);
    assert!((parse_eye_open_prob(&[1, 1], &[0.73]).unwrap() - 0.73).abs() < 1e-6);
}

#[test]
fn ort_sha256_verification_rejects_unverified_models() {
    let root = repo_root();
    let models_dir = root.join("benchmarks/assets/models");
    let base_cfg = load_config_from_selection(&models_dir);

    let mut bad_det = base_cfg.clone();
    bad_det.recognition.detector_sha256 = "0".repeat(64);
    assert!(matches!(
        InferenceEngine::from_config(&bad_det),
        Err(InferenceError::ModelSha256Mismatch { .. })
    ));

    let mut empty_rec = base_cfg.clone();
    empty_rec.recognition.model_sha256.clear();
    assert!(matches!(
        InferenceEngine::from_config(&empty_rec),
        Err(InferenceError::MissingModelSha256 { .. })
    ));

    let mut bad_pad = base_cfg.clone();
    bad_pad.pad.models[0].sha256 = "f".repeat(64);
    assert!(matches!(
        InferenceEngine::from_config(&bad_pad),
        Err(InferenceError::ModelSha256Mismatch { .. })
    ));

    let mut bad_ort = base_cfg.clone();
    bad_ort.security.ort_dylib_sha256 = "a".repeat(64);
    assert!(matches!(
        InferenceEngine::from_config(&bad_ort),
        Err(InferenceError::OrtDylibSha256Mismatch { .. })
    ));

    let mut empty_ort = base_cfg.clone();
    empty_ort.security.ort_dylib_sha256.clear();
    assert!(matches!(
        InferenceEngine::from_config(&empty_ort),
        Err(InferenceError::MissingOrtDylibSha256 { .. })
    ));

    let mut invalid_ort = base_cfg;
    invalid_ort.security.ort_dylib_sha256 = "not-64-hex".to_string();
    assert!(matches!(
        InferenceEngine::from_config(&invalid_ort),
        Err(InferenceError::InvalidOrtDylibSha256 { .. })
    ));

    // Symlink canonicalization check on ORT dylib verification.
    let tmp = tempfile::tempdir().unwrap();
    let real_file = tmp.path().join("real_libonnxruntime.so");
    let link_file = tmp.path().join("link_libonnxruntime.so");
    fs::write(&real_file, b"dummy-ort-so-bytes").unwrap();
    std::os::unix::fs::symlink(&real_file, &link_file).unwrap();
    let expected_real_sha = face_core::sha256_file(&real_file).unwrap();
    let canonical = verify_ort_dylib_sha256(&link_file, &expected_real_sha)
        .expect("symlink target sha256 should verify");
    assert_eq!(canonical, fs::canonicalize(&real_file).unwrap());
    assert!(matches!(
        verify_ort_dylib_sha256(&link_file, &"b".repeat(64)),
        Err(InferenceError::OrtDylibSha256Mismatch { path, .. }) if path == canonical
    ));
}

#[test]
fn bounds_checks_reject_empty_and_truncated_buffers() {
    assert!(matches!(
        silent_face_crop_rgb(&[], 0, 10, [0.0, 0.0, 4.0, 4.0], 2.7, 80, 80),
        Err(InferenceError::InvalidInput(_))
    ));
    assert!(matches!(
        silent_face_crop_rgb(&[], 10, 0, [0.0, 0.0, 4.0, 4.0], 2.7, 80, 80),
        Err(InferenceError::InvalidInput(_))
    ));
    assert!(matches!(
        silent_face_crop_rgb(&[0u8; 10], 10, 10, [0.0, 0.0, 4.0, 4.0], 2.7, 80, 80),
        Err(InferenceError::InvalidInput(_))
    ));
    assert!(matches!(
        silent_face_crop_rgb(&[0u8; 10 * 10 * 3], 10, 10, [0.0, 0.0, 4.0, 4.0], 2.7, 0, 80),
        Err(InferenceError::InvalidInput(_))
    ));

    let root = repo_root();
    let cfg = load_config_from_selection(&root.join("benchmarks/assets/models"));
    let engine = InferenceEngine::from_config(&cfg).expect("init engine");
    assert!(matches!(
        engine.detect_primary(&[], 0, 0),
        Err(InferenceError::InvalidInput(_))
    ));
    assert!(matches!(
        engine.detect_primary(&[0u8; 12], 10, 10),
        Err(InferenceError::InvalidInput(_))
    ));
    assert!(matches!(
        engine.run_pad(&[0u8; 12], 10, 10, [1.0, 1.0, 5.0, 5.0]),
        Err(InferenceError::InvalidInput(_))
    ));
}

#[test]
fn ort_parity_and_latency_against_python_m1() {
    let root = repo_root();
    let models_dir = root.join("benchmarks/assets/models");
    let cfg = load_config_from_selection(&models_dir);
    let engine = InferenceEngine::from_config(&cfg).expect("init InferenceEngine");

    let img_path = root.join(
        "benchmarks/assets/datasets/lfw/lfw_funneled/Abdullah_Gul/Abdullah_Gul_0001.jpg",
    );
    let img = image::open(&img_path).expect("open LFW sample").to_rgb8();
    let (w, h) = img.dimensions();
    let rgb = img.into_raw();

    let inf = engine
        .infer_frame(&rgb, w, h)
        .expect("infer_frame")
        .expect("face detected in Abdullah_Gul_0001");

    // Python reference from benchmarks/common_vision.py + live_pai_harness.py:
    // bbox=[70.749, 64.049, 170.381, 196.942], kps0=[88.659, 111.97], pad=1.86570
    assert!((inf.detection.bbox_xyxy[0] - 70.749).abs() < 1.0);
    assert!((inf.detection.bbox_xyxy[1] - 64.049).abs() < 1.0);
    assert!((inf.detection.bbox_xyxy[2] - 170.381).abs() < 1.0);
    assert!((inf.detection.bbox_xyxy[3] - 196.942).abs() < 1.0);
    assert!((inf.detection.kps5[0][0] - 88.659).abs() < 1.0);
    assert!((inf.detection.kps5[0][1] - 111.970).abs() < 1.0);

    let emb_norm: f32 = inf.embedding.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((emb_norm - 1.0).abs() < 1e-4, "embedding norm={emb_norm}");
    assert!(
        inf.pad_score >= 2.09,
        "Rust pad_score={} below threshold 2.09 (probs={:?})",
        inf.pad_score,
        inf.pad_model_probs
    );

    // Frame-2 fast-confirm must NOT bypass ConvNeXt-Tiny or DINOv2-Small (weight > 0.25).
    let (_fc_score, fc_probs, _) = engine
        .run_pad_with_fast_confirm(&rgb, w, h, inf.detection.bbox_xywh(), Some(5.0))
        .expect("run_pad_with_fast_confirm");
    assert_eq!(
        fc_probs.len(),
        4,
        "heavy replay specialists must not be bypassed on Frame 2: {fc_probs:?}"
    );
    assert!(
        fc_probs.iter().any(|(n, _)| n.contains("convnext_tiny")),
        "expected convnext_tiny in Frame-2 probs: {fc_probs:?}"
    );
    assert!(
        fc_probs.iter().any(|(n, _)| n.contains("dinov2_small")),
        "expected dinov2_small in Frame-2 probs: {fc_probs:?}"
    );

    // IR frame modality with RGB-only PAD models must fail closed.
    assert!(matches!(
        engine.run_pad_for_modality(&rgb, w, h, inf.detection.bbox_xywh(), FrameModality::IrGray8),
        Err(InferenceError::InvalidInput(_))
    ));

    // Compare full 512-d embedding against M1 Python output via benchmarks/.venv/bin/python.
    let py = root.join("benchmarks/.venv/bin/python");
    if py.is_file() {
        let out = Command::new(&py)
            .arg("-c")
            .arg(format!(
                "import json, sys; sys.path.insert(0, '{}'); import cv2; from live_pai_harness import load_pipeline_runners; from common_vision import align_face_112, preprocess_face_112, l2_normalize; p=load_pipeline_runners(); b=cv2.imread('{}'); d=p['detector'].detect_primary(b); a=align_face_112(b, d[1]); bl=preprocess_face_112(a,'RGB','arcface'); e=l2_normalize(p['recognizer'].run(bl))[0]; print(json.dumps([float(x) for x in e]))",
                root.join("benchmarks").display(),
                img_path.display()
            ))
            .output()
            .expect("run python parity check");
        assert!(out.status.success(), "python parity script failed");
        let py_emb: Vec<f32> = serde_json::from_slice(&out.stdout).expect("parse python emb");
        let parity_cos = cosine_similarity(&inf.embedding, &py_emb);
        eprintln!("[ORT PARITY] 512-d embedding cosine vs M1 Python = {parity_cos:.6}");
        assert!(
            parity_cos > 0.999,
            "ORT parity cosine {parity_cos} <= 0.999"
        );
    }

    // Measure warmed 640x480 per-frame inference latency (20 iterations).
    let mut frame_640 = vec![128u8; 640 * 480 * 3];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let si = (y * w as usize + x) * 3;
            let di = ((y + 100) * 640 + (x + 190)) * 3;
            frame_640[di..di + 3].copy_from_slice(&rgb[si..si + 3]);
        }
    }
    let mut totals = Vec::with_capacity(20);
    let mut dets = Vec::with_capacity(20);
    let mut recs = Vec::with_capacity(20);
    let mut pads = Vec::with_capacity(20);
    for _ in 0..20 {
        let res = engine
            .infer_frame(&frame_640, 640, 480)
            .expect("640x480 infer")
            .expect("face detected");
        totals.push(res.total_ms);
        dets.push(res.det_ms);
        recs.push(res.rec_ms);
        pads.push(res.pad_ms);
    }
    totals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    dets.sort_by(|a, b| a.partial_cmp(b).unwrap());
    recs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    pads.sort_by(|a, b| a.partial_cmp(b).unwrap());
    eprintln!(
        "[RUST LATENCY 640x480] total p50={:.2}ms p95={:.2}ms | det p50={:.2}ms | rec p50={:.2}ms | pad p50={:.2}ms",
        totals[10], totals[19], dets[10], recs[10], pads[10]
    );
}

#[test]
fn pad_convnext_dinov2_rust_matches_python_reference() {
    let root = repo_root();
    let img_path = root.join("benchmarks/assets/datasets/celeba_spoof/test/live/9760_526108.png");
    if !img_path.is_file() {
        eprintln!("[SKIP] {} not present", img_path.display());
        return;
    }
    let cfg = load_config_from_selection(&root.join("benchmarks/assets/models"));
    let engine = InferenceEngine::from_config(&cfg).expect("init InferenceEngine");
    let img = image::open(&img_path).expect("open celeba sample").to_rgb8();
    let (w, h) = img.dimensions();
    let rgb = img.into_raw();
    let inf = engine.infer_frame(&rgb, w, h).expect("infer").expect("face");
    eprintln!(
        "[RUST PARITY] pad_score={:+.6} pad_ms={:.2}ms probs={:?}",
        inf.pad_score, inf.pad_ms, inf.pad_model_probs
    );
    assert!(
        (inf.pad_score - 2.863615).abs() < 0.10,
        "Rust pad_score={} drifted from Python reference +2.863615 (probs={:?})",
        inf.pad_score,
        inf.pad_model_probs
    );
    let (_fc_score, fc_probs, _) = engine
        .run_pad_with_fast_confirm(&rgb, w, h, inf.detection.bbox_xywh(), Some(5.0))
        .expect("run_pad_with_fast_confirm");
    assert_eq!(fc_probs.len(), 4, "Frame-2 must run all 4 PAD models: {fc_probs:?}");
    assert!(fc_probs.iter().any(|(n, _)| n.contains("convnext_tiny")));
    assert!(fc_probs.iter().any(|(n, _)| n.contains("dinov2_small")));
}

#[test]
fn live_dev_video0_pin_capture_infer_and_led_off() {
    let dev = Path::new("/dev/video0");
    if !dev.exists() {
        eprintln!("skipping live /dev/video0 test (device absent)");
        return;
    }

    let pre_holders = device_holders(dev);
    assert!(
        pre_holders.is_empty(),
        "/dev/video0 is held by another process: {pre_holders:?}"
    );

    let mut cur = fs::canonicalize("/sys/class/video4linux/video0/device")
        .expect("resolve /sys/class/video4linux/video0/device");
    let mut host_vid = String::new();
    let mut host_pid = String::new();
    for _ in 0..8 {
        if cur.join("idVendor").is_file() && cur.join("idProduct").is_file() {
            host_vid = fs::read_to_string(cur.join("idVendor")).unwrap().trim().to_ascii_lowercase();
            host_pid = fs::read_to_string(cur.join("idProduct")).unwrap().trim().to_ascii_lowercase();
            break;
        }
        if !cur.pop() {
            break;
        }
    }
    let pin = verify_device_pin(dev, &host_vid, &host_pid, None, true, None)
        .expect("verify /dev/video0 physical USB pin");
    assert_eq!(pin.driver, "uvcvideo");
    assert_eq!(pin.vendor_id, host_vid);
    assert_eq!(pin.product_id, host_pid);

    let root = repo_root();
    let mut cfg = load_config_from_selection(&root.join("benchmarks/assets/models"));
    cfg.camera.vendor_id = host_vid;
    cfg.camera.product_id = host_pid;
    let engine = InferenceEngine::from_config(&cfg).expect("init InferenceEngine");

    let t_open = Instant::now();
    let mut cam = CameraSession::open(&cfg.camera).expect("open live /dev/video0");
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;

    let t_f1 = Instant::now();
    let f1 = cam.next_fresh_frame(4000).expect("capture cold f1");
    let f1_ms = t_f1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(f1.width, 640);
    assert_eq!(f1.height, 480);
    assert_eq!(f1.rgb.len(), 640 * 480 * 3);
    assert!(f1.timestamp_mono_ns > 0);

    let t_f2 = Instant::now();
    let f2 = cam.next_frame(2000).expect("capture f2");
    let f2_ms = t_f2.elapsed().as_secs_f64() * 1000.0;
    assert!(f2.timestamp_mono_ns >= f1.timestamp_mono_ns);

    let inf_res = engine
        .infer_frame(&f2.rgb, f2.width, f2.height)
        .expect("infer live frame");
    if let Some(ref inf) = inf_res {
        let (_fc_score, fc_probs, fc_ms) = engine
            .run_pad_with_fast_confirm(&f2.rgb, f2.width, f2.height, inf.detection.bbox_xywh(), Some(5.0))
            .expect("run_pad_with_fast_confirm");
        assert_eq!(fc_probs.len(), 4, "Frame-2 must run all 4 PAD models: {fc_probs:?}");
        eprintln!(
            "[LIVE /dev/video0] open={open_ms:.1}ms f1={f1_ms:.1}ms f2={f2_ms:.1}ms face_detected=true pad_score={:+.3} pad_ms={:.1}ms fc_ms={:.1}ms probs={:?}",
            inf.pad_score, inf.pad_ms, fc_ms, inf.pad_model_probs
        );
    } else {
        eprintln!(
            "[LIVE /dev/video0] open={open_ms:.1}ms f1={f1_ms:.1}ms f2={f2_ms:.1}ms face_detected=false"
        );
    }

    cam.close();
    let post_holders = device_holders(dev);
    assert!(
        post_holders.is_empty(),
        "/dev/video0 still held after close(): {post_holders:?}"
    );
}

#[test]
fn mock_sysfs_and_v4l2loopback_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path();

    // 1. v4l2loopback node
    let loop_dev = sysfs.join("class/video4linux/video9/device");
    fs::create_dir_all(&loop_dev).unwrap();
    fs::write(loop_dev.join("uevent"), "DRIVER=v4l2loopback\n").unwrap();
    let res_loop = verify_sysfs_pin("video9", "32ac", "001c", None, true, sysfs);
    assert!(matches!(res_loop, Err(PinError::V4l2LoopbackRejected { .. })));

    // 2. Wrong USB vendor/product
    let usb_wrong = sysfs.join("devices/usb3/3-1");
    let v4l_wrong = sysfs.join("class/video4linux/video2");
    fs::create_dir_all(usb_wrong.join("3-1:1.0")).unwrap();
    fs::create_dir_all(&v4l_wrong).unwrap();
    fs::write(usb_wrong.join("idVendor"), "046d\n").unwrap();
    fs::write(usb_wrong.join("idProduct"), "0825\n").unwrap();
    fs::write(usb_wrong.join("3-1:1.0/uevent"), "DRIVER=uvcvideo\n").unwrap();
    std::os::unix::fs::symlink(usb_wrong.join("3-1:1.0"), v4l_wrong.join("device")).unwrap();

    let res_wrong = verify_sysfs_pin("video2", "32ac", "001c", None, true, sysfs);
    assert!(matches!(res_wrong, Err(PinError::UsbMismatch { .. })));

    // 3. Valid USB 32ac:001c but wrong serial
    let usb_ok = sysfs.join("devices/usb3/3-6");
    let v4l_ok = sysfs.join("class/video4linux/video0");
    fs::create_dir_all(usb_ok.join("3-6:1.0")).unwrap();
    fs::create_dir_all(&v4l_ok).unwrap();
    fs::write(usb_ok.join("idVendor"), "32ac\n").unwrap();
    fs::write(usb_ok.join("idProduct"), "001c\n").unwrap();
    fs::write(usb_ok.join("serial"), "TEST-CAM-SERIAL-001\n").unwrap();
    fs::write(usb_ok.join("3-6:1.0/uevent"), "DRIVER=uvcvideo\n").unwrap();
    std::os::unix::fs::symlink(usb_ok.join("3-6:1.0"), v4l_ok.join("device")).unwrap();

    let res_bad_ser = verify_sysfs_pin("video0", "32ac", "001c", Some("OTHER_SERIAL"), true, sysfs);
    assert!(matches!(res_bad_ser, Err(PinError::SerialMismatch { .. })));

    // 4. Valid USB + serial + uvcvideo
    let ok = verify_sysfs_pin(
        "video0",
        "32ac",
        "001c",
        Some("TEST-CAM-SERIAL-001"),
        true,
        sysfs,
    )
    .expect("valid sysfs pin");
    assert_eq!(ok.driver, "uvcvideo");
    assert_eq!(ok.serial.as_deref(), Some("TEST-CAM-SERIAL-001"));
}

#[test]
fn aead_template_store_roundtrip_and_k5_outlier_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let key_path = tmp.path().join("master.key");
    let templates_dir = tmp.path().join("templates");

    // Insecure permissions must be rejected.
    fs::write(&key_path, [0x42u8; 32]).unwrap();
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        load_master_key(&key_path),
        Err(StoreError::InsecureMasterKeyPermissions { .. })
    ));

    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o400)).unwrap();
    let key = load_master_key(&key_path).expect("load 0400 master key");

    // K=5 frames: 4 consistent embeddings + 1 orthogonal outlier.
    let mut e_good = [0.0f32; 512];
    e_good[0] = 1.0;
    let mut e_good2 = [0.0f32; 512];
    e_good2[0] = 0.98;
    e_good2[1] = 0.19;
    let mut e_outlier = [0.0f32; 512];
    e_outlier[10] = 1.0;

    let model_sha = "4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43";
    let payload = build_enrolled_template(
        "testuser",
        model_sha,
        &[e_good, e_good2, e_good, e_outlier, e_good2],
    )
    .expect("build_enrolled_template");
    assert_eq!(payload.embeddings.len(), 4, "outlier should be rejected");
    let cnorm: f32 = payload.centroid.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((cnorm - 1.0).abs() < 1e-5);

    let tmpl_path = save_template(&templates_dir, &key, &payload).expect("save_template");
    let mode = fs::metadata(&tmpl_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let loaded =
        load_template(&templates_dir, &key, "testuser", model_sha).expect("load_template");
    assert_eq!(loaded.username, "testuser");
    assert_eq!(loaded.embeddings.len(), 4);

    // Model SHA-256 mismatch must be rejected cleanly.
    assert!(matches!(
        load_template(&templates_dir, &key, "testuser", "deadbeef"),
        Err(StoreError::DecryptionOrModelMismatch(_))
    ));

    // Tampered ciphertext must be rejected cleanly.
    let mut raw = fs::read(&tmpl_path).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 0xff;
    fs::write(&tmpl_path, raw).unwrap();
    assert!(matches!(
        load_template(&templates_dir, &key, "testuser", model_sha),
        Err(StoreError::DecryptionOrModelMismatch(_))
    ));

    assert_eq!(
        list_enrolled_users(&templates_dir).unwrap(),
        vec!["testuser".to_string()]
    );
    delete_template(&templates_dir, "testuser").unwrap();
    assert!(list_enrolled_users(&templates_dir).unwrap().is_empty());
}

#[test]
fn screen_flash_correlation_and_3d_shading() {
    let root = repo_root();
    let cfg = load_config_from_selection(&root.join("benchmarks/assets/models"));
    let challenge = generate_challenge(42, &cfg.flash);

    let baseline = vec![FlashObservation {
        timestamp_mono_ns: 1_000_000_000,
        rois: FaceRois {
            left_cheek_mean: 0.40,
            right_cheek_mean: 0.40,
            nose_left_mean: 0.42,
            nose_right_mean: 0.42,
        },
    }];

    let t_ack = vec![2_000_000_000u64, 2_200_000_000u64];
    let make_obs = |step_idx: usize, pat: FlashPattern, uniform: bool, inverted: bool| {
        let ts = t_ack[step_idx] + 50_000_000; // inside [t_ack + 20ms, t_ack + 150ms]
        if uniform {
            return FlashObservation {
                timestamp_mono_ns: ts,
                rois: FaceRois {
                    left_cheek_mean: 0.55,
                    right_cheek_mean: 0.55,
                    nose_left_mean: 0.57,
                    nose_right_mean: 0.57,
                },
            };
        }
        let eff_pat = if inverted {
            match pat {
                FlashPattern::LeftBright => FlashPattern::RightBright,
                FlashPattern::RightBright => FlashPattern::LeftBright,
            }
        } else {
            pat
        };
        match eff_pat {
            FlashPattern::LeftBright => FlashObservation {
                timestamp_mono_ns: ts,
                rois: FaceRois {
                    left_cheek_mean: 0.52,
                    right_cheek_mean: 0.36,
                    nose_left_mean: 0.50,
                    nose_right_mean: 0.37,
                },
            },
            FlashPattern::RightBright => FlashObservation {
                timestamp_mono_ns: ts,
                rois: FaceRois {
                    left_cheek_mean: 0.36,
                    right_cheek_mean: 0.52,
                    nose_left_mean: 0.37,
                    nose_right_mean: 0.50,
                },
            },
        }
    };

    // 1. Valid 3D correlated response
    let good_obs = vec![
        make_obs(0, challenge.steps[0].pattern, false, false),
        make_obs(1, challenge.steps[1].pattern, false, false),
    ];
    let ok = verify_flash_response(&challenge, &baseline, &good_obs, &t_ack, &cfg.flash);
    assert!(ok.verified, "expected flash verify pass, got {:?}", ok.reason);
    assert!(ok.correlation >= cfg.flash.min_correlation);
    assert!(ok.shading_asymmetry >= cfg.flash.min_shading_asymmetry);

    // 2. Uniform flat specular glare
    let uniform_obs = vec![
        make_obs(0, challenge.steps[0].pattern, true, false),
        make_obs(1, challenge.steps[1].pattern, true, false),
    ];
    let bad_uniform = verify_flash_response(&challenge, &baseline, &uniform_obs, &t_ack, &cfg.flash);
    assert!(!bad_uniform.verified);

    // 3. Uncorrelated / wrong-direction replay
    let inv_obs = vec![
        make_obs(0, challenge.steps[0].pattern, false, true),
        make_obs(1, challenge.steps[1].pattern, false, true),
    ];
    let bad_inv = verify_flash_response(&challenge, &baseline, &inv_obs, &t_ack, &cfg.flash);
    assert!(!bad_inv.verified);

    // 4. Out-of-window timestamps
    let stale_obs = vec![
        FlashObservation {
            timestamp_mono_ns: t_ack[0] + 5_000_000, // before settle_ms (20ms)
            ..good_obs[0]
        },
        good_obs[1],
    ];
    let bad_win = verify_flash_response(&challenge, &baseline, &stale_obs, &t_ack, &cfg.flash);
    assert!(!bad_win.verified);
}

#[cfg(feature = "test-camera")]
#[test]
fn full_pipeline_replay_and_loopback_rejection_e2e() {
    let root = repo_root();
    let models_dir = root.join("benchmarks/assets/models");
    let mut cfg = load_config_from_selection(&models_dir);
    let engine = InferenceEngine::from_config(&cfg).expect("init engine");

    let enroll_imgs = [
        "Abdullah_Gul_0001.jpg",
        "Abdullah_Gul_0002.jpg",
        "Abdullah_Gul_0003.jpg",
        "Abdullah_Gul_0004.jpg",
        "Abdullah_Gul_0005.jpg",
    ];
    let lfw_dir = root.join("benchmarks/assets/datasets/lfw/lfw_funneled/Abdullah_Gul");
    let mut enroll_embs = Vec::new();
    for fname in enroll_imgs {
        let p = lfw_dir.join(fname);
        let im = image::open(&p).unwrap().to_rgb8();
        let (w, h) = im.dimensions();
        let inf = engine.infer_frame(&im.into_raw(), w, h).unwrap().unwrap();
        enroll_embs.push(inf.embedding);
    }
    let tmpl = build_enrolled_template("abdullah", &cfg.recognition.model_sha256, &enroll_embs)
        .expect("build template");

    // 1. Replay v4l2loopback rejection
    let tmp_loop = tempfile::tempdir().unwrap();
    fs::copy(lfw_dir.join("Abdullah_Gul_0006.jpg"), tmp_loop.path().join("001.jpg")).unwrap();
    fs::write(tmp_loop.path().join("manifest.json"), r#"{"is_v4l2loopback": true}"#).unwrap();
    cfg.camera.test_sequence_dir = Some(tmp_loop.path().to_path_buf());
    assert!(matches!(
        CameraSession::open(&cfg.camera),
        Err(face_core::capture::CaptureError::Pin(PinError::V4l2LoopbackRejected { .. }))
    ));

    // 2. Replay genuine face with passive PAD + centroid match (flash off) -> Unlocked
    let tmp_ok = tempfile::tempdir().unwrap();
    fs::copy(lfw_dir.join("Abdullah_Gul_0007.jpg"), tmp_ok.path().join("001.jpg")).unwrap();
    fs::copy(lfw_dir.join("Abdullah_Gul_0008.jpg"), tmp_ok.path().join("002.jpg")).unwrap();
    cfg.camera.test_sequence_dir = Some(tmp_ok.path().to_path_buf());
    let mut cam = CameraSession::open(&cfg.camera).unwrap();
    let dec = run_verification_scan(
        &mut cam, &engine, &cfg, &tmpl, 1, false, None, None, None, None,
    )
    .unwrap();
    cam.close();
    assert!(
        matches!(dec, ScanDecision::Unlocked { similarity, pad_score, flash_verified: false, .. } if similarity >= 0.45 && pad_score >= 2.09),
        "expected Unlocked, got {dec:?}"
    );

    // 3. Replay imposter face -> NoMatch
    let tmp_imp = tempfile::tempdir().unwrap();
    let imp_src = root.join("benchmarks/assets/datasets/lfw/lfw_funneled/Adrien_Brody/Adrien_Brody_0001.jpg");
    fs::copy(&imp_src, tmp_imp.path().join("001.jpg")).unwrap();
    fs::copy(&imp_src, tmp_imp.path().join("002.jpg")).unwrap();
    cfg.camera.test_sequence_dir = Some(tmp_imp.path().to_path_buf());
    let mut cam_imp = CameraSession::open(&cfg.camera).unwrap();
    let dec_imp = run_verification_scan(
        &mut cam_imp,
        &engine,
        &cfg,
        &tmpl,
        2,
        false,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    cam_imp.close();
    assert!(
        matches!(dec_imp, ScanDecision::NoMatch { .. }),
        "expected NoMatch for imposter, got {dec_imp:?}"
    );

    // 4. Replay genuine face with active flash coordinator -> Unlocked (flash_verified: true)
    let tmp_flash = tempfile::tempdir().unwrap();
    let base_img = image::open(lfw_dir.join("Abdullah_Gul_0007.jpg")).unwrap().to_rgb8();
    let (bw, bh) = base_img.dimensions();
    let base_raw = base_img.into_raw();
    let base_inf = engine.infer_frame(&base_raw, bw, bh).unwrap().unwrap();
    let nose_x = base_inf.detection.kps5[2][0] as usize;

    let modulate_side = |bright_left: bool| -> image::RgbImage {
        let mut buf = base_raw.clone();
        for y in 0..bh as usize {
            for x in 0..bw as usize {
                let idx = (y * bw as usize + x) * 3;
                let is_left = x < nose_x;
                let delta: i16 = if is_left == bright_left { 35 } else { -15 };
                for c in 0..3 {
                    buf[idx + c] = (buf[idx + c] as i16 + delta).clamp(0, 255) as u8;
                }
            }
        }
        image::RgbImage::from_raw(bw, bh, buf).unwrap()
    };

    let base_rgb_img = image::RgbImage::from_raw(bw, bh, base_raw.clone()).unwrap();
    base_rgb_img.save(tmp_flash.path().join("001.png")).unwrap();
    base_rgb_img.save(tmp_flash.path().join("002.png")).unwrap();
    let left_src = tmp_flash.path().join("_left.png");
    let right_src = tmp_flash.path().join("_right.png");
    modulate_side(true).save(&left_src).unwrap();
    modulate_side(false).save(&right_src).unwrap();
    // Placeholder files so ReplayCamera::open finds 4 ordered frames; MockCoord updates 003/004 on start_challenge.
    base_rgb_img.save(tmp_flash.path().join("003.png")).unwrap();
    base_rgb_img.save(tmp_flash.path().join("004.png")).unwrap();
    fs::write(
        tmp_flash.path().join("manifest.json"),
        r#"{"frames": ["001.png", "002.png", "003.png", "004.png"], "frame_interval_ms": 80}"#,
    )
    .unwrap();

    struct MockCoord {
        dir: PathBuf,
        left_src: PathBuf,
        right_src: PathBuf,
        t_start_ns: u64,
        step_ms: u64,
        sent: [bool; 2],
    }
    impl FlashCoordinator for MockCoord {
        fn start_challenge(&mut self, challenge: &FlashChallenge) -> Result<(), String> {
            assert_eq!(challenge.steps.len(), 2);
            self.step_ms = challenge.steps[0].duration_ms;
            for (i, step) in challenge.steps.iter().enumerate() {
                let src = match step.pattern {
                    FlashPattern::LeftBright => &self.left_src,
                    FlashPattern::RightBright => &self.right_src,
                };
                let dst = self.dir.join(format!("00{}.png", i + 3));
                fs::copy(src, dst).map_err(|e| e.to_string())?;
            }
            self.t_start_ns = face_core::monotonic_ns();
            Ok(())
        }
        fn poll_acks(&mut self) -> Result<Vec<(usize, u64)>, String> {
            let mut out = Vec::new();
            let now = face_core::monotonic_ns();
            if !self.sent[0] {
                self.sent[0] = true;
                out.push((0, self.t_start_ns));
            }
            // Frame 003 is captured at ~80ms, frame 004 at ~160ms; ack step 1 once >= 80ms.
            if !self.sent[1] && now >= self.t_start_ns + 80_000_000 {
                self.sent[1] = true;
                out.push((1, now));
            }
            Ok(out)
        }
    }

    cfg.camera.test_sequence_dir = Some(tmp_flash.path().to_path_buf());
    let mut cam_flash = CameraSession::open(&cfg.camera).unwrap();
    let mut coord = MockCoord {
        dir: tmp_flash.path().to_path_buf(),
        left_src,
        right_src,
        t_start_ns: 0,
        step_ms: cfg.flash.step_ms,
        sent: [false, false],
    };
    let dec_flash = run_verification_scan(
        &mut cam_flash,
        &engine,
        &cfg,
        &tmpl,
        99,
        true,
        Some(&mut coord),
        None,
        None,
        None,
    )
    .unwrap();
    cam_flash.close();
    assert!(
        matches!(
            dec_flash,
            ScanDecision::Unlocked {
                similarity,
                pad_score,
                flash_verified: true,
                ..
            } if similarity >= 0.45 && pad_score >= 2.09
        ),
        "expected Unlocked with flash_verified=true, got {dec_flash:?}"
    );

    // 5. Enrollment PAD threshold enforcement (rejects frames below config.pad.threshold)
    let tmp_enroll = tempfile::tempdir().unwrap();
    fs::copy(lfw_dir.join("Abdullah_Gul_0007.jpg"), tmp_enroll.path().join("001.jpg")).unwrap();
    fs::copy(lfw_dir.join("Abdullah_Gul_0008.jpg"), tmp_enroll.path().join("002.jpg")).unwrap();
    cfg.camera.test_sequence_dir = Some(tmp_enroll.path().to_path_buf());

    let mut strict_cfg = cfg.clone();
    strict_cfg.pad.threshold = 100.0;
    let strict_engine = InferenceEngine::from_config(&strict_cfg).unwrap();
    let mut cam_strict = CameraSession::open(&strict_cfg.camera).unwrap();
    let embs_rejected = capture_enrollment_embeddings(&mut cam_strict, &strict_engine, 2, 2000).unwrap();
    cam_strict.close();
    assert!(
        embs_rejected.is_empty(),
        "expected 0 enrollment embeddings when pad_score < threshold, got {}",
        embs_rejected.len()
    );

    let mut cam_enroll_ok = CameraSession::open(&cfg.camera).unwrap();
    let embs_accepted = capture_enrollment_embeddings(&mut cam_enroll_ok, &engine, 2, 2000).unwrap();
    cam_enroll_ok.close();
    assert_eq!(embs_accepted.len(), 2);

    // 6. Attention gate: closed-eye timeout -> AttentionFailed, blink keep-scanning, and require_attention=false bypass
    if engine.has_attention_model() {
        let mut impossible_eye_cfg = cfg.clone();
        impossible_eye_cfg.recognition.require_attention = true;
        impossible_eye_cfg.attention.eye_open_threshold = 1.0;
        let strict_att_engine = InferenceEngine::from_config(&impossible_eye_cfg).unwrap();

        let tmp_att = tempfile::tempdir().unwrap();
        fs::copy(lfw_dir.join("Abdullah_Gul_0007.jpg"), tmp_att.path().join("001.jpg")).unwrap();
        fs::copy(lfw_dir.join("Abdullah_Gul_0008.jpg"), tmp_att.path().join("002.jpg")).unwrap();
        impossible_eye_cfg.camera.test_sequence_dir = Some(tmp_att.path().to_path_buf());

        // With require_attention=true and impossible eye threshold -> AttentionFailed (and EyesClosed progress)
        let mut cam_att_fail = CameraSession::open(&impossible_eye_cfg.camera).unwrap();
        let mut seen_progress = Vec::new();
        let mut cb = |p: ScanProgress| seen_progress.push(p);
        let dec_att_fail = run_verification_scan(
            &mut cam_att_fail,
            &strict_att_engine,
            &impossible_eye_cfg,
            &tmpl,
            101,
            false,
            None,
            None,
            Some(true),
            Some(&mut cb),
        )
        .unwrap();
        cam_att_fail.close();
        assert!(
            matches!(dec_att_fail, ScanDecision::AttentionFailed { ref reason, frames: 2 } if reason == "eyes_closed"),
            "expected AttentionFailed(eyes_closed), got {dec_att_fail:?}"
        );
        assert!(seen_progress.contains(&ScanProgress::EyesClosed));

        // Verify infer_frame_for_scan skips heavy PAD models when attention rejects,
        // while still running the full 4-model PAD ensemble when attention passes.
        let sample_img = image::open(lfw_dir.join("Abdullah_Gul_0007.jpg")).unwrap().to_rgb8();
        let (sw, sh) = sample_img.dimensions();
        let sample_raw = sample_img.into_raw();
        let att_rej_inf = strict_att_engine
            .infer_frame_for_scan(&sample_raw, sw, sh, true, None)
            .unwrap()
            .expect("face detected");
        assert!(
            att_rej_inf.attention.as_ref().is_some_and(|a| !a.passed),
            "expected attention failure under impossible threshold"
        );
        assert_eq!(
            att_rej_inf.pad_model_probs.len(),
            2,
            "expected heavy PAD models to be skipped when attention fails, got {:?}",
            att_rej_inf.pad_model_probs
        );

        let att_ok_inf = engine
            .infer_frame_for_scan(&sample_raw, sw, sh, true, None)
            .unwrap()
            .expect("face detected");
        assert_eq!(
            att_ok_inf.pad_model_probs.len(),
            4,
            "expected full 4-model PAD ensemble when attention passes, got {:?}",
            att_ok_inf.pad_model_probs
        );

        // Verify consecutive attention-rejected frame with continuous bbox skips ArcFace + PAD,
        // while a jumped bbox (IoU < 0.25) re-evaluates ArcFace + fast PAD.
        let fast_skip = strict_att_engine
            .infer_frame_for_scan_fast(
                &sample_raw,
                sw,
                sh,
                true,
                None,
                Some(att_rej_inf.detection.bbox_xyxy),
            )
            .unwrap();
        assert!(
            matches!(fast_skip, ScanFrameOutcome::AttentionRejectedFast { .. }),
            "expected AttentionRejectedFast for continuous bbox, got {fast_skip:?}"
        );
        let jumped_eval = strict_att_engine
            .infer_frame_for_scan_fast(
                &sample_raw,
                sw,
                sh,
                true,
                None,
                Some([0.0, 0.0, 20.0, 20.0]),
            )
            .unwrap();
        assert!(
            matches!(jumped_eval, ScanFrameOutcome::Evaluated(_)),
            "expected full Evaluated when bbox jumps (IoU < 0.25), got {jumped_eval:?}"
        );

        // With require_attention=false override -> bypasses attention gate and unlocks
        let mut cam_att_bypass = CameraSession::open(&impossible_eye_cfg.camera).unwrap();
        let dec_att_bypass = run_verification_scan(
            &mut cam_att_bypass,
            &strict_att_engine,
            &impossible_eye_cfg,
            &tmpl,
            102,
            false,
            None,
            None,
            Some(false),
            None,
        )
        .unwrap();
        cam_att_bypass.close();
        assert!(
            matches!(dec_att_bypass, ScanDecision::Unlocked { .. }),
            "expected Unlocked when require_attention=false bypasses gate, got {dec_att_bypass:?}"
        );
    }
}
