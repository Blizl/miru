# Miru (見る)

**[Website & Benchmarks](https://blizl.github.io/miru/)** · **[Releases](https://github.com/Blizl/miru/releases/latest)** · **[Model Pack (`models-v3`)](https://github.com/Blizl/miru/releases/tag/models-v3)** · **[Omarchy Bar Plugin](https://github.com/Blizl/omarchy-miru)** · **[Snapdragon `aarch64` Guide](docs/snapdragon-aarch64-testing.md)**

Offline face unlock for Linux — built for standard RGB webcams, with automatic Experimental IR support.

Miru blocks printed photos, screen photos, and phone video replays without blinding screen flashes, seals your encryption key in TPM 2.0, and plugs directly into your existing desktop lock screen via PAM. No custom lock screen required.

| | What You Get |
|---|---|
| **Anti-Spoofing** | **`≤6.64%`** RGB spoof acceptance (`0.00%–6.64%` APCER, **`4.80%`** video replay, `<4%` BPCER, `43.48 ms` CPU) · **`~14 ms`** Experimental IR PAD |
| **Identity Security** | **`1 / 500,000`** empirical FAR across 1.5M pairs (`<= 1/100,000` CP95) · `2.70%` mean FRR |
| **Attention & Keys** | Blink-tolerant eyes-open & head-pose gate (`ocec_m`) · TPM 2.0 sealed master key (`/var/lib/miru/master.key.tpm2`) |
| **Architecture** | Offline Rust root daemon (`mirud`, `miru`, `pam_miru.so`), Qt 6 onboarding (`miru-enroll`), SHA-256-pinned ONNX models |

---

## Quick Start

Installs the right package for your distro, downloads and SHA-256-verifies the 8-model pack, pins your physical camera, enables `mirud.service`, and wires your lock screen's PAM stack (saving a backup to `/etc/miru/backup/`).

```bash
curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash
miru-enroll --user "$USER"
```

### Everyday Commands

```bash
miru status                        # Daemon health, PAM wiring, camera/IR mode, TPM key status
miru verify --user "$USER"         # Run a live test scan
miru attention on|off              # Toggle eyes-open & head-pose gate (no sudo)
miru ir on|off                     # Toggle Experimental IR mode (no sudo)
sudo miru migrate-tpm-key          # Seal a legacy plaintext key into TPM 2.0 (/dev/tpmrm0)
sudo miru unwire-pam               # Restore your original lock-screen PAM config
```

<details>
<summary><strong>NixOS (<code>flake.nix</code>)</strong></summary>

```nix
{
  inputs.miru.url = "github:Blizl/miru";

  outputs = { nixpkgs, miru, ... }: {
    nixosConfigurations.<host> = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";   # or "aarch64-linux" (experimental)
      modules = [
        miru.nixosModules.miru
        {
          services.miru = {
            enable = true;
            enableGui = true;    # installs miru-enroll Qt Quick GUI
            # pamServices = [ "gdm-password" "hyprlock" "swaylock" "sddm" "kde" ];
          };
        }
      ];
    };
  };
}
```

```bash
sudo nixos-rebuild switch --flake .#<host>
sudo /run/current-system/sw/share/miru/fetch-models.sh --dir /var/lib/miru/models
miru-enroll --user "$USER"
```

</details>

<details>
<summary><strong>Build from Source</strong></summary>

Requires Rust (Edition 2024), CMake + C++20 + Qt 6 (`qt6-base`, `qt6-declarative`), `libturbojpeg`, `pam`, `curl`, and Python 3 (`tpm2-tss` optional for TPM 2.0 sealing).

```bash
cargo build --release --workspace
cmake -S onboarding -B onboarding/build -DCMAKE_BUILD_TYPE=Release
cmake --build onboarding/build -j"$(nproc)"

sudo ./packaging/install.sh --no-build --user "$USER"
miru-enroll --user "$USER"
```

Optional `install.sh` flags: `--pam-service <name>` to target a specific `/etc/pam.d/<service>`, and `--with-lock-indicator` for the opt-in QML scan overlay (`/run/miru/ui.sock`).

</details>

<details>
<summary><strong>Uninstall</strong></summary>

```bash
# Arch / CachyOS / Omarchy
sudo pacman -Rns miru-bin

# Debian / Ubuntu / Linux Mint / Pop!_OS
sudo miru unwire-pam && sudo apt remove miru miru-enroll

# Fedora
sudo miru unwire-pam && sudo dnf remove miru miru-enroll

# NixOS: set `services.miru.enable = false;` and run `sudo nixos-rebuild switch`

# Source install (preserves keys/templates unless --purge is passed)
sudo ./packaging/uninstall.sh --user "$USER"
```

</details>

---

## Supported Distros & Lock Screens

All targets below are E2E verified on `x86_64` (including `systemd` sandboxing, real PAM authentication, SELinux Enforcing with 0 AVC denials on Fedora, and NixOS module evaluation). Prebuilt `aarch64` packages are also shipped for experimental Snapdragon laptops and tablets — see the [Snapdragon `aarch64` Testing Guide](docs/snapdragon-aarch64-testing.md).

| Distro | Package & Hardening | Lock Screens Wired Automatically |
|---|---|---|
| **Arch / Omarchy** | `miru-bin` (`.pkg.tar.zst`, `x86_64` + exp. `aarch64`) | `omarchy-lock-password`, `hyprlock`, `swaylock` (+ optional [`omarchy-miru`](https://github.com/Blizl/omarchy-miru) widget) |
| **CachyOS** | `miru-bin` (`.pkg.tar.zst`) | `sddm`, `kde` |
| **Debian 12 / Ubuntu 24.04** | `.deb` (`amd64` + exp. `arm64`) | `gdm-password`, `sddm` |
| **Linux Mint 22** | `.deb` (`amd64`) | `cinnamon-screensaver` |
| **Pop!_OS 24.04** | `.deb` (`amd64`) | `cosmic-greeter` |
| **Fedora 42 / 43** | `.rpm` (`x86_64` + exp. `aarch64`) + SELinux `miru.pp` | `gdm-password`, `sddm`, `kde` via `authselect` |
| **NixOS** | `flake.nix` (`nixosModules.miru`) | Declarative `services.miru.pamServices` |

> Need a different `/etc/pam.d/<service>`? Pass `--pam-service <name>` to `install-miru.sh` or run `sudo miru setup-pam --service <name>`.

---

## How It Works

- **RGB by default, IR automatically when present (`modality = "auto"`):** Standard webcams run our 4-model RGB anti-spoofing ensemble (`0.175` `MiniFASNetV2` + `0.175` `MiniFASNetV1SE` + `0.325` `convnext_tiny_liveness` INT8 + `0.325` `dinov2_small_liveness` INT8 `@ 2.09`, `59.6 MB`, `models-v3`). Devices with monochrome IR cameras automatically switch to pure IR + `convnext_tiny_ir_liveness` (`32.25 MB`, `13.88 ms`) and fall back safely to RGB if the IR emitter is off.
- **Eyes-open attention gate (`ocec_m`):** Checks 5-landmark head pose (`SCRFD-2.5G`) and both eyes open (`ocec_m.onnx`, `1.69 MB`, `~1 ms`) before unlocking. Blinking or closed-eye frames keep scanning without burning lockout strikes.
- **Hardened offline daemon:** `mirud` runs under strict `systemd` sandboxing with zero network access (`AF_UNIX`/`AF_NETLINK` only), pins physical cameras via USB `sysfs` or MIPI/SoC platform paths (rejecting `v4l2loopback`/`vivid`), verifies SHA-256 hashes of all 8 ONNX models + ONNX Runtime, enforces `SO_PEERCRED` socket ACLs and a 5-strike 300 s lockout, and seals the ChaCha20-Poly1305 master key to TPM 2.0 (`/dev/tpmrm0` → `/var/lib/miru/master.key.tpm2`) with clean fallback to `0400` `/etc/miru/master.key`.

```
PAM (pam_miru.so)       ──► /run/miru/auth.sock (SO_PEERCRED: auth, pause, attention, ir)
Lock Screen / Shell     ──► /run/miru/ui.sock   (active seat0 UID: pre-warm + scan indicator)
CLI / Onboarding GUI    ──► /run/miru/ctl.sock  (root-only via pkexec: enroll / delete)
                                    │
                                    ▼
                           mirud (root systemd)
                   ┌────────────────┴────────────────┐
                   ▼                                 ▼
         Pinned Physical Camera            ONNX Runtime (SHA-256 pinned, 8 models)
    (USB V4L2 or MIPI libcamera/V4L2,  SCRFD-2.5G -> [w600k_r50 + ocec_m || RGB or IR PAD]
     modality="auto", no loopback)     TPM 2.0 sealed key (/var/lib/miru/master.key.tpm2)
```

<details>
<summary><strong>Experimental IR Testing Checklist (Surface Pro / IR Laptops)</strong></summary>

```bash
curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash
miru status --json                 # Confirm `ir_available: true`
miru-enroll --user "$USER"         # Enroll in normal room light
miru verify --user "$USER"         # Test normal light, dark room, and phone photo/video
miru ir off && miru ir on          # Verify toggle (no sudo required)
```

If `ir_available` is `false` or `ir_emitter_off` is `true` on an IR laptop, share `miru status --json`, `cam -l`, and `v4l2-ctl --list-devices` — full diagnostics live in [docs/snapdragon-aarch64-testing.md](docs/snapdragon-aarch64-testing.md#6-experimental-ir-camera-testing-checklist-surface-pro-11--ir-laptops).

</details>

---

## Benchmarks

All models are trained strictly on subject-disjoint splits, calibrated on `val_m`, and evaluated with a single locked threshold (**`+2.09`** RGB) across held-out `test_m` and unseen zero-shot datasets. Full methodology and ablations live in [`benchmarks/HISTORY.md`](benchmarks/HISTORY.md) and [`benchmarks/SELECTION.md`](benchmarks/SELECTION.md).

### Anti-Spoofing & Latency (`v0.1.3` → Current)

| Metric | `v0.1.3` (`@ 3.50`) | **Current (`@ 2.09`)** | Target |
|---|---|---|---|
| **CelebA `mask` / `print` / `screen_photo` APCER** | `0.85%` / `6.90%` / `12.03%` | **`0.42%` / `2.16%` / `6.64%`** | `< 7%` |
| **LCC-FASD `eval_spoof` / `screen_replay` APCER** | `5.40%` / `20.41%` | **`0.00%` / `4.80%`** | `< 7%` |
| **CelebA / LCC-FASD Single-Frame BPCER** | `4.42%` / `11.82%` | **`3.72%` / `3.34%`** | `< 10%` |
| **Unseen Zero-Shot APCER** (`CASIA-FASD` / `NUAA`) | `0.00%` / `0.10%` | **`0.84%` max (`0.00%` video) / `0.05%`** | Zero-shot |
| **PAD Size & Framework 13 CPU p50** | `348.9 MB` · `126.33 ms` | **`59.6 MB` · `43.48 ms`** *(desktop `38.76 ms`)* | **3.1× faster** |

### How Miru Compares

| System | Hardware | Spoof Rate (SAR) & FAR | Key Protection & Isolation |
|---|---|---|---|
| **Google Pixel 8** *(Android Class 3)* | 2D RGB + Tensor G3 + Titan M2 | `< 7%` SAR · `<= 1/50,000` FAR | TEE + Titan M2 hardware isolation |
| **Samsung Galaxy (S / Z)** | 2D RGB Face *(Weak)* · Ultrasonic FP *(Strong)* | Face `< 20%` SAR · Ultrasonic `<= 7%` SAR | Knox / TEE (2D face lockscreen-only) |
| **Windows Hello (ESS)** | Dedicated NIR/IR camera | `~0%–<1%` screen replay · `< 1/100,000` FAR | TPM 2.0 + VBS isolated pipeline (Windows-only) |
| **Miru on Linux** | Standard 2D RGB (extensible IR) + TPM 2.0 | **`0.00%–6.64%`** RGB SAR · **`<= 1/100,000`** pooled FAR | TPM 2.0 sealed key (`/dev/tpmrm0` → `/var/lib/miru/master.key.tpm2`), offline Linux PAM *(userspace capture; not TEE-isolated)* |

<details>
<summary><strong>Identity Verification (1.5M Held-Out Impostor Pairs)</strong></summary>

Target: **`FAR <= 2.0e-5` (`1 / 50,000`)** at 95% Clopper-Pearson upper bound (`CP95`), `N = 500,000` impostor pairs per dataset.

| Model & Strategy | LFW FAR (`CP95`) / FRR | AgeDB-30 FAR (`CP95`) / FRR | CFP-FP FAR (`CP95`) / FRR |
|---|---|---|---|
| `w600k_mbf` single-template `@ 0.36` *(baseline)* | `2.40e-5` / — | `4.80e-5` / `57.60%` | — / `36.66%` |
| **`w600k_r50` K=5 centroid `@ 0.45` *(Miru)*** | **`0.00` (`5.99e-6`) / `0.05%`** | **`4.00e-6` (`1.26e-5`) / `4.44%`** | **`2.00e-6` (`9.49e-6`) / `3.61%`** |

Pooled across all 3 datasets: `3 / 1,500,000` empirical false accepts (`1 in 500,000`, pooled CP95 `5.17e-6 <= 1/100,000`, `2.70%` mean FRR).

</details>

<details>
<summary><strong>Live Hardware E2E Verification (Framework 13 & Logitech C922)</strong></summary>

- **Framework Laptop 13 (`32ac:001c`, `1920x1080` MJPG):** `pinned_ok: true`, zero camera contention; `6/6` live (`+3.68`), `16/16` phone video rejected (`-3.81`); lock-screen phone video, phone photo, and printed photo all `spoof_denied` (`-8.95`, `-7.38`, `-4.10`); `7/7` lid-open unlocks (`1.15 s` avg pre-warmed, `831 ms` fastest, `43.48 ms` PAD p50, `608.7 MB` peak RAM).
- **Logitech C922 Pro Stream (`046d:085c`, `1920x1080` MJPG):** `12/12` live (`+5.63`), `14/15` phone OLED replay rejected (`0/14` 2-frame pairs), `24/24` printed photos rejected (`-1.59`, `-3.34`), `34.0 ms` PAD p50.

</details>

<details>
<summary><strong>Research Papers & References</strong></summary>

- **ViT:** Dosovitskiy et al., *"An Image is Worth 16x16 Words"* (ICLR 2021) — [arXiv:2010.11929](https://arxiv.org/abs/2010.11929)
- **DINOv2:** Oquab et al., *"DINOv2: Learning Robust Visual Features without Supervision"* (TMLR 2024) — [arXiv:2304.07193](https://arxiv.org/abs/2304.07193)
- **ArcFace:** Deng et al., *"ArcFace: Additive Angular Margin Loss for Deep Face Recognition"* (CVPR 2019) — [arXiv:1801.07698](https://arxiv.org/abs/1801.07698)
- **SCRFD:** Guo et al., *"Sample and Computation Redistribution for Efficient Face Detection"* (ICLR 2022) — [arXiv:2105.04714](https://arxiv.org/abs/2105.04714)
- Additional surveyed FAS literature is documented in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and [`benchmarks/SELECTION.md`](benchmarks/SELECTION.md).

</details>

---

## Security Posture & License

- **Use for lock-screen unlock:** Miru's capture and inference run in Linux userspace rather than a hardware-isolated TEE/ESS pipeline. Keep password or fingerprint auth for `sudo`, `polkit`, SSH keys, and password managers.
- **Licensing:** All source code in this repository is **MIT licensed** ([`LICENSE`](LICENSE)). Shipping PAD models are MIT / Apache-2.0; full model attributions and licenses live in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
