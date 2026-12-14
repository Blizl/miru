# Miru (見る)

**[Website & Benchmarks](https://blizl.github.io/miru/)** · **[Releases (`miru-bin`)](https://github.com/Blizl/miru/releases/latest)** · **[Model Pack (`models-v1`)](https://github.com/Blizl/miru/releases/tag/models-v1)** · **[Omarchy Bar Plugin (`omarchy-miru`)](https://github.com/Blizl/omarchy-miru)** · **[Snapdragon `aarch64` Testing (Experimental)](docs/snapdragon-aarch64-testing.md)**

Fast, hardened, fully offline **RGB face unlock for Linux**, achieving **`<7%` spoof acceptance across every benchmark category** (`0.36%–6.76%` APCER across masks, printed photos, screen photos, and video replays) and **`<= 1/100,000` pooled FAR** (`1 in 500,000` empirical across 1.5M held-out pairs; `<= 1/50,000` per-dataset CP95) on standard RGB webcams, with **TPM 2.0 master-key sealing** (`/var/lib/miru/master.key.tpm2`), extensible IR camera support (`modality = "rgb"` default), and **experimental** Snapdragon `aarch64` laptop/tablet support (including Surface Pro 12).

Works standalone on any Linux desktop via standard PAM (**GNOME / GDM**, **Cinnamon**, **COSMIC**, **KDE Plasma / SDDM**, **Hyprlock**, **Swaylock**, **Omarchy**) with SHA-256-verified multi-distro packages & installer (`.pkg.tar.zst`, `.deb`, `.rpm`, and **NixOS** flake), an optional companion Omarchy bar widget (**`omarchy-miru`**), and an optional lock-screen scan indicator over `/run/miru/ui.sock`.

Built in Rust (`mirud`, `miru`, `pam_miru.so`) with a native Qt 6 / QML guided enrollment app (`miru-enroll`) and reproducible ISO/IEC 30107-3 & 500k-impostor benchmarks.

---

## Highlights

- **`<7%` RGB Anti-Spoofing (`0.36%–6.76%` APCER across all 5 categories):** 4-model **Apache-2.0** logit-fused Presentation Attack Detection (`0.06 MiniFASNetV2 + 0.08 MiniFASNetV1SE + 0.08 ViT-Base + 0.78 Molkaatb-ViT-INT8 @ 1.52`) blocking 3D masks, printed photos, screen photos, and phone/tablet video replays on standard RGB webcams—without blinding screen flashes. Cuts video replay spoof rate **3.0×** (`20.41% -> 6.76%`) at `136.80 ms` parallel-heavy PAD p50 (`+10.47 ms` vs `126.33 ms` baseline), runs all 4 models concurrently on both Frame 1 and Frame 2 (no heavy-model bypass when replay specialists are active), and auto-selects native `1920x1080` MJPG when supported so `224x224` ViT models receive crisp face crops.
- **Verified Identity Security (`<= 1/100,000` Pooled FAR / `<= 1/50,000` Per-Dataset CP95):** Uses `SCRFD-2.5G` + `ArcFace w600k_r50` with multi-angle L2-normalized centroid matching (`tau = 0.45`) and a 2-frame quorum—achieving `3 / 1,500,000` pooled false accepts (`1 in 500,000`, pooled 95% CP upper `5.17e-6 <= 1/100,000`) across LFW (`0 FA`, `5.99e-6`), AgeDB-30 (`2 FA`, `1.26e-5`), and CFP-FP (`1 FA`, `9.49e-6`) with `2.70%` mean FRR.
- **TPM 2.0 Master-Key Sealing (`/dev/tpmrm0` -> `/var/lib/miru/master.key.tpm2`):** Seals the 32-byte ChaCha20-Poly1305 master key to the host TPM 2.0 via an ECC NIST P-256 Owner SRK (`MIRUTPM1` format) by dynamically loading `libtss2-esys.so.0`, `libtss2-tctildr.so.0`, and `libtss2-mu.so.0` (`dlopen`), with clean fallback to `0400`/`0600` `/etc/miru/master.key` on non-TPM hosts. `miru status` reports `key_storage` (`tpm2:/dev/tpmrm0` or `file`), and `miru migrate-tpm-key` performs verified round-trip unseal before removing legacy plaintext keys.
- **Blink-Tolerant Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose):** Verifies you are looking at the screen with both eyes open (`1.69 MB` `ocec_m.onnx` at `0.82 ms` 2-eye p50 with `allow_spinning = false` + geometric yaw/pitch/roll check from `SCRFD-2.5G` landmarks). Closed-eye or blinking frames keep scanning instead of failing fast or burning lockout strikes, and `require_attention` can be toggled anytime via `miru attention on|off` or `omarchy-miru`.
- **Extensible IR Support (`modality = "rgb"` default):** Camera discovery and PAD filtering support `modality` (`"rgb"`, `"ir"`, `"auto"`) so future IR webcams (`V4L2_PIX_FMT_GREY`) plug in cleanly without changing standard RGB defaults.
- **Hardened Root Architecture & 7-Model Pipeline:** Sandboxed root systemd daemon (`RestrictAddressFamilies=AF_UNIX AF_NETLINK` / zero internet access, `ProtectSystem=strict`, `DevicePolicy=closed`, `DeviceAllow=/dev/tpmrm0 rw`, `ReadOnlyPaths=/etc/miru /sys`, `ReadWritePaths=/var/lib/miru /run/miru`), physical hardware camera pinning (USB `sysfs` VID/PID/serial + MIPI/SoC platform verification, rejecting `v4l2loopback`/`vivid`/virtual cameras), mandatory SHA-256 verification of all 7 ONNX models + ONNX Runtime library, `SO_PEERCRED` socket ACLs, and 5-strike 300 s lockout.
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

### 2. Anti-Spoofing / Presentation Attack Detection (ISO/IEC 30107-3, Before vs After R1)

Calibrated strictly on `val_m` (`811` CelebA-Spoof + `1,830` LCC-FASD) and evaluated on subject-disjoint held-out `test_m` (`N = 1,139` CelebA-Spoof + `N = 3,766` LCC-FASD) using standard RGB cameras. Target: **`APCER < 7%`** across every attack category.

| Category (Held-Out `test_m`) | Before (`4-Model @ 3.5`) | Legacy `SELECTION.md` | **After (`4-Model Apache-2.0 @ 1.52`)** | Target |
|---|---|---|---|---|
| **CelebA `mask` APCER** | `0.85%` | `0.40%` | **`0.85%`** | `< 7%` PASS |
| **CelebA `print` APCER** | `6.90%` | `5.20%` | **`1.72%`** | `< 7%` PASS |
| **CelebA `screen_photo` APCER** | `12.03%` | `8.90%` | **`2.08%`** | `< 7%` PASS |
| **LCC-FASD `eval_spoof` APCER** | `5.40%` | `5.50%` | **`0.36%`** | `< 7%` PASS |
| **LCC-FASD `screen_replay` (Video) APCER** | `20.41%` | `17.00%` | **`6.76%`** | `< 7%` PASS |
| **CelebA BPCER (Single-Frame)** | `4.42%` | `4.38%` | `20.70%` | — |
| **LCC-FASD BPCER (Single-Frame)** | `11.82%` | `12.39%` | `16.45%` *(live 2-consec clip: `14.63%`)* | — |

- **Why single-frame BPCER rose and how live scanning mitigates it:** Weighting replay-specialist `Molkaatb/Liveness_Vit` at `0.78` cuts video replay spoofs 3× (`20.41% -> 6.76%`) by tightening the single-frame ROC operating point. During live authentication, `pipeline.rs` scans continuously without fast-fail lockouts until 2 consecutive frames pass—reducing attempt-level LCC-FASD clip BPCER to **`14.63%`** while keeping `eval_spoof = 0.36%` and `screen_replay = 6.33%`.

### 3. Before vs After CPU Latency (`CPUExecutionProvider`, `allow_spinning = false`, Core Ultra X7 358H)

| PAD Configuration | Parallel-Heavy p50 / p95 (ms) | Sequential p50 / p95 (ms) | Notes |
|---|---|---|---|
| **Before:** `4-Model @ 3.5` | `126.33 / 127.62` | `144.43 / 149.94` | `20.41%` video replay spoof rate |
| **After (FP32 ablation):** `4-Model + Molkaatb-FP32` | `174.05 / 189.99` | `246.26 / 268.48` | `327.48 MB` FP32 (`88.85 ms` p50) |
| **After (Shipped INT8):** `4-Model + Molkaatb-INT8` | **`136.80 / 138.21`** | **`177.56 / 180.57`** | `82.94 MB` INT8 (`53.31 ms` p50, **+10.47 ms** delta) |

### 4. Live Hardware Verification (`benchmarks/results/live_smoke.json`)

| Hardware / Scenario | Outcome | Key Metrics | Latency |
|---|---|---|---|
| **Framework Laptop 13 (`32ac:001c`)** · Full 7-model pipeline (`benchmarks/results/live_smoke.json`) | **Verified (`pinned_ok: true`, zero contention)** | `ocec_m` 2-eye 1t `0.77 ms` (`0.773 ms` p50); 4-model PAD `+1.5295 >= 1.52` (`s_molkaatb = 0.592`, `s_vit = 1.000`) | `162.42 ms` open · `32.10 ms` capture p50 · `136.80 ms` PAD p50 · **`241.96 ms`** pre-warmed 3-frame verify |
| **Logitech C922 Pro Stream (`046d:085c`)** · External USB webcam | **Verified (`pinned_ok: true`, `uvcvideo`)** | USB sysfs VID/PID/serial pinning + zero `v4l2loopback` contention | `32–33 ms` capture steady-state |

---

## Android Security Classes & Windows Hello Comparison

| Comparison Target | Modality & Hardware | Spoof Rate (SAR) & FAR | Key Protection & Ecosystem |
|---|---|---|---|
| **Google Pixel 8** *(Android Class 3 Strong)* | 2D RGB front camera + Tensor G3 + Titan M2 | `< 7%` SAR across all PAI species · `<= 1/50,000` FAR · 72h fallback | Android Keystore `CryptoObject` / banking / passkeys via TEE + Titan M2 |
| **Samsung Galaxy (S / Z Series)** | 2D RGB Face *(Class 2 Weak)* · 3D Sonic Ultrasonic Fingerprint *(Class 3 Strong)* | Face: `< 20%` SAR (24h, lockscreen-only) · Ultrasonic: `<= 7%` SAR (72h, Keystore) | Knox / TEE; 2D RGB face excluded from banking & Keystore |
| **Windows Hello (Standard / ESS)** | Dedicated NIR/IR camera (or ESS match-on-chip fingerprint) | `< 0.001%` (`1/100,000`) FAR · `< 10%` FRR · **`~0%–<1%` screen/photo replay** (active NIR hardware PAD) | TPM 2.0 + VBS isolated pipeline (ESS, stronger than Linux userspace); proprietary Windows-only stack |
| **Miru on Linux / Framework** | Standard 2D RGB webcam (extensible IR-ready) + TPM 2.0 (`/dev/tpmrm0`) | **`0.36%–6.76%` (`< 7%`)** RGB spoof rate · **`<= 1/100,000` pooled FAR** (`1/500k` empirical) · `2.70%` mean FRR | TPM 2.0 ECC P-256 SRK sealed master key (`/var/lib/miru/master.key.tpm2`) + open-source offline Linux PAM across 8 distros *(userspace capture; not TEE-isolated)* |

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
         Pinned Physical Camera            ONNX Runtime (SHA-256 pinned, 7 models)
    (USB V4L2 or MIPI libcamera/V4L2, SCRFD-2.5G -> [w600k_r50 + ocec_m || 4-model Apache-2.0 PAD]
     modality="rgb", no loopback)     TPM 2.0 sealed key (/var/lib/miru/master.key.tpm2) + templates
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

# Migrate an existing plaintext /etc/miru/master.key to TPM 2.0 (/var/lib/miru/master.key.tpm2)
# (Verifies round-trip Esys_Load + Esys_Unseal before deleting plaintext)
sudo miru migrate-tpm-key

# Undo PAM wiring cleanly and restore your original lock-screen config from backup
sudo miru unwire-pam
```

*(On NixOS, set `services.miru.enable = false;` and run `sudo nixos-rebuild switch` to cleanly remove the PAM rules and service.)*

---

## Installing & Building

Users don't need to pick models manually—the installer ships with one vetted, SHA-256-pinned **8-model pack** (`SCRFD-2.5G` + `ArcFace w600k_r50` + `MiniFASNetV2/V1SE` + `DINOv2-v2.2` + `ViT-Base` + `Molkaatb-ViT-INT8` + `OCEC-M`) downloaded and verified automatically during install.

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
> gh release create models-v1 ./dist-models/* --title "Miru Default Model Pack (v1)"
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
