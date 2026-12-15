# Miru Distro E2E Report: nixos

- **Status**: `PASS`
- **Timestamp (UTC)**: `2026-12-15T03:08:02Z`
- **Pre-run Disk**: `23G free / 464G total (96% used)`
- **Post-run Disk**: `23G free / 464G total (96% used)`
- **Target PAM Service**: `security.pam.services.gdm-password (pam_harness --confdir)`
- **Systemd Drop-in Used**: `False`
- **Host Integrity Verified**: `True`
- **Post-run Cleanup Verified**: `True`

## Check Matrix

| Check | Result |
| --- | --- |
| `nix_flake_check` | `PASS` |
| `nix_build_miru_and_miru_test` | `PASS` |
| `nixos_module_eval_and_ort_sha256` | `PASS` |
| `packaged_pre_enroll_no_face_ignore` | `PASS` |
| `packaged_fail_closed_authinfo_unavail` | `PASS` |
| `enroll_aead_0600` | `PASS` |
| `bonafide_pam_success` | `PASS` |
| `imposter_pam_auth_err` | `PASS` |
| `spoof_pam_auth_err` | `PASS` |
| `closed_eyes_pam_ignore` | `PASS` |
| `no_face_pam_ignore` | `PASS` |
| `ir_enroll_and_pam_success` | `PASS` |
| `ir_spoof_pam_auth_err` | `PASS` |
| `ir_toggle_off_on` | `PASS` |
| `ir_emitter_off_rgb_fallback` | `PASS` |

## Notes

nix_rc=0, inner_json_ok=true

## Log Tail

```text
233bf13609665ebf0884?narHash=sha256-CiN1yJeCXmymj87irCF6TEvUCqZU7dRwN0C91bQ5t/Y%3D' (2026-12-09)
warning: not writing modified lock file of flake 'path:/tmp/work':
• Added input 'nixpkgs':
    'github:NixOS/nixpkgs/a349d4b3ce421fa2a68b233bf13609665ebf0884?narHash=sha256-CiN1yJeCXmymj87irCF6TEvUCqZU7dRwN0C91bQ5t/Y%3D' (2026-12-09)
this derivation will be built:
  /nix/store/sr6ajxd22rq0wnm8z90i0mimpk5j4sv7-miru-test-0.3.0.drv
building '/nix/store/sr6ajxd22rq0wnm8z90i0mimpk5j4sv7-miru-test-0.3.0.drv'...
warning: not writing modified lock file of flake 'path:/tmp/work':
• Added input 'nixpkgs':
    'github:NixOS/nixpkgs/a349d4b3ce421fa2a68b233bf13609665ebf0884?narHash=sha256-CiN1yJeCXmymj87irCF6TEvUCqZU7dRwN0C91bQ5t/Y%3D' (2026-12-09)
warning: not writing modified lock file of flake 'path:/tmp/work':
• Added input 'nixpkgs':
    'github:NixOS/nixpkgs/a349d4b3ce421fa2a68b233bf13609665ebf0884?narHash=sha256-CiN1yJeCXmymj87irCF6TEvUCqZU7dRwN0C91bQ5t/Y%3D' (2026-12-09)
[nixos][ctr] Entering nix develop shell for runtime verification (python3, linux-pam, gcc)...
warning: not writing modified lock file of flake 'path:/tmp/work':
• Added input 'nixpkgs':
    'github:NixOS/nixpkgs/a349d4b3ce421fa2a68b233bf13609665ebf0884?narHash=sha256-CiN1yJeCXmymj87irCF6TEvUCqZU7dRwN0C91bQ5t/Y%3D' (2026-12-09)
copying path '/nix/store/2dzrsk5wpqa34qnj9cdl11gqhbxw4dad-libuv-1.53.0' from 'https://cache.nixos.org'...
copying path '/nix/store/9ia6kxman3d1067zpwv6ldninxghvz9a-libarchive-3.8.10-lib' from 'https://cache.nixos.org'...
copying path '/nix/store/i7f97n9kd85v7y8qz0zf3595y4y7vg7y-curl-8.23.0' from 'https://cache.nixos.org'...
copying path '/nix/store/dp63jgz2b1x4g67dcrwyqc3g4czsvm75-rhash-1.4.6' from 'https://cache.nixos.org'...
copying path '/nix/store/alba1v6yhnp6j9r61vi1cvvqd613l5xk-cmake-4.5.0' from 'https://cache.nixos.org'...
building '/nix/store/bv47la21nyk0gxsq4gl68hpnlqd3w4c8-nix-shell-env.drv'...
copying path '/nix/store/agx186f1zsr1bwdq57bf1mcz1x4nr7x7-source' from 'https://cache.nixos.org'...
this path will be fetched (107.5 KiB download, 107.4 KiB unpacked):
  /nix/store/pxhz9f7mz49mfk08hs4gfmsjgmwwfk8c-bash-interactive-5.3p20-man
copying path '/nix/store/pxhz9f7mz49mfk08hs4gfmsjgmwwfk8c-bash-interactive-5.3p20-man' from 'https://cache.nixos.org'...
[nixos][runtime] Verifying nixosConfigurations / nixosModules.miru evaluated config.toml & ORT SHA-256 ...
[nixos][runtime] Testing Nix-built mirud (.#miru) pre-enroll PAM_IGNORE (no_face)...
[nixos][runtime] Starting Nix-built test-camera mirud...
[nixos][runtime] Enrolled user 'mirutest' [rgb] (5 captures kept) (best pad_score=-1.01, threshold=-3.00) -> /var/lib/miru/templates/mirutest.bin
Miru IR camera disabled for 'mirutest' (active_modality=rgb)
Miru IR preference enabled for 'mirutest' (no IR camera currently detected; using rgb)
[nixos][runtime] Testing Nix-built mirud (.#miru) fail-closed PAM_AUTHINFO_UNAVAIL with enrolled template...
[nixos][runtime] NixOS flake, module eval, and runtime E2E PASSED!
```
