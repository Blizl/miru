#![cfg(feature = "test-camera")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn current_username() -> String {
    if let Ok(u) = std::env::var("USER")
        && !u.trim().is_empty()
    {
        return u;
    }
    let out = Command::new("id").arg("-un").output().expect("id -un");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct DaemonGuard {
    child: Child,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_mirud(config_path: &Path, sock_dir: &Path) -> DaemonGuard {
    let bin = env!("CARGO_BIN_EXE_mirud");
    let guard = DaemonGuard {
        child: Command::new(bin)
            .arg("--config")
            .arg(config_path)
            .env("MIRU_TPM_MODE", "disabled")
            .env("RUST_LOG", "info,ort=warn")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mirud"),
    };

    let auth_sock = sock_dir.join("auth.sock");
    let ctl_sock = sock_dir.join("ctl.sock");
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if auth_sock.exists()
            && ctl_sock.exists()
            && UnixStream::connect(&auth_sock).is_ok()
        {
            return guard;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("mirud did not bind sockets in time at {}", sock_dir.display());
}

fn send_rpc(sock: &Path, req: &Value) -> Value {
    let mut stream = UnixStream::connect(sock).expect("connect daemon socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let line = format!("{req}\n");
    stream.write_all(line.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream);
    let mut resp = String::new();
    let n = reader.read_line(&mut resp).unwrap();
    assert!(n > 0, "empty response from daemon");
    serde_json::from_str(resp.trim()).expect("valid JSON response")
}

fn miru_cli_bin() -> Option<PathBuf> {
    let mirud_path = Path::new(env!("CARGO_BIN_EXE_mirud"));
    if let Some(cand) = mirud_path.parent().map(|p| p.join("miru"))
        && cand.is_file()
    {
        return Some(cand);
    }
    let debug_cand = repo_root().join("target/debug/miru");
    if debug_cand.is_file() {
        return Some(debug_cand);
    }
    None
}

fn write_test_config(
    work_dir: &Path,
    models_dir: &Path,
    seq_dir: &Path,
    modality: &str,
    include_ir_pad: bool,
) -> (PathBuf, PathBuf, PathBuf) {
    let root = repo_root();
    let sel: Value = serde_json::from_str(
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

    let sock_dir = work_dir.join("run");
    let templates_dir = work_dir.join("var/templates");
    let master_key_path = work_dir.join("etc/master.key");
    fs::create_dir_all(&sock_dir).unwrap();
    fs::create_dir_all(&templates_dir).unwrap();
    fs::create_dir_all(master_key_path.parent().unwrap()).unwrap();
    fs::write(&master_key_path, [0x33u8; 32]).unwrap();
    fs::set_permissions(&master_key_path, fs::Permissions::from_mode(0o600)).unwrap();

    let pad_modality = if include_ir_pad { "any" } else { "rgb" };
    let cfg_path = work_dir.join("etc/config.toml");
    let cfg_toml = format!(
        r#"
[paths]
socket_dir = "{sock_dir}"
templates_dir = "{templates_dir}"
master_key_path = "{master_key}"
models_dir = "{models_dir}"

[camera]
modality = "{modality}"
width = 640
height = 480
fps = 30
reject_v4l2loopback = true
test_sequence_dir = "{seq_dir}"

[prewarm]
enabled = true
ttl_ms = 4500

[recognition]
model_path = "{models_dir}/{rec_name}.onnx"
model_sha256 = "{rec_sha}"
detector_path = "{models_dir}/{det_name}.onnx"
detector_sha256 = "{det_sha}"
cosine_threshold = 0.45
ir_cosine_threshold = 0.40
min_consecutive_frames = 2
scan_timeout_ms = 5000
no_face_timeout_ms = 2500
require_attention = false

[pad]
threshold = -10.0
ir_threshold = -10.0
score_space = "logit"

[[pad.models]]
name = "{fas_name}.onnx"
path = "{models_dir}/{fas_name}.onnx"
scale = 2.7
weight = 1.0
sha256 = "{fas_sha}"
input_size = [80, 80]
channel_order = "BGR"
norm = "raw_0_255"
live_index = 1
modality = "{pad_modality}"

[flash]
mode = "off"

[security]
max_failures = 5
lockout_seconds = 300
"#,
        sock_dir = sock_dir.display(),
        templates_dir = templates_dir.display(),
        master_key = master_key_path.display(),
        models_dir = models_dir.display(),
        seq_dir = seq_dir.display(),
    );
    fs::write(&cfg_path, cfg_toml).unwrap();
    (cfg_path, sock_dir, templates_dir)
}

#[test]
fn daemon_and_cli_ir_auto_toggle_mismatch_emitter_fallback_and_rgb_regression_e2e() {
    let root = repo_root();
    let models_dir = root.join("benchmarks/assets/models");
    let sample_face = root.join("benchmarks/assets/datasets/celeba_spoof/test/live/9760_526108.png");
    if !sample_face.is_file() || !models_dir.join("scrfd_2.5g_bnkps.onnx").is_file() {
        eprintln!("[SKIP] local ONNX models or celeba_spoof face sample not present");
        return;
    }

    let user = current_username();
    let tmp = tempfile::tempdir().unwrap();

    // Prepare real RGB and grayscale IR face images
    let rgb_img = image::open(&sample_face).unwrap().to_rgb8();
    let gray_img = image::open(&sample_face).unwrap().to_luma8();
    let (w, h) = gray_img.dimensions();
    let mut gray_rgb_raw = Vec::with_capacity((w * h * 3) as usize);
    for p in gray_img.pixels() {
        gray_rgb_raw.extend_from_slice(&[p[0], p[0], p[0]]);
    }
    let ir_img = image::RgbImage::from_raw(w, h, gray_rgb_raw).unwrap();

    // =========================================================================
    // Scenario A: Auto mode with IR camera available + zero-sudo miru ir toggle
    // =========================================================================
    {
        let work = tmp.path().join("scen_a");
        let seq = work.join("seq");
        fs::create_dir_all(&seq).unwrap();
        ir_img.save(seq.join("ir1.png")).unwrap();
        ir_img.save(seq.join("ir2.png")).unwrap();
        rgb_img.save(seq.join("rgb1.png")).unwrap();
        rgb_img.save(seq.join("rgb2.png")).unwrap();
        fs::write(
            seq.join("manifest.json"),
            r#"{
                "modality": "ir_gray8",
                "frames": ["ir1.png", "ir2.png"],
                "rgb_fallback_frames": ["rgb1.png", "rgb2.png"]
            }"#,
        )
        .unwrap();

        let (cfg_path, sock_dir, templates_dir) =
            write_test_config(&work, &models_dir, &seq, "auto", true);
        let _daemon = spawn_mirud(&cfg_path, &sock_dir);
        let auth_sock = sock_dir.join("auth.sock");
        let ctl_sock = sock_dir.join("ctl.sock");

        // 1. Initial status --json contract check
        let st = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st["ok"], true, "status failed: {st}");
        let p = &st["payload"];
        assert_eq!(p["camera_modality"], "ir");
        assert_eq!(p["configured_modality"], "auto");
        assert_eq!(p["ir_available"], true);
        assert_eq!(p["ir_enabled"], true);
        assert_eq!(p["ir_experimental"], true);
        assert_eq!(p["ir_emitter_off"], false);
        assert!(p["template_modality"].is_null());

        // If `miru` CLI binary is built alongside `mirud`, exercise it directly!
        if let Some(miru_bin) = miru_cli_bin() {
            let out_json = Command::new(&miru_bin)
                .args(["status", "--json", "--socket"])
                .arg(&auth_sock)
                .env("USER", &user)
                .output()
                .expect("run miru status --json");
            assert!(out_json.status.success());
            let cli_st: Value = serde_json::from_slice(&out_json.stdout).unwrap();
            assert_eq!(cli_st["camera_modality"], "ir");
            assert_eq!(cli_st["configured_modality"], "auto");
            assert_eq!(cli_st["ir_available"], true);
            assert_eq!(cli_st["ir_enabled"], true);
            assert_eq!(cli_st["ir_experimental"], true);
            assert_eq!(cli_st["ir_emitter_off"], false);
            assert!(cli_st["template_modality"].is_null());

            let out_human = Command::new(&miru_bin)
                .args(["status", "--socket"])
                .arg(&auth_sock)
                .env("USER", &user)
                .output()
                .expect("run miru status");
            assert!(out_human.status.success());
            let human_s = String::from_utf8_lossy(&out_human.stdout);
            assert!(
                human_s.contains("camera_modality: ir (experimental)"),
                "expected experimental IR label in human status:\n{human_s}"
            );
            assert!(human_s.contains("ir_available: true"));
            assert!(human_s.contains("ir_enabled: true"));
        }

        // 2. Enroll user on IR -> template_modality == "ir"
        let enroll = send_rpc(
            &ctl_sock,
            &serde_json::json!({"verb": "enroll", "payload": {"user": user, "captures": 2}}),
        );
        assert_eq!(enroll["ok"], true, "enroll failed: {enroll}");
        assert_eq!(enroll["payload"]["modality"], "ir");

        let st_after_enroll = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st_after_enroll["payload"]["template_modality"], "ir");

        // 3. Authenticate on IR -> unlocks with modality="ir"
        let auth_ir = send_rpc(
            &auth_sock,
            &serde_json::json!({
                "verb": "authenticate",
                "payload": {"user": user, "service": "omarchy-lock-password", "flash_capable": false}
            }),
        );
        assert_eq!(auth_ir["ok"], true, "IR auth failed: {auth_ir}");
        assert_eq!(auth_ir["payload"]["outcome"], "unlocked");
        assert_eq!(auth_ir["payload"]["modality"], "ir");

        let st_verdict = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st_verdict["payload"]["last_verdict"]["outcome"], "unlocked");
        assert_eq!(st_verdict["payload"]["last_verdict"]["modality"], "ir");

        // 4. Zero-sudo toggle IR OFF (`miru ir off` / `set_ir` on auth.sock)
        if let Some(miru_bin) = miru_cli_bin() {
            let off_out = Command::new(&miru_bin)
                .args(["ir", "off", "--user", &user, "--socket"])
                .arg(&auth_sock)
                .output()
                .expect("run miru ir off");
            assert!(
                off_out.status.success(),
                "miru ir off failed: {}",
                String::from_utf8_lossy(&off_out.stderr)
            );
        } else {
            let off_resp = send_rpc(
                &auth_sock,
                &serde_json::json!({"verb": "set_ir", "payload": {"user": user, "use_ir": false}}),
            );
            assert_eq!(off_resp["ok"], true);
        }

        // Verify persisted pref file permissions (0600)
        let pref_path = templates_dir
            .parent()
            .unwrap()
            .join("prefs")
            .join(format!("{user}.ir"));
        assert!(pref_path.is_file());
        assert_eq!(fs::metadata(&pref_path).unwrap().permissions().mode() & 0o777, 0o600);

        let st_off = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st_off["payload"]["ir_enabled"], false);
        assert_eq!(st_off["payload"]["camera_modality"], "rgb");
        assert_eq!(st_off["payload"]["ir_available"], true);

        // 5. Auth against IR template while IR is OFF (RGB active) -> modality_mismatch!
        let auth_mm = send_rpc(
            &auth_sock,
            &serde_json::json!({
                "verb": "authenticate",
                "payload": {"user": user, "service": "omarchy-lock-password", "flash_capable": false}
            }),
        );
        assert_eq!(auth_mm["ok"], false);
        assert_eq!(auth_mm["payload"]["outcome"], "modality_mismatch");
        assert_eq!(auth_mm["payload"]["modality"], "rgb");

        // 6. Re-enroll on RGB while IR is OFF -> template_modality == "rgb", auth unlocks on RGB
        let enroll_rgb = send_rpc(
            &ctl_sock,
            &serde_json::json!({"verb": "enroll", "payload": {"user": user, "captures": 2}}),
        );
        assert_eq!(enroll_rgb["ok"], true);
        assert_eq!(enroll_rgb["payload"]["modality"], "rgb");

        let auth_rgb = send_rpc(
            &auth_sock,
            &serde_json::json!({
                "verb": "authenticate",
                "payload": {"user": user, "service": "omarchy-lock-password", "flash_capable": false}
            }),
        );
        assert_eq!(auth_rgb["ok"], true, "RGB auth failed: {auth_rgb}");
        assert_eq!(auth_rgb["payload"]["outcome"], "unlocked");
        assert_eq!(auth_rgb["payload"]["modality"], "rgb");

        // 7. Toggle IR back ON (`miru ir on`) -> camera_modality returns to "ir"
        if let Some(miru_bin) = miru_cli_bin() {
            let on_out = Command::new(&miru_bin)
                .args(["ir", "on", "--user", &user, "--socket"])
                .arg(&auth_sock)
                .output()
                .expect("run miru ir on");
            assert!(on_out.status.success());
        } else {
            let on_resp = send_rpc(
                &auth_sock,
                &serde_json::json!({"verb": "set_ir", "payload": {"user": user, "use_ir": true}}),
            );
            assert_eq!(on_resp["ok"], true);
        }
        let st_on = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st_on["payload"]["ir_enabled"], true);
        assert_eq!(st_on["payload"]["camera_modality"], "ir");
    }

    // =========================================================================
    // Scenario B: Auto mode with pitch-black IR emitter-off -> safe RGB fallback
    // =========================================================================
    {
        let work = tmp.path().join("scen_b");
        let seq = work.join("seq");
        fs::create_dir_all(&seq).unwrap();
        let black = image::RgbImage::from_raw(64, 64, vec![0u8; 64 * 64 * 3]).unwrap();
        black.save(seq.join("b1.png")).unwrap();
        black.save(seq.join("b2.png")).unwrap();
        black.save(seq.join("b3.png")).unwrap();
        rgb_img.save(seq.join("rgb1.png")).unwrap();
        rgb_img.save(seq.join("rgb2.png")).unwrap();
        fs::write(
            seq.join("manifest.json"),
            r#"{
                "modality": "ir_gray16",
                "frames": ["b1.png", "b2.png", "b3.png"],
                "rgb_fallback_frames": ["rgb1.png", "rgb2.png"]
            }"#,
        )
        .unwrap();

        let (cfg_path, sock_dir, _) =
            write_test_config(&work, &models_dir, &seq, "auto", true);
        let _daemon = spawn_mirud(&cfg_path, &sock_dir);
        let auth_sock = sock_dir.join("auth.sock");
        let ctl_sock = sock_dir.join("ctl.sock");

        // Enroll in Auto mode: tries IR -> detects emitter off -> falls back to RGB -> enrolls RGB!
        let enroll_fb = send_rpc(
            &ctl_sock,
            &serde_json::json!({"verb": "enroll", "payload": {"user": user, "captures": 2}}),
        );
        assert_eq!(enroll_fb["ok"], true, "auto fallback enroll failed: {enroll_fb}");
        assert_eq!(enroll_fb["payload"]["modality"], "rgb");

        // Verify in Auto mode: tries IR -> emitter off -> falls back to RGB -> unlocks!
        let auth_fb = send_rpc(
            &auth_sock,
            &serde_json::json!({
                "verb": "authenticate",
                "payload": {"user": user, "service": "omarchy-lock-password", "flash_capable": false}
            }),
        );
        assert_eq!(auth_fb["ok"], true, "auto fallback auth failed: {auth_fb}");
        assert_eq!(auth_fb["payload"]["outcome"], "unlocked");
        assert_eq!(auth_fb["payload"]["modality"], "rgb");

        let st_fb = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st_fb["payload"]["ir_emitter_off"], true);
        assert_eq!(st_fb["payload"]["camera_modality"], "rgb");
        assert_eq!(st_fb["payload"]["ir_available"], true);
    }

    // =========================================================================
    // Scenario C: Explicit modality="ir" with emitter off -> ir_emitter_off error
    // =========================================================================
    {
        let work = tmp.path().join("scen_c");
        let seq = work.join("seq");
        fs::create_dir_all(&seq).unwrap();
        let black = image::RgbImage::from_raw(64, 64, vec![0u8; 64 * 64 * 3]).unwrap();
        black.save(seq.join("b1.png")).unwrap();
        black.save(seq.join("b2.png")).unwrap();
        black.save(seq.join("b3.png")).unwrap();
        fs::write(
            seq.join("manifest.json"),
            r#"{"modality": "ir_gray8", "frames": ["b1.png", "b2.png", "b3.png"]}"#,
        )
        .unwrap();

        let (cfg_path, sock_dir, _) =
            write_test_config(&work, &models_dir, &seq, "ir", true);
        let _daemon = spawn_mirud(&cfg_path, &sock_dir);
        let ctl_sock = sock_dir.join("ctl.sock");

        let enroll_err = send_rpc(
            &ctl_sock,
            &serde_json::json!({"verb": "enroll", "payload": {"user": user, "captures": 2}}),
        );
        assert_eq!(enroll_err["ok"], false);
        let err_msg = enroll_err["error"].as_str().unwrap_or("");
        assert!(
            err_msg.contains("ir_emitter_off") && err_msg.contains("linux-enable-ir-emitter"),
            "expected ir_emitter_off hint, got: {err_msg}"
        );
    }

    // =========================================================================
    // Scenario D: RGB-only camera with modality="auto" -> ZERO regression
    // =========================================================================
    {
        let work = tmp.path().join("scen_d");
        let seq = work.join("seq");
        fs::create_dir_all(&seq).unwrap();
        rgb_img.save(seq.join("001.png")).unwrap();
        rgb_img.save(seq.join("002.png")).unwrap();
        fs::write(
            seq.join("manifest.json"),
            r#"{"frames": ["001.png", "002.png"]}"#,
        )
        .unwrap();

        let (cfg_path, sock_dir, _) =
            write_test_config(&work, &models_dir, &seq, "auto", false);
        let _daemon = spawn_mirud(&cfg_path, &sock_dir);
        let auth_sock = sock_dir.join("auth.sock");
        let ctl_sock = sock_dir.join("ctl.sock");

        let st = send_rpc(
            &auth_sock,
            &serde_json::json!({"verb": "status", "payload": {"user": user}}),
        );
        assert_eq!(st["payload"]["ir_available"], false);
        assert_eq!(st["payload"]["camera_modality"], "rgb");
        assert_eq!(st["payload"]["configured_modality"], "auto");

        let enr = send_rpc(
            &ctl_sock,
            &serde_json::json!({"verb": "enroll", "payload": {"user": user, "captures": 2}}),
        );
        assert_eq!(enr["ok"], true);
        assert_eq!(enr["payload"]["modality"], "rgb");

        let ver = send_rpc(
            &auth_sock,
            &serde_json::json!({
                "verb": "authenticate",
                "payload": {"user": user, "service": "omarchy-lock-password", "flash_capable": false}
            }),
        );
        assert_eq!(ver["ok"], true);
        assert_eq!(ver["payload"]["outcome"], "unlocked");
        assert_eq!(ver["payload"]["modality"], "rgb");
    }
}
