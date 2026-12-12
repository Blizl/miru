# Miru (見る)

**[Website & Benchmarks](https://blizl.github.io/miru/)** · **[Releases (`miru-bin`)](https://github.com/Blizl/miru/releases/latest)** · **[Model Pack (`models-v1`)](https://github.com/Blizl/miru/releases/tag/models-v1)** · **[Omarchy Bar Plugin (`omarchy-miru`)](https://github.com/Blizl/omarchy-miru)** · **[Snapdragon `aarch64` Testing (Experimental)](docs/snapdragon-aarch64-testing.md)**

Fast, hardened, fully offline **RGB face unlock for Linux**, engineered and benchmarked to **Android Biometric Class 2 (Weak)** standards for laptops and desktops without infrared (IR) cameras (now with **experimental** Snapdragon `aarch64` laptop/tablet support, including Surface Pro 12).

Works standalone on any Linux desktop via standard PAM (**GNOME / GDM**, **Cinnamon**, **COSMIC**, **KDE Plasma / SDDM**, **Hyprlock**, **Swaylock**, **Omarchy**) with SHA-256-verified multi-distro packages & installer (`.pkg.tar.zst`, `.deb`, `.rpm`, and **NixOS** flake), an optional companion Omarchy bar widget (**`omarchy-miru`**), and an optional lock-screen scan indicator over `/run/miru/ui.sock`.

Built in Rust (`mirud`, `miru`, `pam_miru.so`) with a native Qt 6 / QML guided enrollment app (`miru-enroll`) and reproducible ISO/IEC 30107-3 & 500k-impostor benchmarks.

---

## Highlights

- **Class 2 Identity Security (`FAR <= 1/50,000`):** Uses `SCRFD-2.5G` + `ArcFace w600k_r50` with multi-angle L2-normalized centroid matching (`tau = 0.42`) and a 2-frame quorum—passing `FAR <= 2.0e-5` (95% Clopper-Pearson upper bound) across LFW, AgeDB-30, and CFP-FP.
- **Real Multi-Model RGB Anti-Spoofing (`APCER < 20%`):** Default 4-model logit-fused Presentation Attack Detection (`0.25 MiniFASNetV2 + 0.25 MiniFASNetV1SE + 0.35 ViT-Base + 0.15 MobileViTv2 @ 3.5`) blocking printed photos, phone/tablet screen replays, and 3D masks on standard RGB webcams—without blinding screen flashes. **ViT** stands for **Vision Transformer** ([Dosovitskiy et al., ICLR 2021 — arXiv:2010.11929](https://arxiv.org/abs/2010.11929)).
- **Blink-Tolerant Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose):** Verifies you are actually looking at the screen with both eyes open (`1.69 MB` `ocec_m.onnx` on `1–2` threads with `allow_spinning = false` + geometric yaw/pitch/roll check from `SCRFD-2.5G` landmarks). Closed-eye or blinking frames simply keep scanning instead of failing fast or burning lockout strikes, and `require_attention` can be toggled anytime via `miru attention on|off` or `omarchy-miru`.
- **Optional Lock-Screen Scan Indicator (`/run/miru/ui.sock`):** Streams live scan states (`scanning` / `eyes_closed` / `look_at_screen` / `unlocked` / `failed`) via `miru watch-ui`, native `chromeos-lock` captions, or the opt-in `miru-indicator` QML overlay (`--with-lock-indicator`).
- **Hardened Root Architecture:** Sandboxed root systemd daemon (`RestrictAddressFamilies=AF_UNIX AF_NETLINK` / zero internet access, `ProtectSystem=strict`, `DevicePolicy=closed`), physical hardware camera pinning (USB `sysfs` VID/PID/serial + MIPI/SoC platform verification, with `v4l2loopback`/`vivid`/virtual cameras rejected), mandatory SHA-256 verification of all 7 ONNX models + ONNX Runtime library, ChaCha20-Poly1305 AEAD encrypted templates (`0400` root key), `SO_PEERCRED` socket ACLs, and 5-strike 300 s lockout.
- **Experimental Snapdragon `aarch64` Laptop & Tablet Support:** Supports integrated MIPI/SoC cameras (`qcom-camss` via `libcamera`, native multi-planar V4L2, or PipeWire fallback) as well as USB/UVC webcams on `aarch64` Linux devices (including Microsoft Surface Pro 12). See the **[Snapdragon `aarch64` Experimental Testing Guide](docs/snapdragon-aarch64-testing.md)** for install steps and 1-command diagnostics.
- **Zero Boot Friction:** Ready immediately after boot—no manual passphrase re-arming required. Lid-open and suspend-resume pre-warm hides USB webcam cold-start latency and tears down the camera LED within ~130 ms of unlock.
- **Native Guided Enrollment (`miru-enroll`):** Clean Qt 6 Quick onboarding with a Pixel-inspired dense radial hatch ring, orbiting directional guide arrow, auto-calibrated laptop-lid pitch, and automatic Omarchy theme integration (`colors.toml`).

---

## Benchmarks

All verification scripts and locked parameters live in [`benchmarks/`](benchmarks/) (`benchmarks/SELECTION.md`, `benchmarks/selection.json`).

### 1. Identity Verification (`N = 500,000` Held-Out Impostor Pairs per Dataset)

Target: Android Class 2 **`FAR <= 2.0e-5` (`1 / 50,000`)** at 95% Clopper-Pearson upper bound (`CP95`).

| Model & Strategy | LFW FAR (`CP95`) | LFW FRR | AgeDB-30 FAR (`CP95`) | AgeDB-30 FRR | CFP-FP FAR (`CP95`) | CFP-FP FRR | Passes `1/50k`? |
|---|---|---|---|---|---|---|---|
| `w600k_mbf` single-template `@ 0.36` *(Glance baseline)* | `2.40e-5` | — | `4.80e-5` | `57.60%` | — | `36.66%` | No |
| **`w600k_r50` K=5 L2 centroid `@ 0.42` *(Miru)*** | **`0.00` (`5.99e-6`)** | **`0.05%`** | **`8.00e-6` (`1.83e-5`)** | **`3.39%`** | **`2.00e-6` (`9.49e-6`)** | **`2.54%`** | **Yes (all 3)** |

### 2. Anti-Spoofing / Presentation Attack Detection (ISO/IEC 30107-3)

Evaluated on strictly subject-disjoint test splits of **CelebA-Spoof** (`N = 1,139`) and **LCC-FASD** laptop webcams (`N = 3,766`). Target: **`APCER < 20%`** across every attack species.

| Model / Ensemble | CelebA Print | CelebA Screen | CelebA Mask | CelebA BPCER | LCC Eval Spoof | LCC Video Replay | LCC BPCER |
|---|---|---|---|---|---|---|---|
| Glance `LIGHT` *(5-cue still heuristics)* | `98.7%` | `96.7%` | `98.3%` | `2.6%` | `95.6%` | `98.2%` | `1.5%` |
| `MiniFASNetV2` alone *(single-model RGB baseline)* | `3.9%` | `1.7%` | `20.3%` | `48.1%` | `18.7%` | `30.5%` | `10.3%` |
| **Miru 4-Model LogitFusion (`ViT-Base`) `@ 3.5`** | **`5.2%`** | **`8.9%`** | **`0.4%`** | **`4.4%`** | **`5.5%`** | **`17.0%`** | **`12.4%`** |

### 3. Live Hardware Verification (Framework Laptop 13 & Logitech C922)

| Hardware / Scenario | Outcome | Key Metrics | Latency |
|---|---|---|---|
| **Framework Laptop 13 (`32ac:001c`)** · Real user unlock (2-frame quorum) | **Unlocked** | Match `0.87 – 0.93`, PAD `+5.92` to `+6.97` | `~1.6 s` cold (`~350–500 ms` pre-warmed) |
| **Framework Laptop 13 (`32ac:001c`)** · Phone photo & video replays (3 trials) | **Blocked (`spoof_denied`)** | PAD `-0.75` to `+0.54` (~6-point gap) | Immediate reject |
| **Logitech C922 Pro Stream (`046d:085c`)** · Full 7-model pipeline (`benchmarks/results/live_smoke.json`) | **Verified (`12/12` pass)** | `ocec_m` `0.986` L / `0.997` R open; PAD `+10.28..+11.00`; `pinned_ok: true` | `att = 1.34 ms` p50 (`0.65 ms` standalone); `458.7 ms` 3-frame pre-warmed |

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
    (USB V4L2 or MIPI libcamera/V4L2, SCRFD-2.5G -> [w600k_r50 + ocec_m || 4-model ViT PAD]
     virtual cameras rejected, LED off)    ChaCha20-Poly1305 templates (/var/lib/miru)
```

### Two-System Ecosystem

1. **Core Linux Engine (this repo — `miru`):** Works on any Linux distro via standard PAM (`gdm-password`, `authselect`, `cinnamon-screensaver`, `cosmic-greeter`, `sddm`, `kde`, `hyprlock`, `swaylock`, `omarchy-lock-password`). No custom lock screen or desktop plugin required.
2. **Optional Omarchy Bar Plugin (`omarchy-miru`):** Native Omarchy top-bar status widget & panel showing daemon health, enrolled status, last scan verdict, attention-gate toggle (`require_attention`), 1-click **Test Scan**, and 1-click **Enroll / Re-enroll**.

---

## Verified Multi-Distro Support

All 7 newly added distributions passed automated real-environment E2E verification on `x86_64`—including `systemd` service hardening, real PAM stack authentication (`pam_harness` / `authselect`), SELinux Enforcing (`0` AVC denials on Fedora), and NixOS module evaluation + runtime roundtrip. Prebuilt `miru-bin` (`aarch64` `.pkg.tar.zst` for Omarchy / Arch ARM), `.deb` (`arm64`), `.rpm` (`aarch64`), and NixOS (`aarch64-linux`) targets are also shipped for **experimental** Snapdragon `aarch64` laptops and tablets (see [`docs/snapdragon-aarch64-testing.md`](docs/snapdragon-aarch64-testing.md)).

| Distribution | Package / Integration | Security & PAM Stack | Verified Lock Screen / Greeter Targets |
|---|---|---|---|
| **Arch Linux / Omarchy** | Prebuilt `miru-bin` (`x86_64` & experimental `aarch64` `.pkg.tar.zst`) | `systemd` sandbox + direct PAM | `omarchy-lock-password`, `hyprlock`, `swaylock`, `omarchy-miru` widget |
| **CachyOS** | Prebuilt `miru-bin` (`x86_64` `.pkg.tar.zst`) | `systemd` sandbox + direct PAM | `sddm`, `kde` |
| **Debian 12 (Bookworm)** | Prebuilt `.deb` (`amd64`; experimental `arm64`, `libc6 >= 2.36`) | `systemd` sandbox + `@include common-auth` PAM | `gdm-password`, `sddm` |
| **Ubuntu 24.04 LTS** | Prebuilt `.deb` (`amd64`; experimental `arm64`) | `systemd` sandbox + `@include common-auth` PAM | `gdm-password` |
| **Linux Mint 22** | Prebuilt `.deb` (`amd64`) | `systemd` sandbox + `@include common-auth` PAM | `cinnamon-screensaver` |
| **Pop!_OS 24.04** | Prebuilt `.deb` (`amd64`) | `systemd` sandbox + `@include common-auth` PAM | `cosmic-greeter` |
| **Fedora Workstation (42 / 43)** | Prebuilt `.rpm` (`x86_64`; experimental `aarch64`) | SELinux Enforcing (`miru.pp`, 0 AVC denials) + `authselect` `custom/miru` | `gdm-password` / `sddm` / `kde` via `authselect` |
| **NixOS** | `flake.nix` + `nixosModules.miru` (`x86_64-linux`; experimental `aarch64-linux`) | Declarative `systemd` + `security.pam.services` | `gdm-password`, `hyprlock`, `swaylock`, `sddm`, `kde` |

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

### 3. What happens when you lock & unlock

1. Lock your screen as usual (`Super+L` / lid close / desktop menu).
2. Wake or focus the lock screen (on greeters that wait for submission before starting PAM, press **Enter** with an empty password field) to start a fast face scan (`Miru: look at the camera`).
3. Look at your webcam with your eyes open—Miru unlocks in ~0.46 s (pre-warmed) and shuts the camera LED off ~130 ms later.
4. **Password fallback always works immediately:** if it's pitch dark, you're wearing a mask, or you don't want to wait, just type your normal login password at any time.

### 4. Optional floating scan indicator (`miru-indicator`)

For desktops without a built-in camera ring, Miru includes an opt-in Qt Quick floating scan pill driven by `miru watch-ui` over `/run/miru/ui.sock` (showing `scanning`, `eyes_closed`, `look_at_screen`, `unlocked`, and `failed` states). Pass `--with-lock-indicator` to `install-miru.sh` / `install.sh`, or start it anytime:

```bash
miru-indicator &   # or add `miru-indicator` to your desktop / compositor autostart
```

### 5. Enroll & Undo in 1 command

```bash
# Enroll with the guided Qt 6 UI (or headless CLI: sudo miru enroll --user "$USER")
miru-enroll --user "$USER"

# Verify PAM wiring, daemon health, and enrolled status
miru status

# Undo PAM wiring cleanly and restore your original lock-screen config from backup
sudo miru unwire-pam
```

*(On NixOS, set `services.miru.enable = false;` and run `sudo nixos-rebuild switch` to cleanly remove the PAM rules and service.)*

---

## Installing & Building

Users don't need to pick models manually—the installer ships with one vetted, SHA-256-pinned 7-model pack (`SCRFD-2.5G` + `ArcFace w600k_r50` + `MiniFASNetV2/V1SE` + `ViT-Base` + `MobileViTv2` + `OCEC-M`, ~521 MB total) downloaded and verified automatically during install.

### Option 1: Verified Versioned Release Install (`v0.1.3`)

#### Direct Package Install (Arch / CachyOS / Omarchy — no installer script)

Download the versioned `v0.1.3` package from [Release `v0.1.3`](https://github.com/Blizl/miru/releases/tag/v0.1.3), verify its SHA-256 digest before installing with `pacman`, fetch & verify the 7 ONNX models, enable `mirud.service`, and wire PAM explicitly:

```bash
# x86_64 (for experimental aarch64, use miru-bin-0.1.3-1-aarch64.pkg.tar.zst and SHA-256 1a44686a09174ab0d64048bd12b77ed5a99f231cad396225d339b578211d92c8)
curl -fsSLO https://github.com/Blizl/miru/releases/download/v0.1.3/miru-bin-0.1.3-1-x86_64.pkg.tar.zst && \
  echo "b125dd501ec112464b2cf5497a5076117b432d0c25436c6f31b3f4ecf849c063  miru-bin-0.1.3-1-x86_64.pkg.tar.zst" | sha256sum -c - && \
  sudo pacman -U ./miru-bin-0.1.3-1-x86_64.pkg.tar.zst && \
  sudo /usr/share/miru/fetch-models.sh --dir /var/lib/miru/models && \
  sudo systemctl enable --now mirud.service && \
  sudo miru setup-pam && \
  miru-enroll --user "$USER"
```

#### Verified Multi-Distro Installer (`install-miru.sh` / `packaging/quick-install.sh`, `v0.1.3`)

Auto-detects your distribution and architecture (`x86_64`, plus **experimental `aarch64`** for Omarchy / Arch ARM `.pkg.tar.zst`, Debian/Ubuntu `arm64` `.deb`, Fedora `aarch64` `.rpm`, and NixOS `aarch64-linux`), downloads the SHA-256-verified prebuilt package for **Arch / CachyOS / Omarchy** (`miru-bin-*.pkg.tar.zst`), **Debian / Ubuntu / Linux Mint / Pop!_OS** (`.deb`), or **Fedora** (`.rpm` + SELinux `miru.pp` policy), fetches & verifies the 7 ONNX models, pins your camera, enables `mirud.service`, and wires PAM (or prints ready-to-paste `flake.nix` config if run on **NixOS**). Always download and verify `install-miru.sh` against the pinned `v0.1.3` SHA-256 before executing:

```bash
curl -fsSLO https://github.com/Blizl/miru/releases/download/v0.1.3/install-miru.sh && \
  echo "7710e6c947fc6612ffe579fe20274c2790a7c41f4288fad74bdbc50df06a7115  install-miru.sh" | sha256sum -c - && \
  bash ./install-miru.sh --version v0.1.3 && \
  miru-enroll --user "$USER"
```

*(All `v0.1.3` package and installer checksums are published in [`SHA256SUMS.txt`](https://github.com/Blizl/miru/releases/download/v0.1.3/SHA256SUMS.txt).)*

> **Snapdragon `aarch64` laptops & tablets (Experimental — e.g. Surface Pro 12 on Omarchy):** See [`docs/snapdragon-aarch64-testing.md`](docs/snapdragon-aarch64-testing.md) for Omarchy / Arch ARM (`pacman`) and other distro install steps, MIPI camera runtime dependencies (`libcamera-tools`, `gst-plugin-libcamera` / `gstreamer1.0-libcamera`, `v4l-utils`), and the 1-command diagnostic log collector.

Useful installer flags (pass after `bash -s --`):
- `--pam-service <name>`: target a specific PAM service (e.g. `gdm-password`, `cinnamon-screensaver`, `cosmic-greeter`, `sddm`, `kde`, `hyprlock`, `swaylock`)
- `--with-lock-indicator`: verify opt-in `/usr/bin/miru-indicator` scan pill readiness
- `--no-pam`: install packages and models without modifying PAM yet

### Option 2: NixOS (`flake.nix` + `nixosModules.miru`)

Add Miru as a flake input and enable `services.miru`:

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
- `libturbojpeg`, `pam`, `curl`, Python 3

```bash
# 1. Build Rust workspace (mirud, miru, pam_miru.so)
cargo build --release --workspace

# 2. Build native Qt Quick onboarding app (miru-enroll)
cmake -S onboarding -B onboarding/build -DCMAKE_BUILD_TYPE=Release
cmake --build onboarding/build -j$(nproc)

# 3. Install (downloads & SHA-256-verifies the default 7-model pack,
#    auto-pins /dev/video0 USB VID/PID/serial, and injects pam_miru.so
#    into your lock screen's PAM service with backup)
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
> `packaging/fetch-models.sh` auto-detects `origin` (`https://github.com/<owner>/<repo>/releases/download/models-v1`) and supports upstream fallback for `ocec_m.onnx` with mandatory SHA-256 verification so end users never need PyTorch to install.

### Uninstall

```bash
# Arch / CachyOS / Omarchy (`miru-bin`)
sudo pacman -Rns miru-bin

# Debian / Ubuntu / Linux Mint / Pop!_OS (`.deb`)
sudo miru unwire-pam && sudo apt remove miru miru-enroll

# Fedora (`.rpm`)
sudo miru unwire-pam && sudo dnf remove miru miru-enroll

# NixOS: set `services.miru.enable = false;` in flake.nix and run `sudo nixos-rebuild switch`

# Source install (restores backed-up PAM & optional lock files; preserves templates unless --purge)
sudo ./packaging/uninstall.sh --user "$USER"
```

---

## Research Papers

- **ViT (Vision Transformer):** Dosovitskiy et al., *"An Image is Worth 16x16 Words: Transformers for Image Recognition at Scale"* (ICLR 2021) — [https://arxiv.org/abs/2010.11929](https://arxiv.org/abs/2010.11929)
- **ArcFace:** Deng et al., *"ArcFace: Additive Angular Margin Loss for Deep Face Recognition"* (CVPR 2019) — [https://arxiv.org/abs/1801.07698](https://arxiv.org/abs/1801.07698)
- **SCRFD:** Guo et al., *"Sample and Computation Redistribution for Efficient Face Detection"* (ICLR 2022) — [https://arxiv.org/abs/2105.04714](https://arxiv.org/abs/2105.04714)

## Security Posture & Limitations

- **RGB Class 2, not IR Class 3:** Without an infrared dot projector / depth camera (like Apple TrueDepth), no RGB webcam should be treated as equivalent to Class 3 hardware biometrics. Use Miru for convenient **lock-screen unlock**, while keeping password or fingerprint authentication for `sudo`, `polkit`, SSH keys, and password managers.
- **Model Weight Licenses:** All source code in this repository is **MIT licensed**, while downloaded ONNX model weights remain under their respective upstream licenses (see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)).

## License

MIT License — see [`LICENSE`](LICENSE) and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
