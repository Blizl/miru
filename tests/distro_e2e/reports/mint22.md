# Miru Distro E2E Report: mint22

- **Status**: `PASS`
- **Timestamp (UTC)**: `2026-12-15T02:57:58Z`
- **Pre-run Disk**: `23G free / 464G total (96% used)`
- **Post-run Disk**: `23G free / 464G total (96% used)`
- **Target PAM Service**: `cinnamon-screensaver`
- **Systemd Drop-in Used**: `False`
- **Host Integrity Verified**: `True`
- **Post-run Cleanup Verified**: `True`

## Check Matrix

| Check | Result |
| --- | --- |
| `package_install` | `PASS` |
| `models_sha256_8` | `PASS` |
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
| `ir_enroll_and_pam_success` | `PASS` |
| `ir_spoof_pam_auth_err` | `PASS` |
| `ir_toggle_off_on` | `PASS` |
| `ir_emitter_off_rgb_fallback` | `PASS` |
| `pam_unwire_clean` | `PASS` |

## Notes

inner_rc=0, inner_json_ok=true

## Log Tail

```text
ling digest v0.10.7
   Compiling regex-automata v0.4.19
   Compiling errno v0.3.15
   Compiling libloading v0.9.1
   Compiling clap_lex v1.1.2
   Compiling serde_derive v1.0.230
   Compiling ppv-lite86 v0.2.21
   Compiling moxcms v0.8.1
   Compiling thiserror-impl v2.0.21
   Compiling itoa v1.0.19
   Compiling face-core v0.3.0 (/tmp/miru-src/crates/face-core)
   Compiling rand_chacha v0.3.1
   Compiling byteorder-lite v0.1.0
   Compiling strsim v0.11.1
   Compiling lazy_static v1.5.1
   Compiling memchr v2.8.4
   Compiling heck v0.5.0
   Compiling anyhow v1.0.105
   Compiling bytemuck v1.25.2
   Compiling tracing-attributes v0.1.31
   Compiling either v1.19.0
   Compiling log v0.4.35
   Compiling rayon v1.12.0
   Compiling tracing-log v0.2.0
   Compiling clap_derive v4.6.9
   Compiling clap_builder v4.6.10
   Compiling sharded-slab v0.1.7
   Compiling tracing v0.1.44
   Compiling matchers v0.2.0
   Compiling rand v0.8.8
   Compiling tokio-macros v2.7.2
   Compiling signal-hook-registry v1.4.9
   Compiling sha2 v0.10.9
   Compiling chacha20poly1305 v0.10.1
   Compiling toml_datetime v0.6.11
   Compiling serde_spanned v0.6.9
   Compiling socket2 v0.6.5
   Compiling mio v1.2.5
   Compiling toml_edit v0.22.27
   Compiling ort v2.0.0-rc.15
   Compiling thread_local v1.1.10
   Compiling image v0.25.10
   Compiling nu-ansi-term v0.50.3
   Compiling bytes v1.12.2
   Compiling hex v0.4.3
   Compiling tracing-subscriber v0.3.23
   Compiling clap v4.6.10
   Compiling tokio v1.54.1
   Compiling toml v0.8.23
   Compiling face-daemon v0.3.0 (/tmp/miru-src/crates/face-daemon)
    Finished `release` profile [optimized] target(s) in 14.87s
[mint22][inner] Enrolling user mirutest via miru enroll ...
[mint22][inner] Enrolled user 'mirutest' [rgb] (5 captures kept) (best pad_score=-1.01, threshold=-3.00) -> /var/lib/miru/templates/mirutest.bin
[mint22][inner] Testing bonafide -> PAM_SUCCESS on /etc/pam.d/cinnamon-screensaver ...
[mint22][inner] Testing imposter -> PAM_AUTH_ERR on /etc/pam.d/cinnamon-screensaver and miru-test ...
[mint22][inner] Testing spoof -> PAM_AUTH_ERR on /etc/pam.d/cinnamon-screensaver and miru-test ...
[mint22][inner] Testing closed_eyes -> PAM_IGNORE on /etc/pam.d/cinnamon-screensaver and miru-test ...
[mint22][inner] Testing no_face -> PAM_IGNORE on /etc/pam.d/cinnamon-screensaver and miru-test ...
[mint22][inner] Testing Experimental IR path on /etc/pam.d/cinnamon-screensaver ...
[mint22][inner] Enrolled user 'mirutest' [ir] (5 captures kept) (best pad_score=-2.41, threshold=-3.00) -> /var/lib/miru/templates/mirutest.bin
Miru IR camera disabled for 'mirutest' (active_modality=rgb)
Miru IR preference enabled for 'mirutest' (no IR camera currently detected; using rgb)
[mint22][inner] Running miru unwire-pam on cinnamon-screensaver ...
Removed pam_miru.so from /etc/pam.d/cinnamon-screensaver
[mint22][inner] Restoring packaged mirud and verifying PAM_AUTHINFO_UNAVAIL with enrolled template ...
[mint22][inner] All E2E checks PASSED for mint22!
```
