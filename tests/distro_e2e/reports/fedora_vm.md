# Miru Distro E2E Report: fedora_vm

- **Status**: `PASS`
- **Timestamp (UTC)**: `2026-12-15T03:05:42Z`
- **Pre-run Disk**: `23G free / 464G total (96% used)`
- **Post-run Disk**: `23G free / 464G total (96% used)`
- **Target PAM Service**: `authselect (custom/miru)`
- **Systemd Drop-in Used**: `False`
- **Host Integrity Verified**: `True`
- **Post-run Cleanup Verified**: `True`

## Check Matrix

| Check | Result |
| --- | --- |
| `selinux_enforcing` | `PASS` |
| `rpm_install_and_semodule` | `PASS` |
| `selinux_file_contexts` | `PASS` |
| `models_sha256_8` | `PASS` |
| `mirud_systemd_unmodified_mirud_t` | `PASS` |
| `authselect_setup_pam` | `PASS` |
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
| `ausearch_zero_avc_denials` | `PASS` |
| `authselect_unwire_clean` | `PASS` |

## Notes

vm_rc=0, inner_json_ok=true

## Log Tail

```text
alling qt6-qtbase-0:6.10.3- 100% | 225.6 MiB/s |  13.3 MiB |  00m00s
[20/29] Installing qt6-qtbase-common-0: 100% | 343.8 KiB/s | 352.0   B |  00m00s
[21/29] Installing qt6-qtbase-gui-0:6.1 100% | 295.4 MiB/s |  26.3 MiB |  00m00s
[22/29] Installing qt6-qtsvg-0:6.10.3-1 100% | 109.1 MiB/s | 893.7 KiB |  00m00s
[23/29] Installing qt6-qtdeclarative-0: 100% |  41.5 MiB/s |  55.6 MiB |  00m01s
[24/29] Installing qt6-qtwayland-0:6.10 100% | 153.7 MiB/s |   3.2 MiB |  00m00s
[25/29] Installing qt6-qtwayland-adwait 100% |  42.1 MiB/s | 129.3 KiB |  00m00s
[26/29] Installing miru-enroll-0:0.3.0- 100% |  50.3 MiB/s | 411.9 KiB |  00m00s
[27/29] Installing gstreamer1-plugins-g 100% | 105.9 MiB/s | 216.8 KiB |  00m00s
[28/29] Installing xdriinfo-0:1.0.7-5.f 100% |   3.8 MiB/s |  31.5 KiB |  00m00s
[29/29] Installing qt6-qttranslations-0 100% |  79.7 MiB/s |  15.4 MiB |  00m00s
Warning: skipped OpenPGP checks for 1 package from repository: @commandline
Complete!
[miru-install] Skipping model fetch (--skip-models).
[miru-install] Enabling mirud.service (skipping start because --skip-models was set)...
Created symlink '/etc/systemd/system/multi-user.target.wants/mirud.service' → '/usr/lib/systemd/system/mirud.service'.
[miru-install] Skipping PAM wiring (--no-pam). Run 'sudo miru setup-pam' later to enable lock-screen unlock.
[miru-install] Miru v0.3.0 installed!

Next steps:
  - Lock-screen PAM: skipped (--no-pam). Enable later with: sudo miru setup-pam
  - Enroll your face: miru-enroll --user root
    (CLI alternative: sudo miru enroll --user root)
  - Lock-screen unlock: wake your lock screen (or press Enter with an empty password
    field if prompted). Typing your password works anytime as an instant fallback.
  - Optional scan pill: miru-indicator &  (for desktops without a built-in ring)
  - Verify or undo: miru status  |  sudo miru unwire-pam
Verified ORT + 8 models in Fedora VM
system_u:system_r:mirud_t:s0       2280 ?        00:00:00 mirud
Wired pam_miru.so via authselect profile custom/miru

Miru plugged directly into your Fedora/RHEL desktop lock screen and greeter via authselect (GDM/GNOME, KDE/SDDM, and system PAM) via PAM (no custom lock screen needed).
How it works: Wake your lock screen or select your user (press Enter with an empty password field if prompted) to start face unlock. Typing your password works anytime as an instant fallback.
Next steps:
  - Enroll your face: miru-enroll --user <user>  (or: sudo miru enroll --user <user>)
  - Optional scan pill: miru-indicator &  (for desktops without a built-in ring)
  - Check status: miru status
  - Undo anytime: sudo miru unwire-pam
system_u:system_r:mirud_t:s0       2366 ?        00:00:00 mirud
Miru IR camera disabled for 'mirutest' (active_modality=rgb)
Miru IR preference enabled for 'mirutest' (no IR camera currently detected; using rgb)
Restored authselect profile local
[fedora_vm][guest] SELinux Enforcing audit passed with 0 AVC denials (ausearch rc=1).
[fedora_vm][guest] gdm_tested=true
```
