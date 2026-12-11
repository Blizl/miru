# Miru (見る)

**[Website & Benchmarks](https://blizl.github.io/miru/)** · **[Releases (`miru-bin`)](https://github.com/Blizl/miru/releases/latest)** · **[Model Pack (`models-v1`)](https://github.com/Blizl/miru/releases/tag/models-v1)** · **[Omarchy Bar Plugin (`omarchy-miru`)](https://github.com/Blizl/omarchy-miru)**

Fast, hardened, fully offline **RGB face unlock for Linux**, engineered and benchmarked to **Android Biometric Class 2 (Weak)** standards for laptops and desktops without infrared (IR) cameras.

Works standalone on any Linux desktop via standard PAM (**Omarchy**, **Hyprlock**, **Swaylock**, **GDM**, **SDDM**, **KDE**) with a 1-line prebuilt **`miru-bin`** Arch package installer, an optional companion Omarchy bar widget (**`omarchy-miru`**), and an optional lock-screen scan indicator over `/run/miru/ui.sock`.

Built in Rust (`mirud`, `miru`, `pam_miru.so`) with a native Qt 6 / QML guided enrollment app (`miru-enroll`) and reproducible ISO/IEC 30107-3 & 500k-impostor benchmarks.

---

## Highlights

- **Class 2 Identity Security (`FAR <= 1/50,000`):** Uses `SCRFD-2.5G` + `ArcFace w600k_r50` with multi-angle L2-normalized centroid matching (`tau = 0.42`) and a 2-frame quorum—passing `FAR <= 2.0e-5` (95% Clopper-Pearson upper bound) across LFW, AgeDB-30, and CFP-FP.
- **Real Multi-Model RGB Anti-Spoofing (`APCER < 20%`):** Default 4-model logit-fused Presentation Attack Detection (`0.25 MiniFASNetV2 + 0.25 MiniFASNetV1SE + 0.35 ViT-Base + 0.15 MobileViTv2 @ 3.5`) blocking printed photos, phone/tablet screen replays, and 3D masks on standard RGB webcams—without blinding screen flashes. **ViT** stands for **Vision Transformer** ([Dosovitskiy et al., ICLR 2021 — arXiv:2010.11929](https://arxiv.org/abs/2010.11929)).
- **Blink-Tolerant Eyes-Open & Attention Gate (`ocec_m.onnx` + 5-Landmark Head Pose):** Verifies you are actually looking at the screen with both eyes open (`1.69 MB` `ocec_m.onnx` on `1–2` threads with `allow_spinning = false` + geometric yaw/pitch/roll check from `SCRFD-2.5G` landmarks). Closed-eye or blinking frames simply keep scanning instead of failing fast or burning lockout strikes, and `require_attention` can be toggled anytime via `miru attention on|off` or `omarchy-miru`.
- **Optional Lock-Screen Scan Indicator (`/run/miru/ui.sock`):** Streams live scan states (`scanning` / `eyes_closed` / `look_at_screen` / `unlocked` / `failed`) via `miru watch-ui`, native `chromeos-lock` captions, or the opt-in `miru-indicator` QML overlay (`--with-lock-indicator`).
- **Hardened Root Architecture:** Sandboxed root systemd daemon (`RestrictAddressFamilies=AF_UNIX` / zero network, `ProtectSystem=strict`, `DevicePolicy=closed`), USB `sysfs` camera pinning (`v4l2loopback` virtual cameras rejected), mandatory SHA-256 verification of all 7 ONNX models + ONNX Runtime library, ChaCha20-Poly1305 AEAD encrypted templates (`0400` root key), `SO_PEERCRED` socket ACLs, and 5-strike 300 s lockout.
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
         Pinned V4L2 Camera                ONNX Runtime (SHA-256 pinned, 7 models)
    (USB VID/PID/serial verified,   SCRFD-2.5G -> [w600k_r50 + ocec_m || 4-model ViT PAD]
     v4l2loopback rejected, LED off)       ChaCha20-Poly1305 templates (/var/lib/miru)
```

### Two-System Ecosystem

1. **Core Linux Engine (this repo — `miru`):** Works on any Linux distro via PAM (`omarchy-lock-password`, `hyprlock`, `swaylock`, `gdm-password`, `sddm`, `kde`). No desktop plugin required.
2. **Optional Omarchy Bar Plugin (`omarchy-miru`):** Native Omarchy top-bar status widget & panel showing daemon health, enrolled status, last scan verdict, attention-gate toggle (`require_attention`), 1-click **Test Scan**, and 1-click **Enroll / Re-enroll**.

---

## Installing & Building

Users don't need to pick models manually—the installer ships with one vetted, SHA-256-pinned 7-model pack (`SCRFD-2.5G` + `ArcFace w600k_r50` + `MiniFASNetV2/V1SE` + `ViT-Base` + `MobileViTv2` + `OCEC-M`, ~521 MB total) downloaded and verified automatically during install.

### Option 1: Prebuilt `miru-bin` Arch / Omarchy 1-Line Install (Recommended)

Downloads the SHA-256-verified `miru-bin` `.pkg.tar.zst` package from GitHub Releases, installs via `pacman -U`, fetches & verifies the 7 ONNX models, pins your USB webcam, starts `mirud.service`, and wires PAM:

```bash
curl -fsSL https://github.com/Blizl/miru/releases/latest/download/install-miru.sh | bash
miru-enroll --user "$USER"
```

### Option 2: Build from Source (Any Linux Distro)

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
- `--pam-service hyprlock` (target a specific `/etc/pam.d/<service>` such as `hyprlock`, `swaylock`, `gdm-password`, `sddm`, `kde`)
- `--with-lock-indicator` (install opt-in `/usr/bin/miru-indicator` QML overlay driven by `miru watch-ui` over `/run/miru/ui.sock`)

> **Maintainer note (hosting the default model pack on GitHub Releases):**
> ```bash
> ./packaging/fetch-models.sh --bundle-release ./dist-models
> gh release create models-v1 ./dist-models/* --title "Miru Default Model Pack (v1)"
> ```
> `packaging/fetch-models.sh` auto-detects `origin` (`https://github.com/<owner>/<repo>/releases/download/models-v1`) and supports upstream fallback for `ocec_m.onnx` with mandatory SHA-256 verification so end users never need PyTorch to install.

### Uninstall

```bash
# Arch package (`miru-bin`)
sudo pacman -Rns miru-bin

# Or source install (restores backed-up PAM & optional lock files; preserves templates unless --purge)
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
