# Miru (見る)

**[Website & Benchmarks](https://blizl.github.io/miru/)** · **[Releases (`miru-bin`)](https://github.com/Blizl/miru/releases/latest)** · **[Model Pack (`models-v2`)](https://github.com/Blizl/miru/releases/tag/models-v2)** · **[Omarchy Bar Plugin (`omarchy-miru`)](https://github.com/Blizl/omarchy-miru)** · **[Snapdragon `aarch64` Testing (Experimental)](docs/snapdragon-aarch64-testing.md)**

Fast, hardened, fully offline **RGB + Experimental IR face unlock for Linux**, achieving **`≤5.54%` RGB spoof acceptance (`0.00%–5.54%` APCER) and `<5%` false rejections (`3.95%–4.88%` BPCER)** across all 5 held-out benchmark categories, **`<= 1/100,000` pooled FAR** (`1 in 500,000` empirical across 1.5M held-out pairs; `<= 1/50,000` per-dataset CP95), **`~43 ms` RGB CPU PAD** (`59.6 MB` total) / **`~14 ms` Experimental IR CPU PAD** (`32.25 MB`), and **TPM 2.0 master-key sealing** (`/var/lib/miru/master.key.tpm2`), plus automatic IR camera support (`modality = "auto"` default with safe RGB fallback) and **experimental** Snapdragon `aarch64` support.

Works standalone on any Linux desktop via standard PAM (**GNOME / GDM**, **Cinnamon**, **COSMIC**, **KDE Plasma / SDDM**, **Hyprlock**, **Swaylock**, **Omarchy**) with SHA-256-verified multi-distro packages & installer (`.pkg.tar.zst`, `.deb`, `.rpm`, and **NixOS** flake), an optional companion Omarchy bar widget (**`omarchy-miru`**), and an optional lock-screen scan indicator over `/run/miru/ui.sock`.

Built in Rust (`mirud`, `miru`, `pam_miru.so`) with a native Qt 6 / QML guided enrollment app (`miru-enroll`) and reproducible ISO/IEC 30107-3 & 500k-impostor benchmarks.

---

## Highlights

- **`≤5.54%` RGB Anti-Spoofing & `<5%` BPCER (`59.6 MB`, `43.48 ms` Framework 13 CPU p50):** 4-model **MIT / Apache-2.0** logit-fused Presentation Attack Detection (`0.10 MiniFASNetV2 + 0.10 MiniFASNetV1SE + 0.40 convnext_tiny_liveness INT8 + 0.40 dinov2_small_liveness INT8 @ 2.09`) blocking 3D masks, printed photos, screen photos, and phone/tablet video replays on standard RGB webcams—without blinding screen flashes. **3.1× faster** (`126.33 ms -> 43.48 ms` on Framework 13, `38.76 ms` desktop) and **6× smaller** than `v0.1.3`, while cutting video replay spoofing **3.7×** (`20.41% -> 5.54%`) and holding `3.95%` / `4.88%` BPCER (`0.70%–1.55%` APCER on unseen zero-shot CASIA-FASD, `0.05%` on unseen NUAA). Runs all 4 models on both Frame 1 and Frame 2 and auto-selects native `1920x1080` MJPG when supported.
- **Verified Identity Security (`<= 1/100,000` Pooled FAR / `<= 1/50,000` Per-Dataset CP95):** Uses `SCRFD-2.5G` + `ArcFace w600k_r50` with multi-angle L2-normalized centroid matching (`tau = 0.45`) and a 2-frame quorum—achieving `3 / 1,500,000` pooled false accepts (`1 in 500,000`, pooled 95% CP upper `5.17e-6 <= 1/100,000`) across LFW (`0 FA`, `5.99e-6`), AgeDB-30 (`2 FA`, `1.26e-5`), and CFP-FP (`1 FA`, `9.49e-6`) with `2.70%` mean FRR.
- **TPM 2.0 Master-Key Sealing (`/dev/tpmrm0` -> `/var/lib/miru/master.key.tpm2`):** Seals the 32-byte ChaCha20-Poly1305 master key to the host TPM 2.0 via an ECC NIST P-256 Owner SRK (`MIRUTPM1` format) by dynamically loading `libtss2-esys.so.0`, `libtss2-tctildr.so.0`, and `libtss2-mu.so.0` (`dlopen`), with clean fallback to `0400`/`0600` `/etc/miru/master.key` on non-TPM hosts. `miru status` reports `key_storage` (`tpm2:/dev/tpmrm0` or `file`), and `miru migrate-tpm-key` performs verified round-trip unseal before removing legacy plaintext keys.
- **Blink-Tolerant Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose):** Verifies you are looking at the screen with both eyes open (`1.69 MB` `ocec_m.onnx` at `0.82 ms` 2-eye p50 with `allow_spinning = false` + geometric yaw/pitch/roll check from `SCRFD-2.5G` landmarks). Closed-eye or blinking frames keep scanning instead of failing fast or burning lockout strikes, and `require_attention` can be toggled anytime via `miru attention on|off` or `omarchy-miru`.
- **Automatic Experimental IR Camera Support (`modality = "auto"` default, toggleable):** Automatically detects USB V4L2 (`GREY`, 10/12/16-bit `Y16` with adaptive contrast stretch) and `libcamera` monochrome IR sensors, runs a dedicated MIT-licensed IR anti-spoofing model (`convnext_tiny_ir_liveness.onnx`, `32.25 MB`, `13.88 ms` CPU, `0.00%` real 850nm NIR miss rate, `~0%` dark IR screens, `0.42%` mask / `3.45%` print grayscale test), and safely falls back to RGB if no IR sensor is present or the IR emitter is off. Turn IR off/on anytime without `sudo` via `miru ir off` / `miru ir on` or the `omarchy-miru` bar toggle.
- **Hardened Root Architecture & 8-Model Pipeline:** Sandboxed root systemd daemon (`RestrictAddressFamilies=AF_UNIX AF_NETLINK` / zero internet access, `ProtectSystem=strict`, `DevicePolicy=closed`, `DeviceAllow=/dev/tpmrm0 rw`, `ReadOnlyPaths=/etc/miru /sys`, `ReadWritePaths=/var/lib/miru /run/miru`), physical hardware camera pinning (USB `sysfs` VID/PID/serial + MIPI/SoC platform verification, rejecting `v4l2loopback`/`vivid`/virtual cameras), mandatory SHA-256 verification of all 8 ONNX models + ONNX Runtime library, `SO_PEERCRED` socket ACLs, and 5-strike 300 s lockout.
- **Experimental Snapdragon `aarch64` Laptop & Tablet Support:** Supports integrated MIPI/SoC cameras (`qcom-camss` via `libcamera`, native multi-planar V4L2, or PipeWire fallback) as well as USB/UVC webcams on `aarch64` Linux devices (including Microsoft Surface Pro 12). See the **[Snapdragon `aarch64` Experimental Testing Guide](docs/snapdragon-aarch64-testing.md)**.

---

## Benchmarks

All verification scripts and locked parameters live in [`benchmarks/`](benchmarks/) (`benchmarks/SELECTION.md`, `benchmarks/selection.json`, `benchmarks/results/pad_results.json`, `benchmarks/results/identity_results.json`).

### 1. Identity Verification (`N = 500,000` Held-Out Impostor Pairs per Dataset)

Target: **`FAR <= 2.0e-5` (`1 / 50,000`)** at 95% Clopper-Pearson upper bound (`CP95`).

| Model & Strategy | LFW FAR (`CP95`) | LFW FRR | AgeDB-30 FAR (`CP95`) | AgeDB-30 FRR | CFP-FP FAR (`CP95`) | CFP-FP FRR | Passes `1/50k`? |
|---|---|---|---|---|---|---|---|
| `w600k_mbf` single-template `@ 0.36` *(Glance baseline)* | `2.40e-5` | — | `4.80e-5` | `57.60%` | — | `36.66%` | No |
| **`w600k_r50` K=5 L2 centroid `@ 0.45` *(Miru)*** | **`0.00` (`5.99e-6`)** | **`0.05%`** | **`4.00e-6` (`1.26e-5`)** | **`4.44%`** | **`2.00e-6` (`9.49e-6`)** | **`3.61%`** | **Yes (all 3 · `1/500k` pooled)** |

### 2. Anti-Spoofing / Presentation Attack Detection (ISO/IEC 30107-3, `v0.1.3` vs `v0.2.0`)

Trained strictly on disjoint CelebA-Spoof + LCC-FASD train splits (`0` overlapping subjects/filenames), calibrated strictly on `val_m`, and evaluated with a single locked threshold **`+2.09`** across 2 subject-disjoint held-out `test_m` sets (`1,139` CelebA-Spoof + `3,766` LCC-FASD) and 2 unseen zero-shot datasets (`2,408` CASIA-FASD + `3,042` NUAA). Full ablations live in [`benchmarks/HISTORY.md`](benchmarks/HISTORY.md).

| Category | `v0.1.3` (`@ 3.50`) | **`v0.2.0` (`ConvNeXt-Tiny + DINOv2-Small INT8 @ 2.09`)** | Target |
|---|---|---|---|
| **CelebA `mask` APCER** *(in-domain `test_m`)* | `0.85%` | **`0.42%`** | `< 7%` PASS |
| **CelebA `print` APCER** *(in-domain `test_m`)* | `6.90%` | **`0.43%`** | `< 7%` PASS |
| **CelebA `screen_photo` APCER** *(in-domain `test_m`)* | `12.03%` | **`4.56%`** | `< 7%` PASS |
| **LCC-FASD `eval_spoof` APCER** *(in-domain `test_m`)* | `5.40%` | **`0.00%`** | `< 7%` PASS |
| **LCC-FASD `screen_replay` (Video) APCER** *(in-domain `test_m`)* | `20.41%` | **`5.54%`** | `< 7%` PASS |
| **CelebA BPCER (Single-Frame)** | `4.42%` | **`3.95%`** (`AUC 0.9967`) | `< 10%` PASS |
| **LCC-FASD BPCER (Single-Frame)** | `11.82%` | **`4.88%`** (`AUC 0.9900`) | `< 10%` PASS |
| **Unseen CASIA-FASD** *(zero-shot, `N=2,408`)* | `0.00%` AP / `35.87%` BP | **`1.55%` max AP** (`0.70%` video) / `38.92%` BP (`AUC 0.9692`) | Zero-shot |
| **Unseen NUAA** *(zero-shot, `N=3,042`)* | `0.10%` AP / `0.27%` BP | **`0.05%` AP** / `25.78%` BP (`EER 0.21%`, `AUC 0.9998`) | Zero-shot |

### 3. CPU Latency & Model Size (`CPUExecutionProvider`, `allow_spinning = false`, Core Ultra X7 358H)

| PAD Configuration | Total PAD Size | Framework 13 Parallel p50 / p95 | Framework 13 Seq p50 / p95 | Desktop Parallel p50 / p95 |
|---|---:|---:|---:|---:|
| **`v0.1.3` Baseline:** `MiniFASNet + ViT-Base + MobileViTv2` | `348.9 MB` | `126.33 / 127.62 ms` | `144.43 / 149.94 ms` | `90.82 / 99.50 ms` |
| **`v0.2.0` Shipped:** `MiniFASNet + ConvNeXt-Tiny + DINOv2-Small INT8` | **`59.6 MB`** | **`43.48 / 45.56 ms`** | **`63.75 / 65.05 ms`** | **`38.76 / 41.73 ms`** |

### 4. Live Hardware Verification (`benchmarks/results/live_smoke.json` & `benchmarks/HISTORY.md`)

| Hardware / Scenario | Outcome | Key Metrics | Latency |
|---|---|---|---|
| **Framework Laptop 13 (`32ac:001c`)** · Live webcam & lock screen (`1920x1080` MJPG) | **Verified (`pinned_ok: true`, zero contention)** | `6/6` live (`+3.68`), `16/16` phone video rejected (`-3.81`); lock-screen phone video, phone photo & printed photo all `spoof_denied` (`-8.95`, `-7.38`, `-4.10`); `7/7` lid-open & tilted unlocks | **`43.48 ms`** PAD p50 · **`1.15 s`** avg pre-warmed lid open (`831 ms` fastest, `262 ms` AI inf) · `608.7 MB` peak RAM |
| **Logitech C922 Pro Stream (`046d:085c`)** · External USB webcam (`1920x1080` MJPG) | **Verified (`pinned_ok: true`, `uvcvideo`)** | `12/12` live (`+5.63`), `14/15` phone OLED replay rejected (`0/14` 2-frame pairs), `24/24` printed photos rejected (`-1.59`, `-3.34`) | `34.0 ms` PAD p50 |

---

## Android Security Classes & Windows Hello Comparison

| Comparison Target | Modality & Hardware | Spoof Rate (SAR) & FAR | Key Protection & Ecosystem |
|---|---|---|---|
| **Google Pixel 8** *(Android Class 3 Strong)* | 2D RGB front camera + Tensor G3 + Titan M2 | `< 7%` SAR across all PAI species · `<= 1/50,000` FAR · 72h fallback | Android Keystore `CryptoObject` / banking / passkeys via TEE + Titan M2 |
| **Samsung Galaxy (S / Z Series)** | 2D RGB Face *(Class 2 Weak)* · 3D Sonic Ultrasonic Fingerprint *(Class 3 Strong)* | Face: `< 20%` SAR (24h, lockscreen-only) · Ultrasonic: `<= 7%` SAR (72h, Keystore) | Knox / TEE; 2D RGB face excluded from banking & Keystore |
| **Windows Hello (Standard / ESS)** | Dedicated NIR/IR camera (or ESS match-on-chip fingerprint) | `< 0.001%` (`1/100,000`) FAR · `< 10%` FRR · **`~0%–<1%` screen/photo replay** (active NIR hardware PAD) | TPM 2.0 + VBS isolated pipeline (ESS, stronger than Linux userspace); proprietary Windows-only stack |
| **Miru on Linux / Framework** | Standard 2D RGB webcam (extensible IR-ready) + TPM 2.0 (`/dev/tpmrm0`) | **`0.00%–5.54%` (`< 7%`)** RGB spoof rate · **`3.95%–4.88%`** BPCER · **`<= 1/100,000` pooled FAR** (`1/500k` empirical) | TPM 2.0 ECC P-256 SRK sealed master key (`/var/lib/miru/master.key.tpm2`) + open-source offline Linux PAM across 8 distros *(userspace capture; not TEE-isolated)* |

---

## Architecture

```
PAM (pam_miru.so)       ──► /run/miru/auth.sock (0666, SO_PEERCRED: auth, own-user pause/attention)
Lock Screen / Shell     ──► /run/miru/ui.sock   (0666, active seat0 UID: pre-warm + scan indicator)
CLI / Onboarding GUI    ──► /run/miru/ctl.sock  (0600, root-only via pkexec: enroll / delete)
                                    │
                                    ▼
                           mirud (root systemd)
                   ┌────────────────┴────────────────┐
                   ▼                                 ▼
         Pinned Physical Camera            ONNX Runtime (SHA-256 pinned, 8 models)
    (USB V4L2 or MIPI libcamera/V4L2, SCRFD-2.5G -> [w600k_r50 + ocec_m || RGB 4-model or IR PAD]
     modality="auto", no loopback)    TPM 2.0 sealed key (/var/lib/miru/master.key.tpm2) + templates
```

### Two-System Ecosystem

1. **Core Linux Engine (this repo — `miru`):** Works on any Linux distro via standard PAM (`gdm-password`, `authselect`, `cinnamon-screensaver`, `cosmic-greeter`, `sddm`, `kde`, `hyprlock`, `swaylock`, `omarchy-lock-password`). No custom lock screen or desktop plugin required.
2. **Optional Omarchy Bar Plugin (`omarchy-miru`):** Native Omarchy top-bar status widget & panel showing daemon health, enrolled status, last scan verdict, attention-gate toggle (`require_attention`), 1-click **Test Scan**, and 1-click **Enroll / Re-enroll**.

---

## Verified Multi-Distro Support

All 7 newly added distributions passed automated real-environment E2E verification on `x86_64`—including `systemd` service hardening, real PAM stack authentication (`pam_harness` / `authselect`), SELinux Enforcing (`0` AVC denials on Fedora, with `tpm_device_t` access for `/dev/tpmrm0`), and NixOS module evaluation + runtime roundtrip. Prebuilt `miru-bin` (`aarch64` `.pkg.tar.zst` for Omarchy / Arch ARM), `.deb` (`arm64`), `.rpm` (`aarch64`), and NixOS (`aarch64-linux`) targets are also shipped for **experimental** Snapdragon `aarch64` laptops and tablets (see [`docs/snapdragon-aarch64-testing.md`](docs/snapdragon-aarch64-testing.md)).

| Distribution | Package / Integration | Security & PAM Stack | Verified Lock Screen / Greeter Targets |
|---|---|---|---|
| **Arch Linux / Omarchy** | Prebuilt `miru-bin` (`x86_64` & experimental `aarch64` `.pkg.tar.zst`, `depends: tpm2-tss`) | `systemd` sandbox (`DeviceAllow=/dev/tpmrm0 rw`) + direct PAM | `omarchy-lock-password`, `hyprlock`, `swaylock`, `omarchy-miru` widget |
| **CachyOS** | Prebuilt `miru-bin` (`x86_64` `.pkg.tar.zst`) | `systemd` sandbox + direct PAM | `sddm`, `kde` |
| **Debian 12 (Bookworm)** | Prebuilt `.deb` (`amd64`; experimental `arm64`, `Recommends: libtss2-*`) | `systemd` sandbox + `@include common-auth` PAM | `gdm-password`, `sddm` |
| **Ubuntu 24.04 LTS** | Prebuilt `.deb` (`amd64`; experimental `arm64`, `Recommends: libtss2-*t64`) | `systemd` sandbox + `@include common-auth` PAM | `gdm-password` |
| **Linux Mint 22** | Prebuilt `.deb` (`amd64`) | `systemd` sandbox + `@include common-auth` PAM | `cinnamon-screensaver` |
| **Pop!_OS 24.04** | Prebuilt `.deb` (`amd64`) | `systemd` sandbox + `@include common-auth` PAM | `cosmic-greeter` |
| **Fedora Workstation (42 / 43)** | Prebuilt `.rpm` (`x86_64`; experimental `aarch64`, `Requires: tpm2-tss`) | SELinux Enforcing (`miru.pp`, `tpm_device_t`, 0 AVC denials) + `authselect` `custom/miru` | `gdm-password` / `sddm` / `kde` via `authselect` |
| **NixOS** | `flake.nix` + `nixosModules.miru` (`x86_64-linux`; experimental `aarch64-linux`) | Declarative `systemd` (`DeviceAllow=/dev/tpmrm0 rw`) + `security.pam.services` | `gdm-password`, `hyprlock`, `swaylock`, `sddm`, `kde` |

---

## How Miru Hooks into Your Lock Screen (by Distro / Desktop)

### 1. No custom lock screen required

You do **not** need Omarchy, Hyprlock, or a custom lock screen to use Miru. Miru plugs directly into your existing desktop lock screen and login greeter via Linux **PAM** (Pluggable Authentication Modules). Running `install-miru.sh` (or `sudo miru setup-pam` afterward) automatically detects your active desktop's lock-screen PAM stack, saves a clean backup in `/etc/miru/backup/`, and inserts `pam_miru.so` ahead of password authentication.

### 2. Per-distro / desktop lock-screen hookup table

| Desktop / Lock Screen | Distros | PAM Target Wired Automatically | Notes |
|---|---|---|---|
| **GNOME** | Ubuntu, Debian, Fedora | `gdm-password` (Debian/Ubuntu) · `authselect` `custom/miru` (Fedora) | Works with GNOME's built-in lock screen & GDM login |
| **Cinnamon** | Linux Mint | `cinnamon-screensaver` | Works with Cinnamon's default screen locker |
| **COSMIC** | Pop!_OS | `cosmic-greeter` | Automatically passes `service=cosmic-greeter` |
| **KDE Plasma / SDDM** | CachyOS, Arch, Fedora | `sddm` / `kde` | Handles SDDM login and KDE Plasma screen locker (`allow_setuid`) |
| **Hyprlock / Swaylock / Omarchy** | Arch, Omarchy, NixOS | `hyprlock`, `swaylock`, `omarchy-lock-password` | Supports Wayland compositor lock screens & lid-open pre-warm |
| **NixOS (Declarative)** | NixOS | `services.miru.pamServices = [ ... ];` | Defaults to `[ "gdm-password" "hyprlock" "swaylock" "sddm" "kde" ]` |

> Need to target a specific `/etc/pam.d/<service>` explicitly? Pass `--pam-service <name>` to `install-miru.sh` or run `sudo miru setup-pam --service <name>`.

### 3. Enroll, Check Status & Migrate Legacy Keys

```bash
# Enroll with the guided Qt 6 UI (or headless CLI: sudo miru enroll --user "$USER")
miru-enroll --user "$USER"

# Verify PAM wiring, daemon health, and TPM 2.0 key storage (`tpm2:/dev/tpmrm0` or `file`)
miru status

# Turn Experimental IR camera support off or on anytime (no sudo required)
miru ir off
miru ir on

# Migrate an existing plaintext /etc/miru/master.key to TPM 2.0 (/var/lib/miru/master.key.tpm2)
# (Verifies round-trip Esys_Load + Esys_Unseal before deleting plaintext)
sudo miru migrate-tpm-key

# Undo PAM wiring cleanly and restore your original lock-screen config from backup
sudo miru unwire-pam
```

*(On NixOS, set `services.miru.enable = false;` and run `sudo nixos-rebuild switch` to cleanly remove the PAM rules and service.)*

---

## Experimental IR Camera Support & Testing

Starting in `v0.3.0`, fresh installs default to `modality = "auto"`:

- If your laptop or tablet has an IR camera (`GREY`, 10/12/16-bit `Y16`, or `libcamera` monochrome IR), Miru uses pure IR automatically (`~0%` screen replays, works in the dark, plus our ~14 ms IR anti-spoofing model to catch printed photos and masks).
- If no IR camera is detected—or the IR emitter is off (pitch-black frames)—Miru safely falls back to our 4-model RGB webcam path.
- You can turn Experimental IR off or back on anytime with `miru ir off` / `miru ir on` (zero `sudo`), or via the toggle switch in [`omarchy-miru`](https://github.com/Blizl/omarchy-miru).
- Templates record whether they were enrolled on `rgb` or `ir`; if you switch modes, Miru tells you cleanly when to re-enroll.

### 5-Minute IR Hardware Test Checklist (Surface Pro / IR Laptops)

```bash
# 1. Install or upgrade to v0.3.0+
curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash

# 2. Check whether your IR sensor was detected
miru status
miru status --json

# 3. Enroll & test unlock (try normal room light, a dark room, and holding up a phone photo/video)
miru-enroll --user "$USER"
miru verify --user "$USER"

# 4. Test toggling IR off and back on (no sudo required)
miru ir off && miru status
miru ir on && miru status
```

If `ir_available` is `false` on a device with an IR sensor, or `ir_emitter_off` is `true`, please share `miru status --json`, `cam -l`, and `v4l2-ctl --list-devices` (full Snapdragon / Surface Pro diagnostics live in [`docs/snapdragon-aarch64-testing.md`](docs/snapdragon-aarch64-testing.md#6-experimental-ir-camera-testing-checklist-surface-pro-11--ir-laptops)).

---

## Installing & Building

Users don't need to pick models manually—the installer ships with one vetted, SHA-256-pinned **8-model pack** (`SCRFD-2.5G` + `ArcFace w600k_r50` + `MiniFASNetV2/V1SE` + `ConvNeXt-Tiny INT8 RGB` + `DINOv2-Small INT8 RGB` + `ConvNeXt-Tiny INT8 IR` + `OCEC-M`) downloaded and verified automatically during install.

### Option 1: Verified Multi-Distro Installer (`packaging/quick-install.sh`)

Auto-detects **Arch / CachyOS / Omarchy** (`miru-bin-*.pkg.tar.zst`), **Debian / Ubuntu / Linux Mint / Pop!_OS** (`.deb`), or **Fedora** (`.rpm` + SELinux `miru.pp` policy), fetches & verifies the 8 ONNX models, pins your camera, enables `mirud.service` (with TPM 2.0 sealing when `/dev/tpmrm0` is present), and wires PAM (or prints ready-to-paste `flake.nix` config if run on **NixOS**).

```bash
curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash
miru-enroll --user "$USER"
```

### Option 2: NixOS (`flake.nix` + `nixosModules.miru`)

```nix
{
  inputs.miru.url = "github:Blizl/miru";

  outputs = { nixpkgs, miru, ... }: {
    nixosConfigurations.<host> = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";   # or "aarch64-linux" (experimental)
      modules = [
        miru.nixosModules.miru   # or miru.nixosModules.default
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

Then rebuild and fetch the SHA-256-verified models:

```bash
sudo nixos-rebuild switch --flake .#<host>
sudo /run/current-system/sw/share/miru/fetch-models.sh --dir /var/lib/miru/models
miru-enroll --user "$USER"
```

### Option 3: Build from Source (Any Linux Distro)

#### Prerequisites

- Rust toolchain (Edition 2024 / `cargo`)
- CMake, C++20 compiler, Qt 6 (`qt6-base`, `qt6-declarative`) for `miru-enroll`
- `libturbojpeg`, `pam`, `curl`, Python 3 (`tpm2-tss` runtime libraries optional for TPM 2.0 sealing)

```bash
# 1. Build Rust workspace (mirud, miru, pam_miru.so)
cargo build --release --workspace

# 2. Build native Qt Quick onboarding app (miru-enroll)
cmake -S onboarding -B onboarding/build -DCMAKE_BUILD_TYPE=Release
cmake --build onboarding/build -j"$(nproc)"

# 3. Install (downloads & SHA-256-verifies the default 8-model pack,
#    auto-pins physical camera, configures TPM 2.0 or fallback key, and wires PAM)
sudo ./packaging/install.sh --no-build --user "$USER"

# 4. Run guided onboarding GUI (or headless: sudo miru enroll --user "$USER")
miru-enroll --user "$USER"

# 5. Check status, configure attention gate, or verify live match
miru status
miru attention on --user "$USER"   # or `off` to skip eyes-open & head-pose gate
miru verify --user "$USER"
```

Optional flags for `install.sh`:
- `--pam-service <name>` (target a specific `/etc/pam.d/<service>` such as `gdm-password`, `cinnamon-screensaver`, `cosmic-greeter`, `sddm`, `kde`, `hyprlock`, `swaylock`)
- `--with-lock-indicator` (install opt-in `/usr/bin/miru-indicator` QML overlay driven by `miru watch-ui` over `/run/miru/ui.sock`)

> **Maintainer note (hosting the default model pack on GitHub Releases):**
> ```bash
> ./packaging/fetch-models.sh --bundle-release ./dist-models
> gh release create models-v2 ./dist-models/* --title "Miru Default Model Pack (v2)"
> ```

### Uninstall

```bash
# Arch / CachyOS / Omarchy (`miru-bin`)
sudo pacman -Rns miru-bin

# Debian / Ubuntu / Linux Mint / Pop!_OS (`.deb`)
sudo miru unwire-pam && sudo apt remove miru miru-enroll

# Fedora (`.rpm`)
sudo miru unwire-pam && sudo dnf remove miru miru-enroll

# NixOS: set `services.miru.enable = false;` in flake.nix and run `sudo nixos-rebuild switch`

# Source install (restores backed-up PAM & optional lock files; preserves keys/templates unless --purge)
sudo ./packaging/uninstall.sh --user "$USER"
```

---

## Research Papers

- **ViT (Vision Transformer):** Dosovitskiy et al., *"An Image is Worth 16x16 Words: Transformers for Image Recognition at Scale"* (ICLR 2021) — [arXiv:2010.11929](https://arxiv.org/abs/2010.11929)
- **DINOv2:** Oquab et al., *"DINOv2: Learning Robust Visual Features without Supervision"* (TMLR 2024) — [arXiv:2304.07193](https://arxiv.org/abs/2304.07193)
- **ArcFace:** Deng et al., *"ArcFace: Additive Angular Margin Loss for Deep Face Recognition"* (CVPR 2019) — [arXiv:1801.07698](https://arxiv.org/abs/1801.07698)
- **SCRFD:** Guo et al., *"Sample and Computation Redistribution for Efficient Face Detection"* (ICLR 2022) — [arXiv:2105.04714](https://arxiv.org/abs/2105.04714)
- **Surveyed FAS Literature (Documented in `THIRD_PARTY_NOTICES.md` & `benchmarks/SELECTION.md`):** FSFM (CVPR 2025), CVPR 2024 FAS Challenge 1st-place (He et al.), CFPL-FAS (CVPR 2024), SAFAS (CVPR 2023), FLIP (ICCV 2023), S-Adapter (IEEE TIFS 2024), InstructFLIP (ACM MM 2025), CDCN (CVPR 2020).

## Security Posture & Limitations

- **Userspace RGB Capture vs Dedicated TEE/ESS Hardware:** Even though Miru achieves `<7%` RGB spoof acceptance across all 5 benchmark categories (`0.36%–6.76%`), `<= 1/50,000` FAR, and TPM 2.0 master-key sealing (`/var/lib/miru/master.key.tpm2`), camera capture and inference execute in Linux userspace rather than an Android TEE/Titan M2 or Windows ESS hardware-isolated pipeline. Use Miru for convenient **lock-screen unlock**, while keeping password or fingerprint authentication for `sudo`, `polkit`, SSH keys, and password managers.
- **Model Weight Licenses:** All source code in this repository is **MIT licensed**, while downloaded ONNX model weights remain under their respective upstream licenses (all 5 shipping PAD models are **Apache-2.0**; see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)).

## License

MIT License — see [`LICENSE`](LICENSE) and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
