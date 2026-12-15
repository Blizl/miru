{ config, lib, pkgs, ... }:

let
  cfg = config.services.miru;

  nixOptsJson = builtins.toJSON {
    modelsDir = cfg.modelsDir;
    device = cfg.camera.device;
    backend = cfg.camera.backend;
    pinMode = cfg.camera.pinMode;
    driver = cfg.camera.driver;
    sysfsPath = cfg.camera.sysfsPath;
    libcameraId = cfg.camera.libcameraId;
    vendorId = cfg.camera.vendorId;
    productId = cfg.camera.productId;
    serial = cfg.camera.serial;
    modality = cfg.camera.modality;
    width = cfg.camera.width;
    height = cfg.camera.height;
    fps = cfg.camera.fps;
    rejectV4l2loopback = cfg.camera.rejectV4l2loopback;
    requireAttention = cfg.requireAttention;
    flashMode = cfg.flashMode;
    ortDylibPath = "${cfg.onnxruntimePackage}/lib/libonnxruntime.so";
  };

  generatedConfig = pkgs.runCommand "miru-config.toml" {
    nativeBuildInputs = [ pkgs.python3 pkgs.coreutils ];
    MIRU_NIX_OPTS = nixOptsJson;
  } ''
    ort_target="$(readlink -f "${cfg.onnxruntimePackage}/lib/libonnxruntime.so")"
    ort_sha="$(sha256sum "$ort_target" | awk '{print $1}')"

    python3 ${./render-nix-config.py} "${cfg.package}/share/miru/selection.json" "$ort_sha" "$out"
  '';
in
{
  options.services.miru = {
    enable = lib.mkEnableOption "Miru root-isolated face unlock daemon and PAM integration (aarch64-linux laptops/tablets experimental)";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The miru package providing mirud, miru CLI, and pam_miru.so.";
    };

    onnxruntimePackage = lib.mkOption {
      type = lib.types.package;
      description = "ONNX Runtime package providing lib/libonnxruntime.so (>= 1.24.0).";
    };

    enrollPackage = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = null;
      description = "Optional miru-enroll Qt Quick GUI package.";
    };

    enableGui = lib.mkEnableOption "miru-enroll Qt Quick enrollment application";

    pamServices = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "gdm-password" "hyprlock" "swaylock" "sddm" "kde" ];
      description = "PAM service names to configure with pam_miru.so.";
    };

    camera = {
      device = lib.mkOption {
        type = lib.types.str;
        default = "/dev/video0";
        description = "V4L2 video device node.";
      };
      backend = lib.mkOption {
        type = lib.types.nullOr (lib.types.enum [ "auto" "v4l2" "libcamera" "pipewire" ]);
        default = null;
        description = "Optional camera capture backend override (auto, v4l2, libcamera, or pipewire).";
      };
      pinMode = lib.mkOption {
        type = lib.types.nullOr (lib.types.enum [ "auto" "usb" "platform" ]);
        default = null;
        description = "Optional camera hardware pinning mode (auto, usb, or platform for MIPI/SoC cameras on experimental aarch64 systems).";
      };
      driver = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional kernel/camera driver pin (e.g. uvcvideo, qcom-camss, libcamera).";
      };
      sysfsPath = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional canonicalized hardware sysfs path pin.";
      };
      libcameraId = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional exact libcamera camera ID (experimental on Snapdragon / aarch64 laptops and tablets).";
      };
      vendorId = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional USB idVendor pin (4 hex digits).";
      };
      productId = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional USB idProduct pin (4 hex digits).";
      };
      serial = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional USB serial pin.";
      };
      modality = lib.mkOption {
        type = lib.types.enum [ "rgb" "ir" "auto" ];
        default = "auto";
        description = "Camera sensor modality (auto default: uses Experimental IR when detected with safe RGB fallback; or explicit rgb / ir).";
      };
      width = lib.mkOption {
        type = lib.types.int;
        default = 640;
      };
      height = lib.mkOption {
        type = lib.types.int;
        default = 480;
      };
      fps = lib.mkOption {
        type = lib.types.int;
        default = 30;
      };
      rejectV4l2loopback = lib.mkOption {
        type = lib.types.bool;
        default = true;
      };
    };

    modelsDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/miru/models";
      description = "Directory containing SHA-256 verified ONNX models.";
    };

    requireAttention = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Require eyes-open attention gate before unlocking.";
    };

    flashMode = lib.mkOption {
      type = lib.types.enum [ "off" "auto" "required" ];
      default = "off";
      description = "Active display-flash anti-spoofing mode.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages =
      [ cfg.package ]
      ++ lib.optional (cfg.enableGui && cfg.enrollPackage != null) cfg.enrollPackage;

    environment.etc."miru/config.toml".source = generatedConfig;

    system.activationScripts.miruSetup = {
      text = ''
        ${pkgs.coreutils}/bin/install -d -m 0755 /etc/miru /var/lib/miru /var/lib/miru/models /var/lib/miru/prefs /run/miru
        ${pkgs.coreutils}/bin/install -d -m 0700 /etc/miru/backup /var/lib/miru/templates
        if [ ! -e /etc/miru/master.key ] && [ ! -e /var/lib/miru/master.key.tpm2 ]; then
          tmp_key="$(${pkgs.coreutils}/bin/mktemp /etc/miru/master.key.tmp.XXXXXX)"
          ${pkgs.coreutils}/bin/dd if=/dev/urandom of="$tmp_key" bs=32 count=1 status=none
          ${pkgs.coreutils}/bin/chmod 0400 "$tmp_key"
          ${pkgs.coreutils}/bin/mv -n "$tmp_key" /etc/miru/master.key
          ${pkgs.coreutils}/bin/rm -f "$tmp_key"
        fi
        if [ -f /etc/miru/master.key ] && [ -e /dev/tpmrm0 ]; then
          if ! ${cfg.package}/bin/miru --config ${generatedConfig} migrate-tpm-key >/dev/null 2>&1; then
            echo "[miru] TPM 2.0 key migration skipped or failed; preserving /etc/miru/master.key" >&2
          fi
        fi
      '';
    };

    security.pam.services = lib.genAttrs cfg.pamServices (_svc: {
      rules.auth.miru = {
        enable = true;
        control = "sufficient";
        modulePath = "${cfg.package}/lib/security/pam_miru.so";
        # Run before both `auth substack login` (10100, used by gdm-password) and `pam_unix` (11500).
        order = 10050;
      };
    });

    systemd.services.mirud = {
      description = "Miru Root Biometric Face Authentication Daemon";
      wantedBy = [ "multi-user.target" ];
      after = [ "systemd-udev-settle.service" "local-fs.target" ];
      wants = [ "systemd-udev-settle.service" ];

      environment = {
        ORT_DYLIB_PATH = "${cfg.onnxruntimePackage}/lib/libonnxruntime.so";
        LD_LIBRARY_PATH = "${cfg.onnxruntimePackage}/lib";
        MESA_SHADER_CACHE_DISABLE = "true";
      };

      serviceConfig = {
        Type = "notify";
        NotifyAccess = "main";
        Slice = "miru.slice";
        User = "root";
        Group = "root";
        ExecStart = "${cfg.package}/bin/mirud --config /etc/miru/config.toml";
        Restart = "on-failure";
        RestartSec = 2;
        TimeoutStopSec = 5;

        RuntimeDirectory = "miru";
        RuntimeDirectoryMode = "0755";
        StateDirectory = "miru";
        StateDirectoryMode = "0755";

        SupplementaryGroups = [ "video" "render" ];
        DevicePolicy = "closed";
        DeviceAllow = [
          "char-video4linux rw"
          "char-media rw"
          "char-dma_heap rw"
          "/dev/udmabuf rw"
          "char-drm rw"
          "char-accel rw"
          "/dev/tpmrm0 rw"
          "/dev/urandom r"
        ];

        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        ReadWritePaths = [ "/var/lib/miru" "/run/miru" ];
        ReadOnlyPaths = [ "/etc/miru" "/sys" ];
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        ProtectHostname = true;
        ProtectClock = true;
        RestrictAddressFamilies = [ "AF_UNIX" "AF_NETLINK" ];
        RestrictNamespaces = true;
        LockPersonality = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
        MemoryDenyWriteExecute = false;
      };
    };
  };
}
