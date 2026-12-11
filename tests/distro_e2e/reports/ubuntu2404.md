# Miru Distro E2E Report: ubuntu2404

- **Status**: `PASS`
- **Timestamp (UTC)**: `2026-12-11T09:48:22Z`
- **Pre-run Disk**: `27G free / 464G total (95% used)`
- **Post-run Disk**: `27G free / 464G total (95% used)`
- **Target PAM Service**: `gdm-password`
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
v1.0.157
   Compiling zune-core v0.5.4
   Compiling opaque-debug v0.3.1
   Compiling smallvec v1.16.6
   Compiling bitflags v2.13.2
   Compiling thiserror v2.0.21
   Compiling regex-syntax v0.8.12
   Compiling colorchoice v1.0.6
   Compiling anstream v1.0.1
   Compiling ndarray v0.17.2
   Compiling png v0.18.1
   Compiling zune-jpeg v0.5.15
   Compiling poly1305 v0.8.0
   Compiling chacha20 v0.9.1
   Compiling aead v0.5.2
   Compiling digest v0.10.7
   Compiling errno v0.3.15
   Compiling regex-automata v0.4.19
   Compiling ppv-lite86 v0.2.21
   Compiling libloading v0.9.1
   Compiling serde_derive v1.0.230
   Compiling thiserror-impl v2.0.21
   Compiling moxcms v0.8.1
   Compiling rand_chacha v0.3.1
   Compiling itoa v1.0.19
   Compiling face-core v0.1.0 (/tmp/miru-src/crates/face-core)
   Compiling byteorder-lite v0.1.0
   Compiling strsim v0.11.1
   Compiling lazy_static v1.5.1
   Compiling memchr v2.8.4
   Compiling heck v0.5.0
   Compiling bytemuck v1.25.2
   Compiling either v1.19.0
   Compiling tracing-attributes v0.1.31
   Compiling log v0.4.35
   Compiling anyhow v1.0.105
   Compiling clap_lex v1.1.2
   Compiling clap_builder v4.6.10
   Compiling matchers v0.2.0
   Compiling tracing-log v0.2.0
   Compiling rayon v1.12.0
   Compiling clap_derive v4.6.9
   Compiling sharded-slab v0.1.7
   Compiling tracing v0.1.44
   Compiling rand v0.8.8
   Compiling tokio-macros v2.7.2
   Compiling signal-hook-registry v1.4.9
   Compiling sha2 v0.10.9
   Compiling chacha20poly1305 v0.10.1
   Compiling socket2 v0.6.5
   Compiling mio v1.2.5
   Compiling serde_spanned v0.6.9
   Compiling toml_datetime v0.6.11
   Compiling toml_edit v0.22.27
   Compiling ort v2.0.0-rc.15
   Compiling thread_local v1.1.10
   Compiling image v0.25.10
   Compiling nu-ansi-term v0.50.3
   Compiling bytes v1.12.2
   Compiling hex v0.4.3
   Compiling clap v4.6.10
   Compiling tracing-subscriber v0.3.23
   Compiling tokio v1.54.1
   Compiling toml v0.8.23
   Compiling face-daemon v0.1.0 (/tmp/miru-src/crates/face-daemon)
    Finished `release` profile [optimized] target(s) in 14.08s
[ubuntu2404][inner] Enrolling user mirutest via miru enroll ...
[ubuntu2404][inner] Enrolled user 'mirutest' (5 captures kept) -> /var/lib/miru/templates/mirutest.bin
[ubuntu2404][inner] Testing bonafide -> PAM_SUCCESS on /etc/pam.d/gdm-password ...
[ubuntu2404][inner] Testing imposter -> PAM_AUTH_ERR on /etc/pam.d/gdm-password and miru-test ...
[ubuntu2404][inner] Testing spoof -> PAM_AUTH_ERR on /etc/pam.d/gdm-password and miru-test ...
[ubuntu2404][inner] Testing closed_eyes -> PAM_IGNORE on /etc/pam.d/gdm-password and miru-test ...
[ubuntu2404][inner] Testing no_face -> PAM_IGNORE on /etc/pam.d/gdm-password and miru-test ...
[ubuntu2404][inner] Running miru unwire-pam on gdm-password ...
Removed pam_miru.so from /etc/pam.d/gdm-password
[ubuntu2404][inner] Restoring packaged mirud and verifying PAM_AUTHINFO_UNAVAIL with enrolled template ...
[ubuntu2404][inner] All E2E checks PASSED for ubuntu2404!
```
