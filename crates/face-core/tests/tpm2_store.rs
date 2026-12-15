use std::fs;
use std::mem::ManuallyDrop;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use face_core::store::{
    StoreError, StoredTemplatePayload, TpmKeyMode, ensure_master_key_with_backend,
    load_master_key, load_master_key_with_backend, load_template,
    migrate_plaintext_key_with_backend, resolve_sealed_key_path, save_template,
};
use face_core::tpm2::{
    MIRUTPM1_MAGIC, MIRUTPM1_VERSION, MockTpmBackend, MockTpmFailure, SealedBlob, SrkAlgorithm,
    Tpm2Error, TpmSealBackend, Tss2EsysBackend, ZeroizingKey, decode_mirutpm1, encode_mirutpm1,
};

fn write_plaintext_key(path: &Path, key: &[u8; 32], mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, key).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn mirutpm1_format_roundtrip_and_rejection() {
    let blob = SealedBlob {
        version: MIRUTPM1_VERSION,
        srk_alg: SrkAlgorithm::EccP256,
        public_bytes: vec![0x00, 0x0e, 0x11, 0x22],
        private_bytes: vec![0x00, 0x20, 0xaa, 0xbb, 0xcc],
    };
    let encoded = encode_mirutpm1(&blob).expect("encode valid MIRUTPM1");
    assert_eq!(&encoded[0..8], MIRUTPM1_MAGIC);
    assert_eq!(encoded[8], 1);
    assert_eq!(encoded[9], 1);
    assert_eq!(&encoded[10..12], &[0, 0]);
    let decoded = decode_mirutpm1(&encoded).expect("decode valid MIRUTPM1");
    assert_eq!(decoded, blob);

    // Reject bad magic
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_mirutpm1(&bad_magic),
        Err(Tpm2Error::InvalidFormat(_))
    ));

    // Reject bad version
    let mut bad_ver = encoded.clone();
    bad_ver[8] = 2;
    assert!(matches!(
        decode_mirutpm1(&bad_ver),
        Err(Tpm2Error::InvalidFormat(_))
    ));

    // Reject unsupported srk_alg
    let mut bad_alg = encoded.clone();
    bad_alg[9] = 9;
    assert!(matches!(
        decode_mirutpm1(&bad_alg),
        Err(Tpm2Error::InvalidFormat(_))
    ));

    // Reject non-zero reserved bytes
    let mut bad_rsv = encoded.clone();
    bad_rsv[10] = 1;
    assert!(matches!(
        decode_mirutpm1(&bad_rsv),
        Err(Tpm2Error::InvalidFormat(_))
    ));

    // Reject trailing garbage
    let mut trailing = encoded.clone();
    trailing.push(0x42);
    assert!(matches!(
        decode_mirutpm1(&trailing),
        Err(Tpm2Error::InvalidFormat(_))
    ));

    // Reject truncated blob
    assert!(matches!(
        decode_mirutpm1(&encoded[..encoded.len() - 1]),
        Err(Tpm2Error::InvalidFormat(_))
    ));
}

#[test]
fn mock_tpm_roundtrip_wrong_seed_and_tamper_rejection() {
    let tpm_a = MockTpmBackend::new([0x11; 32]);
    let tpm_b = MockTpmBackend::new([0x22; 32]);

    let key = tpm_a.get_random_32().expect("mock get_random_32");
    let sealed = tpm_a.seal_key(key.as_bytes()).expect("mock seal_key");
    let unsealed = tpm_a.unseal_key(&sealed).expect("mock unseal_key");
    assert_eq!(unsealed.as_bytes(), key.as_bytes());

    // Wrong-seed TPM must fail unseal
    assert!(matches!(
        tpm_b.unseal_key(&sealed),
        Err(Tpm2Error::Tss2Call {
            op: "Esys_Unseal",
            ..
        })
    ));

    // Tampered private ciphertext byte must fail unseal
    let mut tampered_priv = sealed.clone();
    let last = tampered_priv.len() - 1;
    tampered_priv[last] ^= 0xff;
    assert!(tpm_a.unseal_key(&tampered_priv).is_err());

    // Tampered public area must fail unseal
    let mut tampered_pub = sealed.clone();
    tampered_pub[20] ^= 0x01;
    assert!(tpm_a.unseal_key(&tampered_pub).is_err());

    // Tampered header must fail decode
    let mut tampered_hdr = sealed;
    tampered_hdr[11] = 0x55;
    assert!(matches!(
        tpm_a.unseal_key(&tampered_hdr),
        Err(Tpm2Error::InvalidFormat(_))
    ));
}

#[test]
fn policy_matrix_auto_and_required_fail_closed_behavior() {
    let tmp = tempfile::tempdir().unwrap();
    let tpm = MockTpmBackend::new([0x33; 32]).with_id("tpm2:/dev/tpmrm0");

    // 1. Fresh install under Auto with accessible TPM -> creates .tpm2 (0600), no plaintext master.key
    let d1 = tmp.path().join("fresh_tpm");
    let key1 = d1.join("etc/master.key");
    let sealed1 = d1.join("var/master.key.tpm2");
    let loaded1 =
        ensure_master_key_with_backend(&key1, &sealed1, TpmKeyMode::Auto, &tpm).unwrap();
    assert_eq!(loaded1.storage, "tpm2:/dev/tpmrm0");
    assert!(sealed1.is_file());
    assert!(!key1.exists(), "fresh TPM install must never create plaintext master.key");
    let mode1 = fs::metadata(&sealed1).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode1, 0o600);

    // Subsequent load uses .tpm2 and recovers exact same key
    let reloaded1 =
        load_master_key_with_backend(&key1, &sealed1, TpmKeyMode::Auto, &tpm).unwrap();
    assert_eq!(reloaded1.key.as_bytes(), loaded1.key.as_bytes());
    assert_eq!(reloaded1.storage, "tpm2:/dev/tpmrm0");

    // 2. If .tpm2 exists, MUST fail closed on EACCES / ENOENT / missing lib / unseal error,
    // even if a plaintext master.key also exists!
    write_plaintext_key(&key1, &[0x99; 32], 0o600);
    for failure in [
        MockTpmFailure::AccessDenied,
        MockTpmFailure::DeviceMissing,
        MockTpmFailure::LibraryMissing,
        MockTpmFailure::UnsealError,
    ] {
        let failing_tpm = MockTpmBackend::new([0x33; 32]).with_failure(failure);
        let err = ensure_master_key_with_backend(&key1, &sealed1, TpmKeyMode::Auto, &failing_tpm)
            .expect_err("must fail closed when .tpm2 exists");
        assert!(matches!(err, StoreError::Tpm(_)), "unexpected error: {err}");
    }

    // Insecure permissions on .tpm2 must also fail closed
    fs::set_permissions(&sealed1, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        load_master_key_with_backend(&key1, &sealed1, TpmKeyMode::Auto, &tpm),
        Err(StoreError::InsecureMasterKeyPermissions { .. })
    ));

    // 3. If .tpm2 is absent and plaintext master.key exists:
    //    - Auto loads plaintext cleanly even when TPM returns EACCES/ENOENT
    //    - Required rejects plaintext
    let d2 = tmp.path().join("legacy_plaintext");
    let key2 = d2.join("master.key");
    let sealed2 = d2.join("master.key.tpm2");
    let expected2 = [0x44; 32];
    write_plaintext_key(&key2, &expected2, 0o600);
    let eacces_tpm = MockTpmBackend::new([0x55; 32]).with_failure(MockTpmFailure::AccessDenied);
    let loaded2 =
        ensure_master_key_with_backend(&key2, &sealed2, TpmKeyMode::Auto, &eacces_tpm).unwrap();
    assert_eq!(loaded2.key.as_bytes(), &expected2);
    assert_eq!(loaded2.storage, "file");
    assert!(!sealed2.exists());

    let req_err =
        ensure_master_key_with_backend(&key2, &sealed2, TpmKeyMode::Required, &tpm).unwrap_err();
    assert!(matches!(req_err, StoreError::TpmRequiredForPlaintext { .. }));

    // 4. Fresh install when TPM returns EACCES / ENOENT / missing lib:
    //    - Auto falls back cleanly to creating 0600 plaintext master.key
    //    - Required fails closed without creating either file
    for failure in [
        MockTpmFailure::AccessDenied,
        MockTpmFailure::DeviceMissing,
        MockTpmFailure::LibraryMissing,
    ] {
        let d3 = tmp.path().join(format!("fallback_{failure:?}"));
        let key3 = d3.join("master.key");
        let sealed3 = d3.join("master.key.tpm2");
        let unavailable_tpm = MockTpmBackend::new([0x66; 32]).with_failure(failure);

        let req_res =
            ensure_master_key_with_backend(&key3, &sealed3, TpmKeyMode::Required, &unavailable_tpm);
        assert!(matches!(req_res, Err(StoreError::Tpm(_))));
        assert!(!key3.exists());
        assert!(!sealed3.exists());

        let auto_res =
            ensure_master_key_with_backend(&key3, &sealed3, TpmKeyMode::Auto, &unavailable_tpm)
                .unwrap();
        assert_eq!(auto_res.storage, "file");
        assert!(key3.is_file());
        assert!(!sealed3.exists());
        assert_eq!(fs::metadata(&key3).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load_master_key(&key3).unwrap(), *auto_res.key.as_bytes());
    }

    // 5. Fresh install where unseal verification fails (not unavailable/EACCES) must NOT fall back
    let d4 = tmp.path().join("verify_fail");
    let key4 = d4.join("master.key");
    let sealed4 = d4.join("master.key.tpm2");
    let broken_unseal_tpm = MockTpmBackend::new([0x77; 32]).with_unseal_failure(true);
    let err4 =
        ensure_master_key_with_backend(&key4, &sealed4, TpmKeyMode::Auto, &broken_unseal_tpm)
            .unwrap_err();
    assert!(matches!(err4, StoreError::Tpm(_)));
    assert!(!key4.exists());
    assert!(!sealed4.exists());
}

#[test]
fn migration_verifies_unseal_before_deleting_plaintext_and_preserves_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let templates_dir = tmp.path().join("var/lib/miru/templates");
    let master_key_path = tmp.path().join("etc/miru/master.key");
    let sealed_key_path = resolve_sealed_key_path(&master_key_path, &templates_dir);
    assert_eq!(sealed_key_path, tmp.path().join("var/lib/miru/master.key.tpm2"));

    let orig_key = [0xab; 32];
    write_plaintext_key(&master_key_path, &orig_key, 0o400);

    // Encrypt a template under the plaintext key to verify full end-to-end decryption post-migration.
    let payload = StoredTemplatePayload {
        username: "alice".to_string(),
        model_sha256: "deadbeef".to_string(),
        created_at_unix: 1_700_000_000,
        centroid: vec![0.1f32; 512],
        embeddings: vec![vec![0.1f32; 512]],
        modality: "rgb".to_string(),
    };
    save_template(&templates_dir, &orig_key, &payload).unwrap();

    // 1. Failed unseal verification MUST abort, remove unverified .tpm2, and preserve plaintext!
    let bad_tpm = MockTpmBackend::new([0xcd; 32]).with_unseal_failure(true);
    let fail_res =
        migrate_plaintext_key_with_backend(&master_key_path, &sealed_key_path, &bad_tpm);
    assert!(matches!(
        fail_res,
        Err(StoreError::MigrationVerificationFailed { .. })
    ));
    assert!(
        master_key_path.is_file(),
        "plaintext master.key must be preserved when unseal verification fails"
    );
    assert_eq!(load_master_key(&master_key_path).unwrap(), orig_key);
    assert!(
        !sealed_key_path.exists(),
        "unverified .tpm2 must not be left behind after failed verification"
    );

    // 2. Successful migration seals, verifies unseal, deletes plaintext, and decrypts template!
    let good_tpm = MockTpmBackend::new([0xcd; 32]).with_id("tpm2:/dev/tpmrm0");
    let migrated =
        migrate_plaintext_key_with_backend(&master_key_path, &sealed_key_path, &good_tpm)
            .expect("verified TPM migration should succeed");
    assert_eq!(migrated.key.as_bytes(), &orig_key);
    assert_eq!(migrated.storage, "tpm2:/dev/tpmrm0");
    assert!(
        !master_key_path.exists(),
        "plaintext master.key must be deleted after verified unseal"
    );
    assert!(sealed_key_path.is_file());
    assert_eq!(
        fs::metadata(&sealed_key_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let reloaded =
        load_master_key_with_backend(&master_key_path, &sealed_key_path, TpmKeyMode::Required, &good_tpm)
            .unwrap();
    assert_eq!(reloaded.key.as_bytes(), &orig_key);
    let dec = load_template(&templates_dir, &reloaded.key, "alice", "deadbeef").unwrap();
    assert_eq!(dec.username, "alice");
}

#[test]
fn zeroizing_key_wipes_memory_on_drop_and_redacts_debug() {
    let mut k = ZeroizingKey::new([0x5a; 32]);
    let dbg = format!("{k:?}");
    assert!(!dbg.contains("5a") && !dbg.contains("90"));
    assert_eq!(k.as_bytes(), &[0x5a; 32]);
    k.zeroize_in_place();
    assert_eq!(k.as_bytes(), &[0u8; 32]);

    // Verify actual Drop implementation writes zeroes via write_volatile on live stack slot
    let mut md = ManuallyDrop::new(ZeroizingKey::new([0xa5; 32]));
    let raw_ptr: *const [u8; 32] = (&raw const md).cast();
    // SAFETY: `md` holds initialized `[u8; 32]` (`#[repr(transparent)]`) on stack.
    assert_eq!(unsafe { raw_ptr.read_volatile() }, [0xa5; 32]);
    // SAFETY: drops inner `ZeroizingKey` exactly once; `ManuallyDrop` prevents double drop.
    unsafe { ManuallyDrop::drop(&mut md) };
    // SAFETY: `md`'s stack storage remains allocated until end of scope and `Drop` zeroed its bytes.
    assert_eq!(unsafe { raw_ptr.read_volatile() }, [0u8; 32]);
}

#[test]
fn resolve_sealed_path_and_mode_parsing() {
    assert_eq!(
        resolve_sealed_key_path(
            Path::new("/etc/miru/master.key"),
            Path::new("/var/lib/miru/templates")
        ),
        Path::new("/var/lib/miru/master.key.tpm2")
    );
    assert_eq!(TpmKeyMode::parse("").unwrap(), TpmKeyMode::Auto);
    assert_eq!(TpmKeyMode::parse("AUTO").unwrap(), TpmKeyMode::Auto);
    assert_eq!(TpmKeyMode::parse("required").unwrap(), TpmKeyMode::Required);
    assert_eq!(TpmKeyMode::parse("Disabled").unwrap(), TpmKeyMode::Disabled);
    assert!(matches!(
        TpmKeyMode::parse("bogus"),
        Err(StoreError::InvalidTpmMode(_))
    ));
}

#[test]
fn tss2_dynamic_symbols_resolve_cleanly() {
    // Non-device TCTI bypasses `/dev/tpmrm0` pre-flight check and forces `dlopen` + `dlsym`
    // resolution of all 21 symbols across libtss2-esys.so.0, libtss2-tctildr.so.0, and libtss2-mu.so.0.
    let backend = Tss2EsysBackend::new("mssim:host=127.0.0.1,port=65534");
    let err = backend
        .get_random_32()
        .expect_err("unreachable mssim port should fail after symbol loading");
    assert!(
        !matches!(err, Tpm2Error::LibraryUnavailable(_)),
        "expected all libtss2 symbols to resolve cleanly on host, got: {err}"
    );
}

#[test]
fn real_tpmrm0_probe_or_hardware_roundtrip() {
    let backend = Tss2EsysBackend::default();
    match backend.get_random_32() {
        Ok(key) => {
            // Host has live rw access to /dev/tpmrm0 (e.g. root or tss group): run full seal/unseal + migration!
            let tmp = tempfile::tempdir().unwrap();
            let key_path = tmp.path().join("etc/master.key");
            let sealed_path = tmp.path().join("var/master.key.tpm2");
            write_plaintext_key(&key_path, key.as_bytes(), 0o600);

            let migrated =
                migrate_plaintext_key_with_backend(&key_path, &sealed_path, &backend)
                    .expect("real /dev/tpmrm0 migration should succeed");
            assert_eq!(migrated.key.as_bytes(), key.as_bytes());
            assert_eq!(migrated.storage, "tpm2:/dev/tpmrm0");
            assert!(!key_path.exists());
            assert!(sealed_path.is_file());

            let unsealed = load_master_key_with_backend(
                &key_path,
                &sealed_path,
                TpmKeyMode::Required,
                &backend,
            )
            .expect("real /dev/tpmrm0 unseal should succeed");
            assert_eq!(unsealed.key.as_bytes(), key.as_bytes());
        }
        Err(err) => {
            // Unprivileged user or non-TPM CI host: verify clean EACCES / ENOENT / lib classification
            assert!(
                err.is_unavailable_or_eacces(),
                "expected clean EACCES/ENOENT/LibraryUnavailable when /dev/tpmrm0 is inaccessible, got: {err}"
            );
        }
    }
}

#[test]
#[ignore = "requires rw access to /dev/tpmrm0 (run as root or tss group)"]
fn hardware_tpmrm0_required_roundtrip() {
    let backend = Tss2EsysBackend::default();
    let tmp = tempfile::tempdir().unwrap();
    let key_path = tmp.path().join("etc/master.key");
    let sealed_path = tmp.path().join("var/master.key.tpm2");

    let created =
        ensure_master_key_with_backend(&key_path, &sealed_path, TpmKeyMode::Required, &backend)
            .expect("fresh hardware TPM key creation + round-trip unseal must succeed");
    assert_eq!(created.storage, "tpm2:/dev/tpmrm0");
    assert!(!key_path.exists());
    assert!(sealed_path.is_file());

    let loaded =
        load_master_key_with_backend(&key_path, &sealed_path, TpmKeyMode::Required, &backend)
            .expect("hardware TPM unseal must succeed");
    assert_eq!(loaded.key.as_bytes(), created.key.as_bytes());
}

#[test]
fn crafted_mirutpm1_lengths_and_symlink_sealed_key_fail_closed() {
    for pub_len in [0u32, 4097, u32::MAX] {
        let mut buf = Vec::new();
        buf.extend_from_slice(MIRUTPM1_MAGIC);
        buf.push(MIRUTPM1_VERSION);
        buf.push(1);
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(&pub_len.to_le_bytes());
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);
        assert!(
            matches!(decode_mirutpm1(&buf), Err(Tpm2Error::InvalidFormat(_))),
            "expected InvalidFormat for pub_len={pub_len}"
        );
    }
    for priv_len in [0u32, 4097, u32::MAX] {
        let mut buf = Vec::new();
        buf.extend_from_slice(MIRUTPM1_MAGIC);
        buf.push(MIRUTPM1_VERSION);
        buf.push(1);
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);
        buf.extend_from_slice(&priv_len.to_le_bytes());
        assert!(
            matches!(decode_mirutpm1(&buf), Err(Tpm2Error::InvalidFormat(_))),
            "expected InvalidFormat for priv_len={priv_len}"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let tpm = MockTpmBackend::new([0x12; 32]);
    let key_path = tmp.path().join("master.key");
    write_plaintext_key(&key_path, &[0x22; 32], 0o600);

    let real_sealed = tmp.path().join("real.tpm2");
    fs::write(&real_sealed, tpm.seal_key(&[0x22; 32]).unwrap()).unwrap();
    fs::set_permissions(&real_sealed, fs::Permissions::from_mode(0o600)).unwrap();

    let sym_sealed = tmp.path().join("master.key.tpm2");
    std::os::unix::fs::symlink(&real_sealed, &sym_sealed).unwrap();
    assert!(matches!(
        ensure_master_key_with_backend(&key_path, &sym_sealed, TpmKeyMode::Auto, &tpm),
        Err(StoreError::InsecureMasterKeyPermissions { .. })
    ));

    // Dangling symlink must also fail closed without falling back to plaintext
    fs::remove_file(&real_sealed).unwrap();
    assert!(matches!(
        ensure_master_key_with_backend(&key_path, &sym_sealed, TpmKeyMode::Auto, &tpm),
        Err(StoreError::InsecureMasterKeyPermissions { .. })
    ));
}

#[test]
fn concurrent_ensure_master_key_avoids_tmp_file_race() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let tmp = tempfile::tempdir().unwrap();
    for iter in 0..25 {
        let dir = tmp.path().join(format!("race_{iter}"));
        fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join("master.key");
        let sealed_path = dir.join("master.key.tpm2");
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let b = barrier.clone();
            let kp = key_path.clone();
            let sp = sealed_path.clone();
            handles.push(thread::spawn(move || {
                let backend = MockTpmBackend::new([0x55; 32]);
                b.wait();
                ensure_master_key_with_backend(&kp, &sp, TpmKeyMode::Required, &backend)
            }));
        }
        let mut results = Vec::new();
        for h in handles {
            let loaded = h
                .join()
                .unwrap()
                .unwrap_or_else(|e| panic!("iter {iter}: concurrent ensure_master_key failed: {e}"));
            results.push(*loaded.key.as_bytes());
        }
        let backend = MockTpmBackend::new([0x55; 32]);
        let on_disk =
            load_master_key_with_backend(&key_path, &sealed_path, TpmKeyMode::Required, &backend)
                .unwrap();
        for k in results {
            assert_eq!(k, *on_disk.key.as_bytes(), "iter {iter}: memory/disk key desync");
        }
    }
}
