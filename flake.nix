{
  description = "Miru: Class-2 RGB face unlock for Linux";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      lib = pkgs.lib;

      srcFiltered = lib.cleanSourceWith {
        src = ./.;
        filter = path: type:
          let
            rel = lib.removePrefix (toString ./. + "/") (toString path);
          in
          !(
            rel == "target" || lib.hasPrefix "target/" rel
            || rel == "dist" || lib.hasPrefix "dist/" rel
            || rel == "models" || lib.hasPrefix "models/" rel
            || rel == "dist-models" || lib.hasPrefix "dist-models/" rel
            || rel == "onboarding/build" || lib.hasPrefix "onboarding/build/" rel
            || rel == "benchmarks/.venv" || lib.hasPrefix "benchmarks/.venv/" rel
            || rel == "benchmarks/assets" || lib.hasPrefix "benchmarks/assets/" rel
            || rel == "benchmarks/results/cache" || lib.hasPrefix "benchmarks/results/cache/" rel
            || rel == ".cache" || lib.hasPrefix ".cache/" rel
            || rel == ".git" || lib.hasPrefix ".git/" rel
          );
      };

      onnxruntimePkg =
        if lib.versionAtLeast pkgs.onnxruntime.version "1.24.0" then
          pkgs.onnxruntime
        else
          pkgs.stdenv.mkDerivation {
            pname = "onnxruntime-bin";
            version = "1.32.0";
            src = pkgs.fetchurl {
              url = "https://files.pythonhosted.org/packages/a3/81/55845186c20cba59f614991f4065dea148e48eeb9749893768c85ce64327/onnxruntime-1.32.0-cp312-cp312-manylinux_2_28_x86_64.whl";
              sha256 = "99e1074c4b2197accd5073052a465361be17b89c093b8ffb6e6bd8f986c52df8";
            };
            nativeBuildInputs = [ pkgs.unzip pkgs.autoPatchelfHook ];
            buildInputs = [ pkgs.stdenv.cc.cc.lib ];
            dontUnpack = true;
            installPhase = ''
              runHook preInstall
              mkdir -p "$out/lib" work
              unzip -q "$src" 'onnxruntime/capi/libonnxruntime*.so*' -d work
              install -Dm0755 work/onnxruntime/capi/libonnxruntime.so.1.32.0 "$out/lib/libonnxruntime.so.1.32.0"
              if [ -f work/onnxruntime/capi/libonnxruntime_providers_shared.so ]; then
                install -Dm0755 work/onnxruntime/capi/libonnxruntime_providers_shared.so "$out/lib/libonnxruntime_providers_shared.so"
              fi
              ln -sf libonnxruntime.so.1.32.0 "$out/lib/libonnxruntime.so"
              runHook postInstall
            '';
            meta = with lib; {
              description = "ONNX Runtime 1.32.0 dynamic library for Miru";
              platforms = [ "x86_64-linux" ];
            };
          };

      mkMiruPackage = { withTestCamera ? false }:
        pkgs.rustPlatform.buildRustPackage {
          pname = if withTestCamera then "miru-test" else "miru";
          version = "0.1.2";
          src = srcFiltered;
          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = [ pkgs.pkg-config ] ++ lib.optionals withTestCamera [ pkgs.gcc ];
          buildInputs = [ pkgs.linux-pam pkgs.libjpeg_turbo ];

          cargoBuildFlags =
            [ "--workspace" ]
            ++ lib.optionals withTestCamera [ "--features" "face-daemon/test-camera,face-core/test-camera" ];

          doCheck = !withTestCamera;
          cargoTestFlags = [ "--workspace" "--lib" ];

          postInstall = ''
            mkdir -p "$out/lib/security" "$out/bin"
            for cand in \
              "target/${pkgs.stdenv.hostPlatform.rust.rustcTargetSpec}/release/libpam_miru.so" \
              "target/release/libpam_miru.so"; do
              if [ -f "$cand" ]; then
                install -Dm0755 "$cand" "$out/lib/security/pam_miru.so"
                break
              fi
            done
            test -f "$out/lib/security/pam_miru.so"

            install -Dm0644 benchmarks/selection.json "$out/share/miru/selection.json"
            install -Dm0644 packaging/config/config.toml.template "$out/share/miru/config.toml.template"
            install -Dm0755 packaging/config/render_config.py "$out/share/miru/render_config.py"
            install -Dm0755 packaging/fetch-models.sh "$out/share/miru/fetch-models.sh"
            install -Dm0755 packaging/switch-engine.sh "$out/share/miru/switch-engine.sh"
            install -Dm0644 packaging/hypr/miru-lid.conf "$out/share/miru/miru-lid.conf"
            install -Dm0644 packaging/pam/omarchy-lock-password "$out/share/miru/pam/omarchy-lock-password"
            for fname in FaceUnlockModel.js LockView.qml Service.qml; do
              install -Dm0644 "packaging/chromeos-lock/$fname" "$out/share/miru/chromeos-lock/$fname"
            done
            install -Dm0644 packaging/indicator/miru-indicator.qml "$out/share/miru/indicator/miru-indicator.qml"
            install -Dm0755 packaging/indicator/miru-indicator "$out/share/miru/indicator/miru-indicator"
            ln -sf "$out/share/miru/indicator/miru-indicator" "$out/bin/miru-indicator"

            install -Dm0644 packaging/systemd/mirud.service "$out/lib/systemd/system/mirud.service"
            install -Dm0755 packaging/systemd/miru-resume.sh "$out/lib/systemd/system-sleep/miru-prewarm"
          '' + lib.optionalString withTestCamera ''
            gcc -O2 -Wall -Wextra -Werror crates/face-pam/c_harness/pam_harness.c -o "$out/bin/pam_harness" -lpam
          '';

          meta = with lib; {
            description = "Class-2 RGB face unlock daemon, CLI, and PAM module";
            license = licenses.mit;
            platforms = [ "x86_64-linux" ];
          };
        };

      miruPkg = mkMiruPackage { withTestCamera = false; };
      miruTestPkg = mkMiruPackage { withTestCamera = true; };

      miruEnrollPkg = pkgs.stdenv.mkDerivation {
        pname = "miru-enroll";
        version = "0.1.2";
        src = ./onboarding;
        nativeBuildInputs = [ pkgs.cmake pkgs.qt6.wrapQtAppsHook ];
        buildInputs = [ pkgs.qt6.qtbase pkgs.qt6.qtdeclarative ];
        installPhase = ''
          runHook preInstall
          install -Dm0755 miru-enroll "$out/bin/miru-enroll"
          runHook postInstall
        '';
        meta = with lib; {
          description = "Qt Quick face enrollment GUI for Miru";
          license = licenses.mit;
          platforms = [ "x86_64-linux" ];
        };
      };

      miruModule = { lib, ... }: {
        imports = [ ./packaging/nix/module.nix ];
        services.miru = {
          package = lib.mkDefault self.packages.${system}.miru;
          onnxruntimePackage = lib.mkDefault self.packages.${system}.onnxruntime;
          enrollPackage = lib.mkDefault self.packages.${system}.miru-enroll;
        };
      };
    in
    {
      packages.${system} = {
        default = miruPkg;
        miru = miruPkg;
        miru-test = miruTestPkg;
        miru-enroll = miruEnrollPkg;
        onnxruntime = onnxruntimePkg;
      };

      devShells.${system}.default = pkgs.mkShell {
        packages = [
          pkgs.rustc
          pkgs.cargo
          pkgs.pkg-config
          pkgs.gcc
          pkgs.linux-pam
          pkgs.libjpeg_turbo
          pkgs.python3
          pkgs.cmake
        ];
      };

      nixosModules = {
        default = miruModule;
        miru = miruModule;
      };

      checks.${system} = {
        miru = miruPkg;
        nixos-module =
          let
            eval = nixpkgs.lib.nixosSystem {
              inherit system;
              modules = [
                self.nixosModules.miru
                ({ ... }: {
                  boot.loader.grub.enable = false;
                  fileSystems."/" = {
                    device = "nodev";
                    fsType = "tmpfs";
                  };
                  system.stateVersion = "25.05";
                  services.miru = {
                    enable = true;
                    pamServices = [ "gdm-password" "sudo" ];
                  };
                })
              ];
            };
            cfgSource = eval.config.environment.etc."miru/config.toml".source;
            pamRule = eval.config.security.pam.services.gdm-password.rules.auth.miru;
            mirudService = eval.config.systemd.services.mirud;
            svc = mirudService.serviceConfig;
            setupScript = eval.config.system.activationScripts.miruSetup.text;
            setupScriptFile = pkgs.writeText "miru-setup.sh" setupScript;
          in
          assert pamRule.enable;
          assert pamRule.control == "sufficient";
          assert pamRule.order == 10050;
          assert svc.User == "root";
          assert svc.Slice == "miru.slice";
          assert svc.RuntimeDirectory == "miru";
          assert svc.StateDirectory == "miru";
          assert builtins.elem "/etc/miru" svc.ReadOnlyPaths;
          assert builtins.elem "/var/lib/miru" svc.ReadWritePaths;
          assert builtins.elem "/run/miru" svc.ReadWritePaths;
          assert !(svc ? ConfigurationDirectory);
          assert !(svc ? ConfigurationDirectoryMode);
          assert (mirudService.preStart or "") == "";
          assert setupScript != "";
          pkgs.runCommand "miru-nixos-module-check" { nativeBuildInputs = [ pkgs.bash ]; } ''
            test -s "${cfgSource}"
            grep -q 'ort_dylib_sha256' "${cfgSource}"
            grep -q 'ort_dylib_path' "${cfgSource}"
            test -s "${setupScriptFile}"
            bash -n "${setupScriptFile}"
            grep -q '/etc/miru/master.key' "${setupScriptFile}"
            mkdir -p "$out"
            cp "${cfgSource}" "$out/config.toml"
            cp "${setupScriptFile}" "$out/miru-setup.sh"
          '';
      };
    };
}
