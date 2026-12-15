# Miru on Snapdragon `aarch64` Linux Laptops & Tablets (Experimental Tester Guide)

> **EXPERIMENTAL FEATURE NOTICE:**
> Snapdragon / `aarch64` Linux laptop and tablet support (including **Microsoft Surface Pro 12** running **Omarchy** / Arch Linux ARM `aarch64`) is **EXPERIMENTAL** in `v0.1.3`.
> Integrated MIPI/SoC cameras on Qualcomm Snapdragon platforms (`qcom-camss` + `libcamera` SoftISP / PipeWire) vary across kernel versions, device-tree bindings, and `libcamera` builds. USB/UVC webcams are also supported on `aarch64` as a fallback.

---

## 1. Omarchy (`aarch64`) on Surface Pro 12 — Quick Start

Release `v0.1.3` ships a prebuilt **`miru-bin-0.1.3-1-aarch64.pkg.tar.zst`** Arch Linux ARM (`aarch64`) package, so `install-miru.sh` installs directly via `pacman -U`, fetches & SHA-256-verifies the 7 ONNX models, starts `mirud.service`, and auto-wires `/etc/pam.d/omarchy-lock-password` via `miru setup-pam`.

### Step 1: Install MIPI Camera Runtime Dependencies

```bash
sudo pacman -S --needed libcamera libcamera-tools v4l-utils gst-plugin-libcamera
```

### Step 2: Install Miru `v0.1.3` (`miru-bin-0.1.3-1-aarch64.pkg.tar.zst`)

```bash
curl -fsSL https://github.com/Blizl/miru/releases/download/v0.1.3/install-miru.sh | bash
```

*(You can also use `https://github.com/Blizl/miru/releases/latest/download/install-miru.sh` once `v0.1.3` is latest, or pass `-s -- --version v0.1.3 --no-pam` if you want to test `miru bench` / `miru enroll` before wiring `/etc/pam.d/omarchy-lock-password`.)*

### Step 3: Verify Config, PAM Wiring & Daemon Health

```bash
cat /etc/miru/config.toml
cat /etc/pam.d/omarchy-lock-password
sudo systemctl status mirud.service --no-pager
miru status
```

Confirm:
- `ort_dylib_sha256 = "49852228a93995158b2a813d4df487d47a1b76b0eaa894507ef49e91b6d7954a"` in `/etc/miru/config.toml`
- `[camera]` uses `pin_mode = "platform"` (or `"auto"`) without bogus USB `vendor_id`/`product_id` pins (unless a USB/UVC webcam is attached)
- `/etc/pam.d/omarchy-lock-password` includes `pam_miru.so` (if you passed `--no-pam`, wire it anytime with `sudo miru setup-pam`)

If `cam -l` lists your Surface Pro 12 front MIPI sensor and you want to pin it explicitly in `/etc/miru/config.toml`, set:

```toml
[camera]
backend = "libcamera"     # or "auto"
pin_mode = "platform"
driver = "qcom-camss"
libcamera_id = "<exact-id-from-cam--l>"
```

Then restart `mirud.service`:

```bash
sudo systemctl restart mirud.service
```

### Step 4: Enroll & Test on the Omarchy Lock Screen

```bash
# 1. Enroll with the Qt 6 guided UI (or headless CLI: sudo miru enroll --user "$USER")
miru-enroll --user "$USER"

# 2. Verify live recognition against your enrolled template
miru verify --user "$USER"
```

Once `miru verify --user "$USER"` succeeds:
- Lock your screen in Omarchy and test face unlock on `/etc/pam.d/omarchy-lock-password` (typing your password always works immediately as a fallback).
- Optional companion Omarchy top-bar widget: install **[`omarchy-miru`](https://github.com/Blizl/omarchy-miru)** for live daemon status, attention-gate toggle, 1-click Test Scan, and 1-click Enroll.

> **USB/UVC Fallback:** If your Surface Pro 12 kernel does not yet expose a usable RGB stream on the internal MIPI sensor, plug in a standard USB/UVC webcam, re-run `sudo python3 /usr/share/miru/render_config.py --selection /usr/share/miru/selection.json --template /usr/share/miru/config.toml.template --models-dir /var/lib/miru/models --arch aarch64 --output /etc/miru/config.toml`, and run `sudo systemctl restart mirud.service`.

---

## 2. Other `aarch64` Distributions (Ubuntu/Debian, Fedora, NixOS)

### Ubuntu / Debian (`arm64`)

1. Install MIPI camera runtime dependencies:

   ```bash
   sudo apt-get update
   sudo apt-get install -y libcamera-tools gstreamer1.0-libcamera v4l-utils
   # Optional PipeWire fallback:
   sudo apt-get install -y gstreamer1.0-pipewire
   ```

2. Run the 1-line installer (or install `miru_0.1.3-1_arm64.deb` + `miru-enroll_0.1.3-1_arm64.deb` directly from release `v0.1.3`):

   ```bash
   curl -fsSL https://github.com/Blizl/miru/releases/download/v0.1.3/install-miru.sh | bash -s -- --version v0.1.3
   ```

   <details>
   <summary>Direct .deb download & manual install steps</summary>

   ```bash
   mkdir -p ~/miru-v0.1.3 && cd ~/miru-v0.1.3
   curl -fLO https://github.com/Blizl/miru/releases/download/v0.1.3/miru_0.1.3-1_arm64.deb
   curl -fLO https://github.com/Blizl/miru/releases/download/v0.1.3/miru-enroll_0.1.3-1_arm64.deb
   curl -fLO https://github.com/Blizl/miru/releases/download/v0.1.3/SHA256SUMS.txt
   sha256sum --ignore-missing -c SHA256SUMS.txt

   sudo apt-get update
   sudo apt-get install -y ./miru_0.1.3-1_arm64.deb
   sudo apt-get install -y ./miru-enroll_0.1.3-1_arm64.deb || true

   sudo /usr/share/miru/fetch-models.sh --dir /var/lib/miru/models
   sudo python3 /usr/share/miru/render_config.py \
     --selection /usr/share/miru/selection.json \
     --template /usr/share/miru/config.toml.template \
     --models-dir /var/lib/miru/models \
     --arch aarch64 \
     --output /etc/miru/config.toml
   sudo chmod 0644 /etc/miru/config.toml
   sudo systemctl enable --now mirud.service
   sudo miru setup-pam
   ```

   </details>

3. Enroll & verify: `miru-enroll --user "$USER"` (or `sudo miru enroll --user "$USER"`), then `miru verify --user "$USER"`.

### Fedora (`aarch64`)

1. Install MIPI camera runtime dependencies:

   ```bash
   sudo dnf install -y libcamera libcamera-tools gstreamer1-plugins-bad-free pipewire-gstreamer v4l-utils
   ```

2. Run the 1-line installer (or install `miru-0.1.3-1.aarch64.rpm` + `miru-enroll-0.1.3-1.aarch64.rpm` directly from release `v0.1.3`):

   ```bash
   curl -fsSL https://github.com/Blizl/miru/releases/download/v0.1.3/install-miru.sh | bash -s -- --version v0.1.3
   ```

   <details>
   <summary>Direct .rpm download & manual install steps</summary>

   ```bash
   mkdir -p ~/miru-v0.1.3 && cd ~/miru-v0.1.3
   curl -fLO https://github.com/Blizl/miru/releases/download/v0.1.3/miru-0.1.3-1.aarch64.rpm
   curl -fLO https://github.com/Blizl/miru/releases/download/v0.1.3/miru-enroll-0.1.3-1.aarch64.rpm
   curl -fLO https://github.com/Blizl/miru/releases/download/v0.1.3/SHA256SUMS.txt
   sha256sum --ignore-missing -c SHA256SUMS.txt

   sudo dnf install -y ./miru-0.1.3-1.aarch64.rpm
   sudo dnf install -y ./miru-enroll-0.1.3-1.aarch64.rpm || true

   sudo /usr/share/miru/fetch-models.sh --dir /var/lib/miru/models
   sudo python3 /usr/share/miru/render_config.py \
     --selection /usr/share/miru/selection.json \
     --template /usr/share/miru/config.toml.template \
     --models-dir /var/lib/miru/models \
     --arch aarch64 \
     --output /etc/miru/config.toml
   sudo chmod 0644 /etc/miru/config.toml
   sudo systemctl enable --now mirud.service
   sudo miru setup-pam
   ```

   </details>

3. Enroll & verify: `miru-enroll --user "$USER"` (or `sudo miru enroll --user "$USER"`), then `miru verify --user "$USER"`.

### NixOS (`aarch64-linux`)

Use `system = "aarch64-linux";` in your system flake (optionally adding `pkgs.libcamera`, `pkgs.v4l-utils`, and `pkgs.gst_all_1.gst-plugins-bad` to `environment.systemPackages`):

```nix
{
  inputs.miru.url = "github:Blizl/miru/v0.1.3";

  outputs = { nixpkgs, miru, ... }: {
    nixosConfigurations.<host> = nixpkgs.lib.nixosSystem {
      system = "aarch64-linux";
      modules = [
        miru.nixosModules.miru
        {
          services.miru = {
            enable = true;
            enableGui = true;
            # Optional explicit MIPI/platform camera pinning:
            # camera = {
            #   backend = "auto";      # "auto" | "v4l2" | "libcamera" | "pipewire"
            #   pinMode = "platform";  # "auto" | "usb" | "platform"
            #   driver = "qcom-camss";
            #   libcameraId = "/base/soc@0/...";
            # };
          };
        }
      ];
    };
  };
}
```

Then rebuild and fetch models:

```bash
sudo nixos-rebuild switch --flake .#<host>
sudo /run/current-system/sw/share/miru/fetch-models.sh --dir /var/lib/miru/models
miru-enroll --user "$USER"
```

### Arch Linux ARM (`aarch64`) Source Build Fallback

If you want to build `miru-bin` locally from source on Arch ARM / Omarchy `aarch64`:

```bash
git clone https://github.com/Blizl/miru.git && cd miru
git checkout v0.1.3

mkdir -p .cache/ort
curl -fsSL "https://files.pythonhosted.org/packages/4a/8f/1e43fb994513c7c7a9c6965272ef89d963c1bd4080993a6267bf913701d1/onnxruntime-1.32.0-cp312-cp312-manylinux_2_28_aarch64.whl" -o /tmp/ort-aarch64.whl
echo "e36c187006e7a7c8b8d6d57f1a209dd63f52430dca6c282b177718ad6b841054  /tmp/ort-aarch64.whl" | sha256sum -c -
python3 -c 'import zipfile, pathlib, shutil; z=zipfile.ZipFile("/tmp/ort-aarch64.whl"); [shutil.copyfileobj(z.open(m), open(pathlib.Path(".cache/ort")/pathlib.Path(m).name, "wb")) for m in z.namelist() if m.startswith("onnxruntime/capi/libonnxruntime") and ".so" in m]'

./packaging/arch/build-pkg.sh --arch aarch64
sudo pacman -U dist/miru-bin-0.1.3-1-aarch64.pkg.tar.zst
```

---

## 3. Single-Command Diagnostic Log Collection

Run the command below **as your normal desktop user** (do **not** run the whole command inside `sudo su` — `sudo` is invoked only on privileged subcommands like `dmesg`, `journalctl`, and `miru bench` so `~` / `$HOME` stays your user's home directory).

It writes a single report to `~/miru-diag-<hostname>-<timestamp>.txt` and **never** reads `/etc/miru/master.key` or `/var/lib/miru/templates/*.bin`.

```bash
(
  set +e
  OUT="$HOME/miru-diag-$(uname -n)-$(date +%Y%m%d-%H%M%S).txt"
  exec > >(tee "$OUT") 2>&1
  sec() { printf '\n==================== %s ====================\n' "$1"; }

  sec "META & SESSION"
  date -Is
  echo "User: $(id)"
  echo "Output: $OUT"
  echo "XDG_CURRENT_DESKTOP=${XDG_CURRENT_DESKTOP:-} XDG_SESSION_TYPE=${XDG_SESSION_TYPE:-} WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-}"

  sec "OS / KERNEL / ARCH / MODEL"
  uname -a
  [ -r /etc/os-release ] && cat /etc/os-release
  if [ -r /proc/device-tree/model ]; then
    printf 'DT Model: '
    tr -d '\0' < /proc/device-tree/model
    printf '\n'
  fi
  if [ -d /sys/class/dmi/id ]; then
    for f in sys_vendor product_name product_version product_family board_vendor board_name bios_vendor bios_version; do
      [ -r "/sys/class/dmi/id/$f" ] && printf 'DMI %s: %s\n' "$f" "$(cat "/sys/class/dmi/id/$f" 2>/dev/null)"
    done
  fi

  sec "KERNEL MODULES (CAMERA/MEDIA)"
  lsmod | grep -iE 'camss|qcom|ov|hi|hm|uvc|video|media|v4l2|ipu' || echo "(no matching modules)"

  sec "DMESG (CAMERA/MEDIA)"
  sudo dmesg | grep -iE 'camss|qcom|ov|hi|hm|video|media|uvc|ipu|libcamera' || echo "(no matching dmesg lines)"

  sec "USB DEVICES (lsusb)"
  if command -v lsusb >/dev/null 2>&1; then lsusb; else echo "(lsusb not installed)"; fi

  sec "V4L2 DEVICES (v4l2-ctl --list-devices)"
  if command -v v4l2-ctl >/dev/null 2>&1; then v4l2-ctl --list-devices; else echo "(v4l2-ctl not installed)"; fi

  sec "SYSFS /sys/class/video4linux/video*"
  for v in /sys/class/video4linux/video*; do
    [ -e "$v" ] || continue
    echo "--- $v ---"
    printf 'name: %s\n' "$(cat "$v/name" 2>/dev/null)"
    printf 'dev: %s\n' "$(cat "$v/dev" 2>/dev/null)"
    printf 'index: %s\n' "$(cat "$v/index" 2>/dev/null)"
    if [ -e "$v/device" ]; then
      res="$(readlink -f "$v/device" 2>/dev/null)"
      echo "device -> $res"
      [ -r "$v/device/uevent" ] && cat "$v/device/uevent"
      cur="$res"
      for _ in 1 2 3 4 5 6; do
        if [ -r "$cur/idVendor" ] && [ -r "$cur/idProduct" ]; then
          printf 'USB idVendor=%s idProduct=%s\n' "$(cat "$cur/idVendor" 2>/dev/null)" "$(cat "$cur/idProduct" 2>/dev/null)"
          break
        fi
        [ "$cur" = "/" ] && break
        cur="$(dirname "$cur")"
      done
    fi
  done

  sec "MEDIA TOPOLOGY (media-ctl -p)"
  if command -v media-ctl >/dev/null 2>&1; then
    for m in /dev/media*; do
      [ -e "$m" ] || continue
      echo "--- $m ---"
      media-ctl -d "$m" -p || true
    done
  else
    echo "(media-ctl not installed)"
  fi

  sec "LIBCAMERA (cam -l)"
  if command -v cam >/dev/null 2>&1; then cam -l; else echo "(cam not installed)"; fi

  sec "PIPEWIRE VIDEO SOURCES (pw-dump)"
  if command -v pw-dump >/dev/null 2>&1; then
    if command -v python3 >/dev/null 2>&1; then
      pw-dump | python3 -c '
import json, sys
try:
    objs = json.load(sys.stdin)
except Exception as e:
    print(f"(pw-dump parse failed: {e})")
    sys.exit(0)
for o in objs:
    if o.get("type") == "PipeWire:Interface:Node":
        props = (o.get("info") or {}).get("props") or {}
        if "Video" in str(props.get("media.class", "")):
            print(json.dumps({"id": o.get("id"), "props": props}, indent=2))
'
    else
      pw-dump | grep -i -C 3 'Video/Source' || true
    fi
  else
    echo "(pw-dump not installed)"
  fi

  sec "DEVICE NODE PERMISSIONS"
  ls -la /dev/video* /dev/media* /dev/v4l-subdev* /dev/dma_heap/* /dev/udmabuf 2>&1 || true

  sec "PACKAGE VERSIONS (ARCH / DEB / RPM)"
  if command -v pacman >/dev/null 2>&1; then
    pacman -Qi miru-bin libcamera libcamera-tools v4l-utils gst-plugin-libcamera pipewire wireplumber 2>/dev/null || true
  fi
  dpkg-query -W -f='${Package} ${Version}\n' miru miru-enroll 2>/dev/null || true
  rpm -q miru miru-enroll 2>/dev/null || true

  sec "MIRU INSTALLATION, PAM & CONFIG"
  command -v miru mirud miru-enroll 2>&1 || true
  ls -la /usr/lib/security/pam_miru.so /usr/lib64/security/pam_miru.so /usr/lib/aarch64-linux-gnu/security/pam_miru.so 2>&1 || true
  if [ -r /etc/pam.d/omarchy-lock-password ]; then
    echo "--- /etc/pam.d/omarchy-lock-password ---"
    cat /etc/pam.d/omarchy-lock-password
  fi
  if [ -r /etc/miru/config.toml ]; then
    echo "--- /etc/miru/config.toml ---"
    cat /etc/miru/config.toml
  else
    echo "(/etc/miru/config.toml missing or unreadable)"
  fi
  ls -la /usr/lib/miru/ 2>&1 || true
  sha256sum /usr/lib/miru/libonnxruntime.so* 2>&1 || true
  ls -la /var/lib/miru/models 2>&1 || true

  sec "MIRUD SERVICE & STATUS"
  systemctl status mirud.service --no-pager 2>&1 || true
  miru status --json 2>&1 || miru status 2>&1 || true

  sec "MIRUD JOURNAL (LAST 200 LINES)"
  sudo journalctl -u mirud.service -n 200 --no-pager || true

  sec "MIRU BENCH SMOKE TEST (OPTIONAL, 5 FRAMES)"
  if command -v miru >/dev/null 2>&1; then
    sudo timeout 10 miru bench --frames 5 || echo "(miru bench failed or timed out)"
  fi

  printf '\nSaved diagnostic log to: %s\n' "$OUT"
)
```

Share the generated `~/miru-diag-*.txt` file when reporting Snapdragon / Surface Pro 11/12 test results.

---

## 5. Known Hardware Notes & Troubleshooting (Surface Pro 11 / Snapdragon X Elite `x1e80100`)

### 5.1 SoftISP DMA-Heap / CMA Allocation Failure (`cma: alloc failed`)

On Surface Pro 11 (`x1e80100`) and similar high-resolution MIPI sensors (e.g., `imx681` at `3840×2640`), libcamera's SoftISP allocates ~30–40 MiB per buffer and can exhaust the device tree's default `128 MiB` CMA region with:

```text
DmaBufAllocator: dma-heap allocation failure
kernel: cma: alloc failed, req-size: 7500/9900 pages
```

**Fix (kernel command line):**

> **Warning:** A plain `cma=512M` kernel parameter can **fail to reserve** below 4 GiB due to memory fragmentation on `x1e80100`, leaving the system with **`CmaTotal: 0 kB`** (no CMA at all).

Place the CMA pool above 4 GiB instead (adjust range to match your RAM size; verified on 32 GB Surface Pro 11):

```text
cma=512M@34G-64G
```

After rebooting, confirm `grep Cma /proc/meminfo` shows `CmaTotal: 524288 kB` and `cam -l` / `miru bench` capture cleanly.

### 5.2 PipeWire Fallback & `mirud.service` Sandboxing

`mirud.service` runs as `root` with `ProtectHome=true`, which hides `/run/user/<uid>/pipewire-0`. On MIPI/Snapdragon hosts, **prefer the `libcamera` backend** by installing `libcamera`, `libcamera-tools` (provides `cam`), and `gst-plugin-libcamera` (or `gstreamer1.0-libcamera`). If you explicitly want the PipeWire backend instead, you must add a systemd drop-in overriding `ProtectHome=false` and granting access to your user's `/run/user/<uid>` socket.

### 5.3 Omarchy 4.x Quickshell Lock (`omarchy-shell`)

On Omarchy 4.x (Quickshell lock screen rather than Hyprlock):
- `/etc/pam.d/omarchy-lock-password` is only started by `omarchy-shell` **after** a non-empty password is submitted, so wiring `pam_miru.so` there alone will not auto-scan on wake.
- `omarchy-shell` only auto-starts `/etc/pam.d/omarchy-lock-fingerprint` on lock/wake (and only when `fprintd-list "$USER"` reports an enrolled finger).
- Miru `v0.2.2+` includes `omarchy-lock-fingerprint` in `allowed_user_services` by default so `sudo miru setup-pam --service omarchy-lock-fingerprint` works without manual config edits, and automatically backs off on rapid repeated lock-screen scan failures. For native wake-on-face UX on Omarchy 4.x, pair Miru with the companion [`omarchy-miru`](https://github.com/Blizl/omarchy-miru) integration.

---

## 6. Experimental IR Camera Testing Checklist (Surface Pro 11 / IR Laptops)

Miru defaults to `modality = "auto"` on fresh installs: it automatically uses an IR camera (**Experimental**) when detected, runs our dedicated `convnext_tiny_ir_liveness.onnx` IR anti-spoofing model (`~14 ms` CPU), and safely falls back to RGB if no IR sensor is found or if the IR emitter is off.

Run this 5-minute check on your Surface Pro 11 (or any Linux laptop with an IR camera):

```bash
# 1. Check whether Miru detected your IR sensor
miru status
miru status --json

# 2. Enroll using your active sensor (GUI or CLI)
miru-enroll --user "$USER"

# 3. Verify live unlock (try normal room lighting AND a dark room)
miru verify --user "$USER"

# 4. Spoof check: hold up a phone photo/video of yourself (and a printed photo if handy)
miru verify --user "$USER"

# 5. Toggle Experimental IR off and back on (no sudo required)
miru ir off
miru status
miru ir on
miru status
```

### What to report back
- Output of `miru status --json` (especially `camera_modality`, `ir_available`, `ir_emitter_off`, `template_modality`).
- Output of `cam -l` and `v4l2-ctl --list-devices` if `ir_available` is `false` when your device has an IR sensor.
- Whether dark-room unlock and phone-replay rejection succeeded, and whether `ocec_m` eyes-open passed smoothly (if eyes-open misses in dark IR, test `miru attention off` and mention it!).
- If the IR sensor returns pitch-black frames (`ir_emitter_off: true`), Miru automatically falls back to RGB; check whether `linux-enable-ir-emitter` or kernel/PMIC IR LED control is needed for your hardware and share `~/miru-diag-*.txt` from Section 3.
