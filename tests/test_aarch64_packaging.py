#!/usr/bin/env python3
"""Black-box acceptance tests for Miru Snapdragon aarch64 packaging, config, CI, and Nix flake (R2/R4)."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
from typing import Any


X86_64_ORT_SHA = "6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f"
AARCH64_ORT_SHA = "49852228a93995158b2a813d4df487d47a1b76b0eaa894507ef49e91b6d7954a"
X86_64_WHEEL_SHA = "99e1074c4b2197accd5073052a465361be17b89c093b8ffb6e6bd8f986c52df8"
AARCH64_WHEEL_SHA = "e36c187006e7a7c8b8d6d57f1a209dd63f52430dca6c282b177718ad6b841054"


def run_cmd(
    cmd: list[str],
    cwd: pathlib.Path | None = None,
    env: dict[str, str] | None = None,
    check: bool = True,
    timeout: float = 60.0,
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"Command failed (rc={proc.returncode}): {' '.join(cmd)}\n"
            f"--- stdout ---\n{proc.stdout}\n--- stderr ---\n{proc.stderr}"
        )
    return proc


def make_exe(path: pathlib.Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


def make_sandbox_bin(
    sandbox_dir: pathlib.Path,
    uname_m: str,
    distro: str,
    curl_behavior: str = "fail404",
) -> dict[str, str]:
    """Create an isolated PATH with stubbed uname/curl/distro tools for quick-install/install tests."""
    bin_dir = sandbox_dir / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    log_file = sandbox_dir / "tool_calls.log"
    log_file.write_text("", encoding="utf-8")

    # Symlink essential coreutils/python3/bash/sha256sum so `set -euo pipefail` works cleanly
    for tool in (
        "bash",
        "sh",
        "env",
        "cat",
        "cp",
        "mv",
        "rm",
        "mkdir",
        "mktemp",
        "chmod",
        "chown",
        "dirname",
        "basename",
        "find",
        "sort",
        "tail",
        "head",
        "grep",
        "awk",
        "sed",
        "tr",
        "cut",
        "id",
        "getent",
        "dd",
        "install",
        "ln",
        "readlink",
        "sha256sum",
        "python3",
        "printf",
    ):
        resolved = shutil.which(tool)
        if resolved:
            dst = bin_dir / tool
            if not dst.exists():
                dst.symlink_to(resolved)

    make_exe(
        bin_dir / "uname",
        f"""#!/usr/bin/env bash
if [[ "${{1:-}}" == "-m" ]]; then
  printf '%s\\n' {json.dumps(uname_m)}
  exit 0
fi
exec /usr/bin/uname "$@"
""",
    )

    if curl_behavior == "fail404":
        curl_script = f"""#!/usr/bin/env bash
printf 'curl %s\\n' "$*" >> {json.dumps(str(log_file))}
exit 22
"""
    else:
        curl_script = f"""#!/usr/bin/env bash
printf 'curl %s\\n' "$*" >> {json.dumps(str(log_file))}
exit 0
"""
    make_exe(bin_dir / "curl", curl_script)

    # Ensure sudo executes directly in sandbox (for --stage-dir / dry / fake tools)
    make_exe(
        bin_dir / "sudo",
        """#!/usr/bin/env bash
exec "$@"
""",
    )

    if distro == "arch":
        make_exe(
            bin_dir / "pacman",
            f"""#!/usr/bin/env bash
printf 'pacman %s\\n' "$*" >> {json.dumps(str(log_file))}
exit 0
""",
        )
    elif distro == "deb":
        make_exe(
            bin_dir / "apt-get",
            f"""#!/usr/bin/env bash
printf 'apt-get %s\\n' "$*" >> {json.dumps(str(log_file))}
exit 0
""",
        )
        make_exe(bin_dir / "dpkg", "#!/usr/bin/env bash\nexit 0\n")
        make_exe(bin_dir / "apt-cache", "#!/usr/bin/env bash\nexit 1\n")
    elif distro == "rpm":
        make_exe(
            bin_dir / "dnf",
            f"""#!/usr/bin/env bash
printf 'dnf %s\\n' "$*" >> {json.dumps(str(log_file))}
exit 0
""",
        )
        make_exe(bin_dir / "rpm", "#!/usr/bin/env bash\nexit 0\n")

    os_release = sandbox_dir / "os-release"
    if distro == "nixos":
        os_release.write_text('ID=nixos\nNAME="NixOS"\n', encoding="utf-8")
    elif distro == "arch":
        os_release.write_text('ID=arch\nNAME="Arch Linux"\n', encoding="utf-8")
    elif distro == "deb":
        os_release.write_text('ID=ubuntu\nID_LIKE=debian\nNAME="Ubuntu"\n', encoding="utf-8")
    elif distro == "rpm":
        os_release.write_text('ID=fedora\nNAME="Fedora Linux"\n', encoding="utf-8")

    env = {
        "PATH": str(bin_dir),
        "HOME": str(sandbox_dir / "home"),
        "USER": "tester",
        "MIRU_OS_RELEASE": str(os_release),
        "TMPDIR": str(sandbox_dir / "tmp"),
    }
    (sandbox_dir / "home").mkdir(parents=True, exist_ok=True)
    (sandbox_dir / "tmp").mkdir(parents=True, exist_ok=True)
    return env


def test_selection_json(repo_root: pathlib.Path) -> None:
    print("\n=== [1/8] benchmarks/selection.json Arch-Aware ORT 1.32.0 Pinning ===")
    sel_path = repo_root / "benchmarks" / "selection.json"
    sel = json.loads(sel_path.read_text(encoding="utf-8"))
    ep = sel["execution_provider"]

    assert ep["ort_dylib_sha256"] == X86_64_ORT_SHA, ep
    sha_by_arch = ep["ort_dylib_sha256_by_arch"]
    assert sha_by_arch["x86_64"] == X86_64_ORT_SHA, sha_by_arch
    assert sha_by_arch["aarch64"] == AARCH64_ORT_SHA, sha_by_arch

    wheel_by_arch = ep["ort_wheel_by_arch"]
    assert wheel_by_arch["x86_64"]["sha256"] == X86_64_WHEEL_SHA, wheel_by_arch
    assert "manylinux_2_28_x86_64.whl" in wheel_by_arch["x86_64"]["url"]
    assert wheel_by_arch["aarch64"]["sha256"] == AARCH64_WHEEL_SHA, wheel_by_arch
    assert "manylinux_2_28_aarch64.whl" in wheel_by_arch["aarch64"]["url"]

    # Ensure Rust sources and #[cfg(target_arch = "aarch64")] tests agree on exact 64-char SHAs
    for rel in (
        "crates/face-core/src/config.rs",
        "crates/face-core/tests/e2e_core.rs",
        "crates/face-core/tests/snapdragon_camera.rs",
    ):
        src = (repo_root / rel).read_text(encoding="utf-8")
        assert X86_64_ORT_SHA in src, f"{rel} missing exact x86_64 ORT SHA-256"
        assert AARCH64_ORT_SHA in src, f"{rel} missing exact aarch64 ORT SHA-256"
    print("[PASS] selection.json preserves backward-compatible ORT SHA-256 and pins x86_64 + aarch64")


def test_render_config_py(repo_root: pathlib.Path, work_dir: pathlib.Path) -> None:
    print("\n=== [2/8] render_config.py Syntax, Arch SHA-256 Resolution & Camera Pinning ===")
    render_py = repo_root / "packaging" / "config" / "render_config.py"
    render_nix_py = repo_root / "packaging" / "nix" / "render-nix-config.py"
    sel_path = repo_root / "benchmarks" / "selection.json"
    tmpl_path = repo_root / "packaging" / "config" / "config.toml.template"

    run_cmd([sys.executable, "-m", "py_compile", str(render_py), str(render_nix_py)])

    for arch_arg, exp_sha in (
        ("x86_64", X86_64_ORT_SHA),
        ("aarch64", AARCH64_ORT_SHA),
        ("arm64", AARCH64_ORT_SHA),
    ):
        out_cfg = work_dir / f"miru-{arch_arg}.toml"
        run_cmd([
            sys.executable,
            str(render_py),
            "--selection",
            str(sel_path),
            "--template",
            str(tmpl_path),
            "--arch",
            arch_arg,
            "--models-dir",
            "/var/lib/miru/models",
            "--output",
            str(out_cfg),
        ])
        parsed = tomllib.loads(out_cfg.read_text(encoding="utf-8"))
        assert parsed["security"]["ort_dylib_sha256"] == exp_sha, (arch_arg, parsed["security"])
        assert parsed["camera"]["reject_v4l2loopback"] is True
        assert parsed["camera"].get("modality") == "auto", parsed["camera"]
        assert abs(float(parsed["pad"]["threshold"]) - 2.09) < 1e-4, parsed["pad"]
        assert abs(float(parsed["pad"]["ir_threshold"]) - 0.33779) < 1e-4, parsed["pad"]
        assert len(parsed["pad"]["models"]) == 5, parsed["pad"]
        pad_names = [m["name"] for m in parsed["pad"]["models"]]
        assert "convnext_tiny_liveness.onnx" in pad_names, pad_names
        assert "dinov2_small_liveness.onnx" in pad_names, pad_names
        assert "convnext_tiny_ir_liveness.onnx" in pad_names, pad_names
        ir_models = [m for m in parsed["pad"]["models"] if m.get("modality") == "ir"]
        assert len(ir_models) == 1 and ir_models[0]["name"] == "convnext_tiny_ir_liveness.onnx", ir_models
        assert "dinov2_liveness.onnx" not in pad_names, pad_names
        assert "mobilevitv2_liveness.onnx" not in pad_names, pad_names

    # Verify fallback template is valid TOML
    tomllib.loads(tmpl_path.read_text(encoding="utf-8"))

    # Mock sysfs camera detection checks (USB uvcvideo vs qcom-camss MIPI vs virtual-only)
    sys.path.insert(0, str(render_py.parent))
    import render_config  # type: ignore

    # Test detect_camera_config(sysfs_root=...) with qcom-camss MIPI vs virtual-only vs USB uvcvideo
    if hasattr(render_config, "detect_camera_config"):
        mock_mipi = work_dir / "sysfs_mipi"
        mipi_dev = mock_mipi / "devices" / "platform" / "soc@0" / "acb3000.isp"
        v4l_mipi = mock_mipi / "class" / "video4linux" / "video0"
        mipi_dev.mkdir(parents=True, exist_ok=True)
        v4l_mipi.mkdir(parents=True, exist_ok=True)
        (v4l_mipi / "name").write_text("qcom-camss\n", encoding="utf-8")
        (mipi_dev / "uevent").write_text("DRIVER=qcom-camss\n", encoding="utf-8")
        (v4l_mipi / "device").symlink_to(mipi_dev)

        cam_mipi = "\n".join(render_config.detect_camera_config(sysfs_root=mock_mipi))
        parsed_mipi = tomllib.loads(cam_mipi)["camera"]
        assert parsed_mipi.get("pin_mode") == "platform", parsed_mipi
        assert parsed_mipi.get("driver") == "qcom-camss", parsed_mipi
        assert "vendor_id" not in parsed_mipi, parsed_mipi

        # Apple Silicon FaceTime HD Camera (Issue #5: apple-isp platform node)
        assert "apple-isp" in render_config.PLATFORM_CAMERA_DRIVERS
        mock_apple = work_dir / "sysfs_apple"
        apple_dev = mock_apple / "devices" / "platform" / "soc" / "22a000000.isp"
        v4l_apple = mock_apple / "class" / "video4linux" / "video0"
        apple_dev.mkdir(parents=True, exist_ok=True)
        v4l_apple.mkdir(parents=True, exist_ok=True)
        (v4l_apple / "name").write_text("FaceTime HD Camera\n", encoding="utf-8")
        (apple_dev / "uevent").write_text("DRIVER=apple-isp\n", encoding="utf-8")
        (v4l_apple / "device").symlink_to(apple_dev)

        cam_apple = "\n".join(render_config.detect_camera_config(sysfs_root=mock_apple))
        parsed_apple = tomllib.loads(cam_apple)["camera"]
        assert parsed_apple.get("device") == "/dev/video0", parsed_apple
        assert parsed_apple.get("pin_mode") == "platform", parsed_apple
        assert parsed_apple.get("driver") == "apple-isp", parsed_apple
        assert parsed_apple.get("sysfs_path") == str(apple_dev.resolve()), parsed_apple
        assert "vendor_id" not in parsed_apple, parsed_apple

        # Virtual device at video0 must be rejected (no fake vendor_id, no v4l2loopback)
        mock_virt = work_dir / "sysfs_virt"
        virt_dev = mock_virt / "devices" / "virtual" / "video4linux" / "video0"
        v4l_virt = mock_virt / "class" / "video4linux" / "video0"
        virt_dev.mkdir(parents=True, exist_ok=True)
        v4l_virt.mkdir(parents=True, exist_ok=True)
        (v4l_virt / "name").write_text("Dummy video device (0x0000)\n", encoding="utf-8")
        (virt_dev / "uevent").write_text("DRIVER=v4l2loopback\n", encoding="utf-8")
        (v4l_virt / "device").symlink_to(virt_dev)

        cam_virt = "\n".join(render_config.detect_camera_config(sysfs_root=mock_virt))
        parsed_virt = tomllib.loads(cam_virt)["camera"]
        assert "vendor_id" not in parsed_virt, parsed_virt
        assert "v4l2loopback" not in str(parsed_virt.get("driver", "")), parsed_virt

        # Physical USB uvcvideo prefers non-IR node over IR node
        mock_usb = work_dir / "sysfs_usb"
        usb_ir = mock_usb / "devices" / "usb3" / "3-1" / "3-1:1.0"
        usb_rgb = mock_usb / "devices" / "usb3" / "3-2" / "3-2:1.0"
        v4l_ir = mock_usb / "class" / "video4linux" / "video0"
        v4l_rgb = mock_usb / "class" / "video4linux" / "video1"
        usb_ir.mkdir(parents=True, exist_ok=True)
        usb_rgb.mkdir(parents=True, exist_ok=True)
        v4l_ir.mkdir(parents=True, exist_ok=True)
        v4l_rgb.mkdir(parents=True, exist_ok=True)
        (usb_ir.parent / "idVendor").write_text("046d\n", encoding="utf-8")
        (usb_ir.parent / "idProduct").write_text("0001\n", encoding="utf-8")
        (usb_ir / "uevent").write_text("DRIVER=uvcvideo\n", encoding="utf-8")
        (v4l_ir / "name").write_text("Integrated IR Camera\n", encoding="utf-8")
        (v4l_ir / "device").symlink_to(usb_ir)
        (usb_rgb.parent / "idVendor").write_text("046d\n", encoding="utf-8")
        (usb_rgb.parent / "idProduct").write_text("085c\n", encoding="utf-8")
        (usb_rgb / "uevent").write_text("DRIVER=uvcvideo\n", encoding="utf-8")
        (v4l_rgb / "name").write_text("HD Pro Webcam C922\n", encoding="utf-8")
        (v4l_rgb / "device").symlink_to(usb_rgb)

        cam_usb = "\n".join(render_config.detect_camera_config(sysfs_root=mock_usb))
        parsed_usb = tomllib.loads(cam_usb)["camera"]
        assert parsed_usb.get("device") == "/dev/video1", parsed_usb
        assert parsed_usb.get("vendor_id") == "046d", parsed_usb
        assert parsed_usb.get("product_id") == "085c", parsed_usb

        # Surface Pro 11 regression (Issue #1): "Internal back camera" must never beat "Internal front camera"
        sp11_cam_out = "\n".join([
            "Available cameras:",
            "1: Internal back camera (/base/soc@0/cci@ac15000/i2c-bus@1/camera@10)",
            "2: 'vd55g0' (/base/soc@0/cci@ac15000/i2c-bus@0/camera@60)",
            "3: Internal front camera (/base/soc@0/cci@ac16000/i2c-bus@1/camera@1a)",
        ])
        sp11_cams = render_config.parse_libcamera_list_output(sp11_cam_out)
        assert sp11_cams[0]["id"] == "/base/soc@0/cci@ac16000/i2c-bus@1/camera@1a", sp11_cams
        assert sp11_cams[0]["location"] == "front", sp11_cams
        assert sp11_cams[-1]["id"] == "/base/soc@0/cci@ac15000/i2c-bus@1/camera@10", sp11_cams
        assert sp11_cams[-1]["location"] == "back", sp11_cams

    print("[PASS] render_config.py compiles and renders arch-accurate TOML configs")


def test_shellcheck_and_installers(repo_root: pathlib.Path, work_dir: pathlib.Path) -> None:
    print("\n=== [3/8] Shell Scripts (shellcheck, quick-install.sh, install.sh, uninstall.sh) ===")
    scripts = [
        repo_root / "packaging" / "quick-install.sh",
        repo_root / "packaging" / "install.sh",
        repo_root / "packaging" / "uninstall.sh",
        repo_root / "packaging" / "fetch-models.sh",
        repo_root / "packaging" / "arch" / "build-pkg.sh",
        repo_root / "packaging" / "deb" / "build-deb.sh",
        repo_root / "packaging" / "deb" / "postinst",
        repo_root / "packaging" / "deb" / "prerm",
        repo_root / "packaging" / "deb" / "postrm",
        repo_root / "packaging" / "rpm" / "build-rpm.sh",
    ]
    miru_bin_install = repo_root / "packaging" / "arch" / "miru-bin.install"
    run_cmd(["bash", "-n", *[str(s) for s in scripts], str(miru_bin_install)])
    if shutil.which("shellcheck"):
        run_cmd(["shellcheck", *[str(s) for s in scripts]])
        run_cmd(["shellcheck", "-s", "bash", str(miru_bin_install)])

    quick = repo_root / "packaging" / "quick-install.sh"
    run_cmd(["bash", str(quick), "--help"])

    # 3a. Unsupported architecture must fail
    sb_bad = work_dir / "sb_riscv"
    env_bad = make_sandbox_bin(sb_bad, uname_m="riscv64", distro="deb")
    res_bad = run_cmd(["bash", str(quick)], env=env_bad, check=False)
    assert res_bad.returncode != 0, "Expected riscv64 to fail"

    # 3b. NixOS aarch64 + arm64 normalization emits aarch64-linux + experimental warning
    for arch_val in ("aarch64", "arm64"):
        sb_nix = work_dir / f"sb_nix_{arch_val}"
        env_nix = make_sandbox_bin(sb_nix, uname_m=arch_val, distro="nixos")
        res_nix = run_cmd(["bash", str(quick)], env=env_nix)
        assert 'system = "aarch64-linux";' in res_nix.stdout, res_nix.stdout
        assert "experimental" in (res_nix.stdout + res_nix.stderr).lower(), res_nix.stdout

    # 3c. Arch aarch64 with missing remote prebuilt package exits cleanly with source-build instructions (no 404 crash)
    sb_arch_404 = work_dir / "sb_arch_404"
    env_arch_404 = make_sandbox_bin(sb_arch_404, uname_m="aarch64", distro="arch", curl_behavior="fail404")
    res_arch_404 = run_cmd(
        ["bash", str(quick), "--version", "v0.1.3", "--no-pam", "--skip-models"],
        env=env_arch_404,
        check=False,
    )
    combined_arch = res_arch_404.stdout + "\n" + res_arch_404.stderr
    assert res_arch_404.returncode == 0, f"Expected graceful Arch ARM guidance, got rc={res_arch_404.returncode}:\n{combined_arch}"
    assert "EXPERIMENTAL" in combined_arch or "experimental" in combined_arch.lower(), combined_arch
    assert "makepkg" in combined_arch or "install.sh" in combined_arch, combined_arch

    # 3d. Debian aarch64 local-dist resolution selects arm64 deb and verifies sha256
    local_dist = work_dir / "local_dist_arm64"
    local_dist.mkdir(parents=True, exist_ok=True)
    deb_pkg = local_dist / "miru_0.1.3-1_arm64.deb"
    deb_pkg.write_bytes(b"dummy-arm64-deb-content")
    deb_sha = hashlib.sha256(deb_pkg.read_bytes()).hexdigest()
    (local_dist / "miru_0.1.3-1_arm64.deb.sha256").write_text(
        f"{deb_sha}  miru_0.1.3-1_arm64.deb\n", encoding="utf-8"
    )
    sb_deb = work_dir / "sb_deb_arm64"
    env_deb = make_sandbox_bin(sb_deb, uname_m="aarch64", distro="deb")
    # Quick-install will verify sha256 and call stubbed apt-get; later steps like /usr/bin/miru won't exist in host,
    # so run with --no-pam --skip-models and inspect tool_calls.log + banner.
    res_deb = run_cmd(
        ["bash", str(quick), "--local-dist", str(local_dist), "--no-pam", "--skip-models"],
        env=env_deb,
        check=False,
    )
    deb_out = res_deb.stdout + "\n" + res_deb.stderr
    assert "[miru-install][EXPERIMENTAL]" in deb_out or "experimental" in deb_out.lower(), deb_out
    calls_deb = (sb_deb / "tool_calls.log").read_text(encoding="utf-8")
    assert "miru_0.1.3-1_arm64.deb" in calls_deb, f"Expected arm64 deb install in:\n{calls_deb}\n{deb_out}"

    # 3e. Corrupted sha256 must fail closed
    (local_dist / "miru_0.1.3-1_arm64.deb.sha256").write_text(
        f"{'0'*64}  miru_0.1.3-1_arm64.deb\n", encoding="utf-8"
    )
    res_bad_sha = run_cmd(
        ["bash", str(quick), "--local-dist", str(local_dist), "--no-pam", "--skip-models"],
        env=env_deb,
        check=False,
    )
    assert res_bad_sha.returncode != 0, "Expected SHA-256 mismatch to fail closed"

    # 3f. install.sh & uninstall.sh multi-arch PAM security paths & staged uninstall
    install_sh = (repo_root / "packaging" / "install.sh").read_text(encoding="utf-8")
    uninstall_sh = (repo_root / "packaging" / "uninstall.sh").read_text(encoding="utf-8")
    assert "/usr/lib/aarch64-linux-gnu/security" in install_sh
    assert "/usr/lib/aarch64-linux-gnu/security/pam_miru.so" in uninstall_sh

    stage_root = work_dir / "stage_uninstall"
    arm64_pam = stage_root / "usr" / "lib" / "aarch64-linux-gnu" / "security" / "pam_miru.so"
    arm64_pam.parent.mkdir(parents=True, exist_ok=True)
    arm64_pam.write_bytes(b"elf")
    master_key = stage_root / "etc" / "miru" / "master.key"
    master_key.parent.mkdir(parents=True, exist_ok=True)
    master_key.write_bytes(b"\x11" * 32)
    run_cmd(["bash", str(repo_root / "packaging" / "uninstall.sh"), "--stage-dir", str(stage_root)])
    assert not arm64_pam.exists(), "uninstall.sh must remove /usr/lib/aarch64-linux-gnu/security/pam_miru.so"
    assert master_key.exists(), "uninstall.sh must preserve master.key without --purge"

    # Dry-run install.sh on aarch64 emits experimental notice
    sb_inst = work_dir / "sb_inst_arm64"
    env_inst = make_sandbox_bin(sb_inst, uname_m="aarch64", distro="deb")
    res_inst = run_cmd(
        ["bash", str(repo_root / "packaging" / "install.sh"), "--stage-dir", str(work_dir / "stage_dry"), "--no-build", "--dry-run"],
        env=env_inst,
    )
    assert "experimental" in (res_inst.stdout + res_inst.stderr).lower(), res_inst.stdout
    print("[PASS] shellcheck, quick-install.sh, install.sh, and uninstall.sh multi-arch checks passed")


def test_systemd_and_selinux(repo_root: pathlib.Path) -> None:
    print("\n=== [4/8] systemd mirud.service & SELinux miru.te ===")
    svc_text = (repo_root / "packaging" / "systemd" / "mirud.service").read_text(encoding="utf-8")
    for required in (
        "DeviceAllow=char-video4linux rw",
        "DeviceAllow=char-drm rw",
        "DeviceAllow=char-accel rw",
        "DeviceAllow=char-media rw",
        "DeviceAllow=char-dma_heap rw",
        "DeviceAllow=/dev/udmabuf rw",
        "DeviceAllow=/dev/tpmrm0 rw",
        "ReadOnlyPaths=/etc/miru /sys",
        "ReadWritePaths=/var/lib/miru /run/miru",
    ):
        assert required in svc_text, f"mirud.service missing {required!r}"

    m_af = re.search(r"^RestrictAddressFamilies=(.+)$", svc_text, re.MULTILINE)
    assert m_af is not None, "mirud.service missing RestrictAddressFamilies"
    families = m_af.group(1).split()
    assert "AF_UNIX" in families and "AF_NETLINK" in families, families

    te_text = (repo_root / "packaging" / "selinux" / "miru.te").read_text(encoding="utf-8")
    assert "corecmd_exec_bin(mirud_t)" in te_text, "miru.te must use corecmd_exec_bin(mirud_t)"
    assert not re.search(r"\bbin_t\b", te_text), "miru.te must NOT reference bare bin_t"
    assert "dma_device_t" in te_text
    assert "tpm_device_t" in te_text
    assert "optional_policy(" in te_text
    assert "v4l_device_t" in te_text
    assert "netlink_kobject_uevent_socket" in te_text
    print("[PASS] mirud.service and miru.te pass MIPI/libcamera/SELinux checks")


def test_nix_flake_and_module(repo_root: pathlib.Path, work_dir: pathlib.Path) -> None:
    print("\n=== [5/8] flake.nix, packaging/nix/module.nix & render-nix-config.py ===")
    flake_text = (repo_root / "flake.nix").read_text(encoding="utf-8")
    mod_text = (repo_root / "packaging" / "nix" / "module.nix").read_text(encoding="utf-8")
    nix_render = repo_root / "packaging" / "nix" / "render-nix-config.py"

    for tok in (
        "x86_64-linux",
        "aarch64-linux",
        'version = "0.3.0"',
        AARCH64_WHEEL_SHA,
        "manylinux_2_28_aarch64.whl",
        "{ pkgs, lib, ... }:",
    ):
        assert tok in flake_text, f"flake.nix missing {tok!r}"

    for tok in (
        "AF_NETLINK",
        "char-media rw",
        "char-dma_heap rw",
        "/dev/udmabuf rw",
        "/dev/tpmrm0 rw",
        "migrate-tpm-key",
        "pinMode",
        "libcameraId",
        "backend",
        "driver",
        "modality",
    ):
        assert tok in mod_text, f"module.nix missing {tok!r}"
    assert "experimental" in mod_text.lower(), "module.nix should mark aarch64-linux experimental"

    # Exercise render-nix-config.py with both legacy USB opts and new platform/libcamera opts
    sel_path = repo_root / "benchmarks" / "selection.json"
    for idx, extra_opts in enumerate((
        {"vendorId": "046d", "productId": "085c", "serial": "ABC"},
        {"backend": "auto", "pinMode": "platform", "driver": "qcom-camss", "libcameraId": "/base/soc@0/cci/cam@36"},
    )):
        out_toml = work_dir / f"nix_cfg_{idx}.toml"
        opts = {
            "modelsDir": "/var/lib/miru/models",
            "device": "/dev/video0",
            "vendorId": extra_opts.get("vendorId"),
            "productId": extra_opts.get("productId"),
            "serial": extra_opts.get("serial"),
            "backend": extra_opts.get("backend"),
            "pinMode": extra_opts.get("pinMode"),
            "driver": extra_opts.get("driver"),
            "libcameraId": extra_opts.get("libcameraId"),
            "width": 640,
            "height": 480,
            "fps": 30,
            "rejectV4l2loopback": True,
            "requireAttention": True,
            "flashMode": "off",
            "ortDylibPath": "/nix/store/fake/lib/libonnxruntime.so",
        }
        env = dict(os.environ)
        env["MIRU_NIX_OPTS"] = json.dumps(opts)
        run_cmd(
            [sys.executable, str(nix_render), str(sel_path), AARCH64_ORT_SHA, str(out_toml)],
            env=env,
        )
        parsed = tomllib.loads(out_toml.read_text(encoding="utf-8"))
        assert parsed["security"]["ort_dylib_sha256"] == AARCH64_ORT_SHA
        assert parsed["camera"].get("modality") == "auto", parsed["camera"]
        assert len(parsed["pad"]["models"]) == 5, parsed["pad"]
        assert abs(float(parsed["pad"]["ir_threshold"]) - 0.33779) < 1e-4, parsed["pad"]
        if idx == 1:
            assert parsed["camera"].get("pin_mode") == "platform", parsed["camera"]
            assert parsed["camera"].get("driver") == "qcom-camss", parsed["camera"]
            assert parsed["camera"].get("libcamera_id") == "/base/soc@0/cci/cam@36", parsed["camera"]

    if shutil.which("nix"):
        run_cmd(["nix", "flake", "check", "--all-systems"], cwd=repo_root, timeout=300.0)

    print("[PASS] Nix flake, module.nix, and render-nix-config.py verified")


def test_distro_packaging_defs(repo_root: pathlib.Path) -> None:
    print("\n=== [6/8] Distro Packaging Definitions (Arch, DEB, RPM) ===")
    spec = (repo_root / "packaging" / "rpm" / "miru.spec").read_text(encoding="utf-8")
    assert "Version:        0.3.0" in spec or re.search(r"^Version:\s*0\.3\.0\b", spec, re.MULTILINE), spec
    assert re.search(r"^ExclusiveArch:\s*.*\bx86_64\b.*\baarch64\b", spec, re.MULTILINE), spec
    assert re.search(r"^Requires:\s*tpm2-tss\b", spec, re.MULTILINE), spec
    assert "/dev/tpmrm0" in spec and "migrate-tpm-key" in spec, "miru.spec missing TPM 2.0 installer logic"
    assert "Class-2" not in spec and "4-model ViT-Base" not in spec, "miru.spec contains stale description"
    assert "experimental" in spec.lower()

    deb_ctrl = (repo_root / "packaging" / "deb" / "control").read_text(encoding="utf-8")
    for req_dep in (
        "libtss2-esys-3.0.2-0 | libtss2-esys-3.0.2-0t64",
        "libtss2-tctildr0 | libtss2-tctildr0t64",
        "libtss2-mu0 | libtss2-mu-4.0.1-0t64",
    ):
        assert req_dep in deb_ctrl, f"deb/control missing {req_dep!r}"
    assert "Class-2" not in deb_ctrl and "4-model ViT-Base" not in deb_ctrl, "deb/control contains stale description"

    pkgbuild = (repo_root / "packaging" / "arch" / "PKGBUILD").read_text(encoding="utf-8")
    assert "pkgver=0.3.0" in pkgbuild, pkgbuild
    assert "x86_64" in pkgbuild and "aarch64" in pkgbuild
    assert "'tpm2-tss'" in pkgbuild, pkgbuild
    assert "libcamera-tools" in pkgbuild, "PKGBUILD missing libcamera-tools optdepend"
    assert "Class-2" not in pkgbuild and "4-model ViT-Base" not in pkgbuild, "PKGBUILD contains stale description"
    assert "ort_dylib_sha256_by_arch" in pkgbuild
    unit_txt = (repo_root / "packaging" / "systemd" / "mirud.service").read_text(encoding="utf-8")
    assert "MESA_SHADER_CACHE_DISABLE=true" in unit_txt, "mirud.service missing MESA_SHADER_CACHE_DISABLE=true"
    qi_txt = (repo_root / "packaging" / "quick-install.sh").read_text(encoding="utf-8")
    assert "libcamera libcamera-tools v4l-utils gst-plugin-libcamera" in qi_txt, "quick-install.sh missing libcamera-tools in Arch hint"

    for inst_rel in (
        "packaging/install.sh",
        "packaging/arch/miru-bin.install",
        "packaging/deb/postinst",
    ):
        inst_txt = (repo_root / inst_rel).read_text(encoding="utf-8")
        assert "/dev/tpmrm0" in inst_txt, f"{inst_rel} missing /dev/tpmrm0 check"
        assert "migrate-tpm-key" in inst_txt, f"{inst_rel} missing migrate-tpm-key upgrade hook"

    for script_rel in (
        "packaging/deb/build-deb.sh",
        "packaging/rpm/build-rpm.sh",
        "packaging/arch/build-pkg.sh",
    ):
        txt = (repo_root / script_rel).read_text(encoding="utf-8")
        assert "--arch" in txt, f"{script_rel} missing --arch flag"
        assert "aarch64" in txt, f"{script_rel} missing aarch64 support"

    build_pkg = (repo_root / "packaging" / "arch" / "build-pkg.sh").read_text(encoding="utf-8")
    assert "*.deb" in build_pkg and "*.rpm" in build_pkg, (
        "build-pkg.sh must aggregate *.pkg.tar.zst, *.deb, *.rpm in SHA256SUMS.txt rather than overwriting"
    )
    print("[PASS] Arch, DEB, and RPM packaging definitions verified")


def test_github_workflows(repo_root: pathlib.Path) -> None:
    print("\n=== [7/8] GitHub Actions CI & Release Workflows ===")
    import yaml  # type: ignore

    ci_path = repo_root / ".github" / "workflows" / "ci.yml"
    rel_path = repo_root / ".github" / "workflows" / "release.yml"
    assert ci_path.is_file(), f"Missing {ci_path}"
    assert rel_path.is_file(), f"Missing {rel_path}"

    ci = yaml.safe_load(ci_path.read_text(encoding="utf-8"))
    rel = yaml.safe_load(rel_path.read_text(encoding="utf-8"))
    ci_raw = ci_path.read_text(encoding="utf-8")
    rel_raw = rel_path.read_text(encoding="utf-8")

    assert "jobs" in ci and ci["jobs"], ci
    assert "ubuntu-latest" in ci_raw and "ubuntu-24.04-arm" in ci_raw, "ci.yml must test x86_64 and aarch64"
    assert "experimental" in ci_raw.lower(), "ci.yml must label aarch64 as experimental"
    assert "snapdragon_camera" in ci_raw, "ci.yml should run snapdragon_camera tests"
    assert "render_config.py" in ci_raw, "ci.yml should validate render_config.py"
    assert "shellcheck" in ci_raw, "ci.yml should run shellcheck"

    assert "jobs" in rel and rel["jobs"], rel
    assert "v*" in rel_raw or "workflow_dispatch" in rel_raw
    assert ("--clobber" in rel_raw) or ("softprops/action-gh-release" in rel_raw), (
        "release.yml must upload release artifacts idempotently"
    )
    print("[PASS] .github/workflows/ci.yml and release.yml parsed and verified")


def test_pam_paths_in_rust_sources(repo_root: pathlib.Path) -> None:
    print("\n=== [8/8] Rust Daemon & CLI PAM_MODULE_PATHS aarch64 Coverage ===")
    for rel_src in ("crates/face-daemon/src/main.rs", "crates/face-cli/src/main.rs"):
        txt = (repo_root / rel_src).read_text(encoding="utf-8")
        assert "/usr/lib/aarch64-linux-gnu/security/pam_miru.so" in txt, (
            f"{rel_src} missing aarch64 Debian/Ubuntu PAM path"
        )
        assert "/usr/lib/x86_64-linux-gnu/security/pam_miru.so" in txt, (
            f"{rel_src} lost x86_64 Debian/Ubuntu PAM path"
        )
    print("[PASS] face-daemon and face-cli include aarch64 PAM paths alongside existing paths")


def main() -> int:
    ap = argparse.ArgumentParser(description="Black-box tests for Miru Snapdragon aarch64 packaging/CI/Nix")
    ap.add_argument(
        "--repo-root",
        default=str(pathlib.Path(__file__).resolve().parent.parent),
        help="Path to miru repository root",
    )
    ap.add_argument(
        "--m2-only",
        action="store_true",
        help="Skip M1 Rust source PAM path assertions (useful before M1 completes)",
    )
    args = ap.parse_args()
    repo_root = pathlib.Path(args.repo_root).resolve()

    with tempfile.TemporaryDirectory(prefix="miru_pkg_test_") as td:
        work_dir = pathlib.Path(td)
        test_selection_json(repo_root)
        test_render_config_py(repo_root, work_dir)
        test_shellcheck_and_installers(repo_root, work_dir)
        test_systemd_and_selinux(repo_root)
        test_nix_flake_and_module(repo_root, work_dir)
        test_distro_packaging_defs(repo_root)
        test_github_workflows(repo_root)
        if not args.m2_only:
            test_pam_paths_in_rust_sources(repo_root)

    print("\nALL MIRU AARCH64 PACKAGING, INSTALLER, NIX & CI TESTS PASSED!")
    return 0


if __name__ == "__main__":
    sys.exit(main())
