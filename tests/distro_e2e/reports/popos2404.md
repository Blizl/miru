# Miru Distro E2E Report: popos2404

- **Status**: `PASS`
- **Timestamp (UTC)**: `2026-12-11T09:52:20Z`
- **Pre-run Disk**: `27G free / 464G total (95% used)`
- **Post-run Disk**: `27G free / 464G total (95% used)`
- **Target PAM Service**: `cosmic-greeter`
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
ling regex-syntax v0.8.12
   Compiling opaque-debug v0.3.1
   Compiling smallvec v1.16.6
   Compiling is_terminal_polyfill v1.70.2
   Compiling bitflags v2.13.2
   Compiling anstyle-query v1.1.6
   Compiling toml_write v0.1.2
   Compiling anstream v1.0.1
   Compiling png v0.18.1
   Compiling poly1305 v0.8.0
   Compiling ndarray v0.17.2
   Compiling zune-jpeg v0.5.15
   Compiling chacha20 v0.9.1
   Compiling aead v0.5.2
   Compiling digest v0.10.7
   Compiling errno v0.3.15
   Compiling regex-automata v0.4.19
   Compiling libloading v0.9.1
   Compiling heck v0.5.0
   Compiling itoa v1.0.19
   Compiling face-core v0.1.0 (/tmp/miru-src/crates/face-core)
   Compiling serde_derive v1.0.230
   Compiling ppv-lite86 v0.2.21
   Compiling thiserror-impl v2.0.21
   Compiling moxcms v0.8.1
   Compiling byteorder-lite v0.1.0
   Compiling rand_chacha v0.3.1
   Compiling bytemuck v1.25.2
   Compiling lazy_static v1.5.1
   Compiling anyhow v1.0.105
   Compiling memchr v2.8.4
   Compiling either v1.19.0
   Compiling tracing-attributes v0.1.31
   Compiling log v0.4.35
   Compiling clap_lex v1.1.2
   Compiling strsim v0.11.1
   Compiling tracing-log v0.2.0
   Compiling clap_builder v4.6.10
   Compiling rayon v1.12.0
   Compiling matchers v0.2.0
   Compiling tracing v0.1.44
   Compiling sharded-slab v0.1.7
   Compiling rand v0.8.8
   Compiling clap_derive v4.6.9
   Compiling tokio-macros v2.7.2
   Compiling signal-hook-registry v1.4.9
   Compiling sha2 v0.10.9
   Compiling chacha20poly1305 v0.10.1
   Compiling socket2 v0.6.5
   Compiling serde_spanned v0.6.9
   Compiling toml_datetime v0.6.11
   Compiling mio v1.2.5
   Compiling thread_local v1.1.10
   Compiling toml_edit v0.22.27
   Compiling ort v2.0.0-rc.15
   Compiling image v0.25.10
   Compiling nu-ansi-term v0.50.3
   Compiling bytes v1.12.2
   Compiling hex v0.4.3
   Compiling tracing-subscriber v0.3.23
   Compiling clap v4.6.10
   Compiling tokio v1.54.1
   Compiling toml v0.8.23
   Compiling face-daemon v0.1.0 (/tmp/miru-src/crates/face-daemon)
    Finished `release` profile [optimized] target(s) in 14.13s
[popos2404][inner] Enrolling user mirutest via miru enroll ...
[popos2404][inner] Enrolled user 'mirutest' (5 captures kept) -> /var/lib/miru/templates/mirutest.bin
[popos2404][inner] Testing bonafide -> PAM_SUCCESS on /etc/pam.d/cosmic-greeter ...
[popos2404][inner] Testing imposter -> PAM_AUTH_ERR on /etc/pam.d/cosmic-greeter and miru-test ...
[popos2404][inner] Testing spoof -> PAM_AUTH_ERR on /etc/pam.d/cosmic-greeter and miru-test ...
[popos2404][inner] Testing closed_eyes -> PAM_IGNORE on /etc/pam.d/cosmic-greeter and miru-test ...
[popos2404][inner] Testing no_face -> PAM_IGNORE on /etc/pam.d/cosmic-greeter and miru-test ...
[popos2404][inner] Running miru unwire-pam on cosmic-greeter ...
Removed pam_miru.so from /etc/pam.d/cosmic-greeter
[popos2404][inner] Restoring packaged mirud and verifying PAM_AUTHINFO_UNAVAIL with enrolled template ...
[popos2404][inner] All E2E checks PASSED for popos2404!
```
