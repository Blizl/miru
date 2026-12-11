# Miru Distro E2E Report: cachyos

- **Status**: `PASS`
- **Timestamp (UTC)**: `2026-12-11T09:54:37Z`
- **Pre-run Disk**: `27G free / 464G total (95% used)`
- **Post-run Disk**: `27G free / 464G total (95% used)`
- **Target PAM Service**: `sddm`
- **Systemd Drop-in Used**: `False`
- **Host Integrity Verified**: `True`
- **Post-run Cleanup Verified**: `True`

## Check Matrix

| Check | Result |
| --- | --- |
| `package_install` | `PASS` |
| `models_sha256_7` | `PASS` |
| `mirud_systemd_active` | `PASS` |
| `pam_setup_and_status` | `PASS` |
| `packaged_pre_enroll_no_face_ignore` | `PASS` |
| `packaged_fail_closed_authinfo_unavail` | `PASS` |
| `enroll_aead_0600` | `PASS` |
| `bonafide_pam_success` | `PASS` |
| `imposter_pam_auth_err` | `PASS` |
| `spoof_pam_auth_err` | `PASS` |
| `closed_eyes_pam_ignore` | `PASS` |
| `no_face_pam_ignore` | `PASS` |
| `pam_unwire_clean` | `PASS` |

## Notes

inner_rc=0, inner_json_ok=true

## Log Tail

```text
ing rand_chacha v0.3.1
   Compiling thiserror-impl v2.0.21
   Compiling errno v0.3.15
   Compiling libloading v0.9.1
   Compiling itoa v1.0.19
   Compiling tracing-attributes v0.1.31
   Compiling heck v0.5.0
   Compiling anyhow v1.0.105
   Compiling memchr v2.8.4
   Compiling face-core v0.1.0 (/tmp/miru-src/crates/face-core)
   Compiling byteorder-lite v0.1.0
   Compiling bytemuck v1.25.2
   Compiling lazy_static v1.5.1
   Compiling clap_lex v1.1.2
   Compiling either v1.19.0
   Compiling strsim v0.11.1
   Compiling log v0.4.35
   Compiling clap_builder v4.6.10
   Compiling tracing-log v0.2.0
   Compiling rayon v1.12.0
   Compiling tracing v0.1.44
   Compiling sharded-slab v0.1.7
   Compiling clap_derive v4.6.9
   Compiling signal-hook-registry v1.4.9
   Compiling matchers v0.2.0
   Compiling rand v0.8.8
   Compiling tokio-macros v2.7.2
   Compiling serde_spanned v0.6.9
   Compiling toml_datetime v0.6.11
   Compiling ort v2.0.0-rc.15
   Compiling image v0.25.10
   Compiling toml_edit v0.22.27
   Compiling sha2 v0.10.9
   Compiling chacha20poly1305 v0.10.1
   Compiling socket2 v0.6.5
   Compiling mio v1.2.5
   Compiling thread_local v1.1.10
   Compiling nu-ansi-term v0.50.3
   Compiling bytes v1.12.2
   Compiling hex v0.4.3
   Compiling tracing-subscriber v0.3.23
   Compiling clap v4.6.10
   Compiling toml v0.8.23
   Compiling tokio v1.54.1
   Compiling face-daemon v0.1.0 (/tmp/miru-src/crates/face-daemon)
    Finished `release` profile [optimized] target(s) in 20.29s
[cachyos][inner] Enrolling user mirutest via miru enroll ...
[cachyos][inner] Enrolled user 'mirutest' (5 captures kept) -> /var/lib/miru/templates/mirutest.bin
[cachyos][inner] Testing bonafide -> PAM_SUCCESS on /etc/pam.d/sddm ...
[cachyos][inner] Testing imposter -> PAM_AUTH_ERR on /etc/pam.d/sddm and miru-test ...
[cachyos][inner] Testing spoof -> PAM_AUTH_ERR on /etc/pam.d/sddm and miru-test ...
[cachyos][inner] Testing closed_eyes -> PAM_IGNORE on /etc/pam.d/sddm and miru-test ...
[cachyos][inner] Testing no_face -> PAM_IGNORE on /etc/pam.d/sddm and miru-test ...
[cachyos][inner] Running miru unwire-pam on sddm ...
Removed pam_miru.so from /etc/pam.d/sddm
[cachyos][inner] Testing explicit miru setup-pam --service kde ...
Wired pam_miru.so into /etc/pam.d/kde

Miru plugged directly into the KDE Plasma lock screen (kscreenlocker) via PAM (no custom lock screen needed).
How it works: Wake the KDE lock screen (or press Enter with an empty password field if prompted) to start face unlock. Typing your password works anytime as an instant fallback.
Next steps:
  - Enroll your face: miru-enroll --user <user>  (or: sudo miru enroll --user <user>)
  - Optional scan pill: miru-indicator &  (for desktops without a built-in ring)
  - Check status: miru status
  - Undo anytime: sudo miru unwire-pam
Removed pam_miru.so from /etc/pam.d/kde
[cachyos][inner] Restoring packaged mirud and verifying PAM_AUTHINFO_UNAVAIL with enrolled template ...
[cachyos][inner] All E2E checks PASSED for cachyos!
```
