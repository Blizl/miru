use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::MatchStrategy;
use crate::inference::{cosine_similarity, l2_normalize_512};
use crate::tpm2::{
    DEFAULT_TPM_TCTI, Tpm2Error, TpmSealBackend, Tss2EsysBackend, ZeroizingKey,
};

const MAGIC: &[u8; 8] = b"FULTMPL1";
const FORMAT_VERSION: u32 = 1;
const MIN_OUTLIER_COSINE: f32 = 0.65;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("invalid username '{0}'")]
    InvalidUsername(String),
    #[error("master key I/O error on {path}: {source}")]
    MasterKeyIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("master key {path} has insecure permissions 0{mode:o} (must be 0400/0600)")]
    InsecureMasterKeyPermissions { path: PathBuf, mode: u32 },
    #[error("master key {path} must be exactly 32 bytes, got {len}")]
    InvalidMasterKeyLength { path: PathBuf, len: usize },
    #[error("template not found for user '{0}'")]
    TemplateNotFound(String),
    #[error("template I/O error on {path}: {source}")]
    TemplateIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("corrupt template envelope for '{0}': {1}")]
    CorruptEnvelope(String, String),
    #[error("template decryption failed or model_sha256 mismatch for '{0}' (re-enrollment required)")]
    DecryptionOrModelMismatch(String),
    #[error("enrollment quality error: {0}")]
    EnrollmentQuality(String),
    #[error("invalid MIRU_TPM_MODE '{0}' (expected auto, required, or disabled)")]
    InvalidTpmMode(String),
    #[error("master key not found (checked sealed {sealed} and plaintext {plaintext})")]
    MasterKeyMissing { plaintext: PathBuf, sealed: PathBuf },
    #[error("TPM 2.0 mode is required, but sealed key {sealed} does not exist (migrate plaintext {plaintext})")]
    TpmRequiredForPlaintext { plaintext: PathBuf, sealed: PathBuf },
    #[error("TPM 2.0 sealed key verification failed for {sealed}: {detail}")]
    MigrationVerificationFailed { sealed: PathBuf, detail: String },
    #[error(transparent)]
    Tpm(#[from] Tpm2Error),
}

fn default_template_modality() -> String {
    "rgb".to_string()
}

pub fn normalize_template_modality(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("ir") {
        "ir"
    } else {
        "rgb"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredTemplatePayload {
    pub username: String,
    pub model_sha256: String,
    pub created_at_unix: u64,
    pub centroid: Vec<f32>,
    pub embeddings: Vec<Vec<f32>>,
    #[serde(default = "default_template_modality")]
    pub modality: String,
}

impl StoredTemplatePayload {
    /// Returns the canonical template modality (`"ir"` or `"rgb"`).
    /// Legacy templates without a `modality` field default to `"rgb"`.
    pub fn normalized_modality(&self) -> &'static str {
        normalize_template_modality(&self.modality)
    }

    /// Scores a probe 512-d embedding according to `MatchStrategy` (`Centroid` default).
    pub fn score_probe(&self, probe: &[f32; 512], strategy: MatchStrategy) -> f32 {
        match strategy {
            MatchStrategy::Centroid => cosine_similarity(&self.centroid, probe),
            MatchStrategy::MaxK => self
                .embeddings
                .iter()
                .map(|e| cosine_similarity(e, probe))
                .fold(f32::NEG_INFINITY, f32::max),
        }
    }
}

pub fn validate_username(username: &str) -> Result<(), StoreError> {
    if username.is_empty()
        || username.len() > 64
        || username == "."
        || username == ".."
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(StoreError::InvalidUsername(username.to_string()));
    }
    Ok(())
}

fn template_path(templates_dir: &Path, username: &str) -> Result<PathBuf, StoreError> {
    validate_username(username)?;
    Ok(templates_dir.join(format!("{username}.bin")))
}

fn build_aad(username: &str, model_sha256: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(MAGIC.len() + username.len() + model_sha256.len());
    aad.extend_from_slice(MAGIC);
    aad.extend_from_slice(username.as_bytes());
    aad.extend_from_slice(model_sha256.as_bytes());
    aad
}

/// Loads the 32-byte ChaCha20Poly1305 master key, checking strict permissions.
pub fn load_master_key(path: &Path) -> Result<[u8; 32], StoreError> {
    let meta = fs::metadata(path).map_err(|source| StoreError::MasterKeyIo {
        path: path.to_path_buf(),
        source,
    })?;
    let mode = meta.permissions().mode() & 0o777;
    if (mode & 0o077) != 0 {
        return Err(StoreError::InsecureMasterKeyPermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    // SAFETY: `geteuid()` is thread-safe and infallible.
    if unsafe { libc::geteuid() } == 0 && meta.uid() != 0 {
        return Err(StoreError::InsecureMasterKeyPermissions {
            path: path.to_path_buf(),
            mode,
        });
    }

    let bytes = fs::read(path).map_err(|source| StoreError::MasterKeyIo {
        path: path.to_path_buf(),
        source,
    })?;
    if bytes.len() != 32 {
        return Err(StoreError::InvalidMasterKeyLength {
            path: path.to_path_buf(),
            len: bytes.len(),
        });
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpmKeyMode {
    Auto,
    Required,
    Disabled,
}

impl TpmKeyMode {
    pub fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "required" => Ok(Self::Required),
            "disabled" => Ok(Self::Disabled),
            other => Err(StoreError::InvalidTpmMode(other.to_string())),
        }
    }

    pub fn from_env() -> Result<Self, StoreError> {
        match std::env::var("MIRU_TPM_MODE") {
            Ok(v) => Self::parse(&v),
            Err(_) => Ok(Self::Auto),
        }
    }
}

pub fn resolve_tcti_from_env() -> String {
    match std::env::var("MIRU_TPM_TCTI") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => DEFAULT_TPM_TCTI.to_string(),
    }
}

pub fn resolve_sealed_key_path(master_key_path: &Path, templates_dir: &Path) -> PathBuf {
    if let Ok(override_path) = std::env::var("MIRU_TPM_SEALED_KEY_PATH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    templates_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| master_key_path.parent().filter(|p| !p.as_os_str().is_empty()))
        .map(|p| p.join("master.key.tpm2"))
        .unwrap_or_else(|| PathBuf::from("/var/lib/miru/master.key.tpm2"))
}

#[derive(Debug, Clone)]
pub struct LoadedMasterKey {
    pub key: ZeroizingKey,
    pub storage: String,
}

fn read_sealed_key_blob(path: &Path) -> Result<Vec<u8>, StoreError> {
    let meta = fs::symlink_metadata(path).map_err(|source| StoreError::MasterKeyIo {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Err(StoreError::InsecureMasterKeyPermissions {
            path: path.to_path_buf(),
            mode: meta.permissions().mode() & 0o777,
        });
    }
    let mode = meta.permissions().mode() & 0o777;
    if (mode & 0o077) != 0 {
        return Err(StoreError::InsecureMasterKeyPermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    // SAFETY: `geteuid()` is thread-safe and infallible.
    if unsafe { libc::geteuid() } == 0 && meta.uid() != 0 {
        return Err(StoreError::InsecureMasterKeyPermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    fs::read(path).map_err(|source| StoreError::MasterKeyIo {
        path: path.to_path_buf(),
        source,
    })
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static KEY_PROVISION_LOCK: Mutex<()> = Mutex::new(());

fn tmp_path_for(dst: &Path) -> PathBuf {
    let fname = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("master.key");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dst.with_file_name(format!(".{fname}.tmp.{}.{seq}", std::process::id()))
}

fn write_tmp_file_0600(dst: &Path, bytes: &[u8]) -> Result<PathBuf, StoreError> {
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|source| StoreError::MasterKeyIo {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let tmp_path = tmp_path_for(dst);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|source| StoreError::MasterKeyIo {
            path: tmp_path.clone(),
            source,
        })?;
    if let Err(source) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))
        .and_then(|_| file.write_all(bytes))
        .and_then(|_| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(StoreError::MasterKeyIo {
            path: tmp_path,
            source,
        });
    }
    drop(file);
    Ok(tmp_path)
}

fn write_file_0600_atomic(dst: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let tmp_path = write_tmp_file_0600(dst, bytes)?;
    fs::rename(&tmp_path, dst).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        StoreError::MasterKeyIo {
            path: dst.to_path_buf(),
            source,
        }
    })?;
    Ok(())
}

/// Publishes `tmp_path` to `dst` without overwriting an existing destination.
/// Returns `Ok(true)` if this caller won the race, `Ok(false)` if `dst` already existed.
fn publish_exclusive_from_tmp(tmp_path: &Path, dst: &Path) -> Result<bool, StoreError> {
    match fs::hard_link(tmp_path, dst) {
        Ok(()) => {
            let _ = fs::remove_file(tmp_path);
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(tmp_path);
            Ok(false)
        }
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            if path_exists_no_follow(dst) {
                let _ = fs::remove_file(tmp_path);
                return Ok(false);
            }
            fs::rename(tmp_path, dst).map_err(|source| {
                let _ = fs::remove_file(tmp_path);
                StoreError::MasterKeyIo {
                    path: dst.to_path_buf(),
                    source,
                }
            })?;
            Ok(true)
        }
        Err(source) => {
            let _ = fs::remove_file(tmp_path);
            Err(StoreError::MasterKeyIo {
                path: dst.to_path_buf(),
                source,
            })
        }
    }
}

fn path_exists_no_follow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn load_master_key_with_backend(
    master_key_path: &Path,
    sealed_key_path: &Path,
    mode: TpmKeyMode,
    backend: &dyn TpmSealBackend,
) -> Result<LoadedMasterKey, StoreError> {
    if mode == TpmKeyMode::Disabled {
        let key = ZeroizingKey::new(load_master_key(master_key_path)?);
        return Ok(LoadedMasterKey {
            key,
            storage: "file".to_string(),
        });
    }

    if path_exists_no_follow(sealed_key_path) {
        let blob = read_sealed_key_blob(sealed_key_path)?;
        let key = backend.unseal_key(&blob)?;
        return Ok(LoadedMasterKey {
            key,
            storage: backend.backend_id(),
        });
    }

    if path_exists_no_follow(master_key_path) {
        if mode == TpmKeyMode::Required {
            return Err(StoreError::TpmRequiredForPlaintext {
                plaintext: master_key_path.to_path_buf(),
                sealed: sealed_key_path.to_path_buf(),
            });
        }
        let key = ZeroizingKey::new(load_master_key(master_key_path)?);
        return Ok(LoadedMasterKey {
            key,
            storage: "file".to_string(),
        });
    }

    Err(StoreError::MasterKeyMissing {
        plaintext: master_key_path.to_path_buf(),
        sealed: sealed_key_path.to_path_buf(),
    })
}

pub fn ensure_master_key_with_backend(
    master_key_path: &Path,
    sealed_key_path: &Path,
    mode: TpmKeyMode,
    backend: &dyn TpmSealBackend,
) -> Result<LoadedMasterKey, StoreError> {
    match load_master_key_with_backend(master_key_path, sealed_key_path, mode, backend) {
        Ok(loaded) => return Ok(loaded),
        Err(StoreError::MasterKeyMissing { .. }) => {}
        Err(e) => return Err(e),
    }

    // Serialize in-process fresh-install provisioning and re-check disk state once inside the lock
    // so concurrent callers never race or return divergent keys.
    let _provision_guard = KEY_PROVISION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    match load_master_key_with_backend(master_key_path, sealed_key_path, mode, backend) {
        Ok(loaded) => return Ok(loaded),
        Err(StoreError::MasterKeyMissing { .. }) => {}
        Err(e) => return Err(e),
    }

    let create_plaintext_fallback = || -> Result<LoadedMasterKey, StoreError> {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let key = ZeroizingKey::new(raw);
        for b in &mut raw {
            // SAFETY: stack buffer owned by this function.
            unsafe { std::ptr::write_volatile(b, 0u8) };
        }
        let tmp_path = write_tmp_file_0600(master_key_path, key.as_bytes())?;
        if publish_exclusive_from_tmp(&tmp_path, master_key_path)? {
            Ok(LoadedMasterKey {
                key,
                storage: "file".to_string(),
            })
        } else {
            load_master_key_with_backend(master_key_path, sealed_key_path, mode, backend)
        }
    };

    if mode == TpmKeyMode::Disabled {
        return create_plaintext_fallback();
    }

    // Fresh install: attempt TPM RNG + Owner ECC P-256 SRK seal + round-trip unseal verification.
    let tpm_attempt = (|| -> Result<LoadedMasterKey, StoreError> {
        let key = backend.get_random_32()?;
        let blob = backend.seal_key(key.as_bytes())?;
        let tmp_path = write_tmp_file_0600(sealed_key_path, &blob)?;

        let persisted = match fs::read(&tmp_path) {
            Ok(b) => b,
            Err(source) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(StoreError::MasterKeyIo {
                    path: tmp_path,
                    source,
                });
            }
        };
        let verified = match backend.unseal_key(&persisted) {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(StoreError::Tpm(e));
            }
        };
        if verified.as_bytes() != key.as_bytes() {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::MigrationVerificationFailed {
                sealed: sealed_key_path.to_path_buf(),
                detail: "round-trip unseal bytes did not match generated key".to_string(),
            });
        }
        if publish_exclusive_from_tmp(&tmp_path, sealed_key_path)? {
            Ok(LoadedMasterKey {
                key,
                storage: backend.backend_id(),
            })
        } else {
            load_master_key_with_backend(master_key_path, sealed_key_path, mode, backend)
        }
    })();

    match tpm_attempt {
        Ok(loaded) => Ok(loaded),
        Err(StoreError::Tpm(tpm_err))
            if mode == TpmKeyMode::Auto && tpm_err.is_unavailable_or_eacces() =>
        {
            create_plaintext_fallback()
        }
        Err(e) => Err(e),
    }
}

pub fn migrate_plaintext_key_with_backend(
    master_key_path: &Path,
    sealed_key_path: &Path,
    backend: &dyn TpmSealBackend,
) -> Result<LoadedMasterKey, StoreError> {
    let key = ZeroizingKey::new(load_master_key(master_key_path)?);

    // If `.tpm2` already exists alongside plaintext (e.g., interrupted prior migration),
    // verify the existing sealed key unseals to the exact plaintext key before removing plaintext.
    if path_exists_no_follow(sealed_key_path) {
        let existing = read_sealed_key_blob(sealed_key_path)?;
        let unsealed = backend.unseal_key(&existing).map_err(|e| {
            StoreError::MigrationVerificationFailed {
                sealed: sealed_key_path.to_path_buf(),
                detail: format!("existing sealed key failed verification: {e}"),
            }
        })?;
        if unsealed.as_bytes() != key.as_bytes() {
            return Err(StoreError::MigrationVerificationFailed {
                sealed: sealed_key_path.to_path_buf(),
                detail: "existing sealed key does not match plaintext master key".to_string(),
            });
        }
        fs::remove_file(master_key_path).map_err(|source| StoreError::MasterKeyIo {
            path: master_key_path.to_path_buf(),
            source,
        })?;
        return Ok(LoadedMasterKey {
            key,
            storage: backend.backend_id(),
        });
    }

    let blob = backend.seal_key(key.as_bytes())?;
    write_file_0600_atomic(sealed_key_path, &blob)?;

    // Mandatory round-trip Esys_Load + Esys_Unseal verification against the persisted `.tpm2`
    // BEFORE removing plaintext `master_key_path`. On failure, remove unverified `.tpm2` and
    // preserve plaintext `master_key_path`.
    let verify_res = (|| -> Result<(), StoreError> {
        let persisted = read_sealed_key_blob(sealed_key_path)?;
        let unsealed = backend.unseal_key(&persisted)?;
        if unsealed.as_bytes() != key.as_bytes() {
            return Err(StoreError::MigrationVerificationFailed {
                sealed: sealed_key_path.to_path_buf(),
                detail: "round-trip unseal bytes did not match plaintext master key".to_string(),
            });
        }
        Ok(())
    })();

    if let Err(err) = verify_res {
        let _ = fs::remove_file(sealed_key_path);
        return Err(match err {
            StoreError::MigrationVerificationFailed { .. } => err,
            other => StoreError::MigrationVerificationFailed {
                sealed: sealed_key_path.to_path_buf(),
                detail: other.to_string(),
            },
        });
    }

    fs::remove_file(master_key_path).map_err(|source| StoreError::MasterKeyIo {
        path: master_key_path.to_path_buf(),
        source,
    })?;

    Ok(LoadedMasterKey {
        key,
        storage: backend.backend_id(),
    })
}

pub fn load_master_key_with_policy(
    master_key_path: &Path,
    templates_dir: &Path,
) -> Result<LoadedMasterKey, StoreError> {
    let mode = TpmKeyMode::from_env()?;
    let sealed_key_path = resolve_sealed_key_path(master_key_path, templates_dir);
    let backend = Tss2EsysBackend::new(resolve_tcti_from_env());
    load_master_key_with_backend(master_key_path, &sealed_key_path, mode, &backend)
}

pub fn ensure_master_key_with_policy(
    master_key_path: &Path,
    templates_dir: &Path,
) -> Result<LoadedMasterKey, StoreError> {
    let mode = TpmKeyMode::from_env()?;
    let sealed_key_path = resolve_sealed_key_path(master_key_path, templates_dir);
    let backend = Tss2EsysBackend::new(resolve_tcti_from_env());
    ensure_master_key_with_backend(master_key_path, &sealed_key_path, mode, &backend)
}

pub fn migrate_plaintext_key_to_tpm(
    master_key_path: &Path,
    templates_dir: &Path,
) -> Result<LoadedMasterKey, StoreError> {
    let sealed_key_path = resolve_sealed_key_path(master_key_path, templates_dir);
    let backend = Tss2EsysBackend::new(resolve_tcti_from_env());
    migrate_plaintext_key_with_backend(master_key_path, &sealed_key_path, &backend)
}

/// Filters `K` capture embeddings for outlier consistency (`cosine >= 0.65` to median frame)
/// and computes the L2-normalized centroid (defaults to `"rgb"` modality).
pub fn build_enrolled_template(
    username: &str,
    model_sha256: &str,
    raw_embeddings: &[[f32; 512]],
) -> Result<StoredTemplatePayload, StoreError> {
    build_enrolled_template_with_modality(username, model_sha256, raw_embeddings, "rgb")
}

/// Filters `K` capture embeddings for outlier consistency (`cosine >= 0.65` to median frame),
/// computes the L2-normalized centroid, and tags the template with `"rgb"` or `"ir"`.
pub fn build_enrolled_template_with_modality(
    username: &str,
    model_sha256: &str,
    raw_embeddings: &[[f32; 512]],
    modality: &str,
) -> Result<StoredTemplatePayload, StoreError> {
    validate_username(username)?;
    if raw_embeddings.is_empty() {
        return Err(StoreError::EnrollmentQuality(
            "no enrollment embeddings provided".to_string(),
        ));
    }

    let mut normed = Vec::with_capacity(raw_embeddings.len());
    for raw in raw_embeddings {
        let n = l2_normalize_512(raw)
            .map_err(|e| StoreError::EnrollmentQuality(e.to_string()))?;
        normed.push(n);
    }

    // Select the frame with the highest median cosine similarity to all others.
    let mut best_ref_idx = 0usize;
    let mut best_med = f32::NEG_INFINITY;
    for i in 0..normed.len() {
        let mut sims: Vec<f32> = (0..normed.len())
            .map(|j| cosine_similarity(&normed[i], &normed[j]))
            .collect();
        sims.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med = sims[sims.len() / 2];
        if med > best_med {
            best_med = med;
            best_ref_idx = i;
        }
    }

    let ref_emb = &normed[best_ref_idx];
    let kept: Vec<[f32; 512]> = normed
        .iter()
        .copied()
        .filter(|e| cosine_similarity(ref_emb, e) >= MIN_OUTLIER_COSINE)
        .collect();

    let min_required = if raw_embeddings.len() >= 5 { 3 } else { 1 };
    if kept.len() < min_required {
        return Err(StoreError::EnrollmentQuality(format!(
            "only {}/{} captures passed intra-enrollment consistency (cosine >= {MIN_OUTLIER_COSINE})",
            kept.len(),
            raw_embeddings.len()
        )));
    }

    let mut sum = [0.0f32; 512];
    for emb in &kept {
        for (s, &v) in sum.iter_mut().zip(emb.iter()) {
            *s += v;
        }
    }
    let centroid = l2_normalize_512(&sum)
        .map_err(|e| StoreError::EnrollmentQuality(e.to_string()))?;

    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    Ok(StoredTemplatePayload {
        username: username.to_string(),
        model_sha256: model_sha256.to_string(),
        created_at_unix,
        centroid: centroid.to_vec(),
        embeddings: kept.into_iter().map(|e| e.to_vec()).collect(),
        modality: normalize_template_modality(modality).to_string(),
    })
}

pub fn save_template(
    templates_dir: &Path,
    master_key: &[u8; 32],
    payload: &StoredTemplatePayload,
) -> Result<PathBuf, StoreError> {
    let dst = template_path(templates_dir, &payload.username)?;
    fs::create_dir_all(templates_dir).map_err(|source| StoreError::TemplateIo {
        path: templates_dir.to_path_buf(),
        source,
    })?;

    let json_bytes = serde_json::to_vec(payload)
        .map_err(|e| StoreError::CorruptEnvelope(payload.username.clone(), e.to_string()))?;
    let aad = build_aad(&payload.username, &payload.model_sha256);

    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = ChaCha20Poly1305::new(Key::from_slice(master_key));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &json_bytes,
                aad: &aad,
            },
        )
        .map_err(|e| StoreError::CorruptEnvelope(payload.username.clone(), e.to_string()))?;

    let mut envelope = Vec::with_capacity(8 + 4 + 12 + ciphertext.len());
    envelope.extend_from_slice(MAGIC);
    envelope.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&ciphertext);

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = templates_dir.join(format!(
        ".{}.bin.tmp.{}.{seq}",
        payload.username,
        std::process::id()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|source| StoreError::TemplateIo {
            path: tmp_path.clone(),
            source,
        })?;
    if let Err(source) = file.write_all(&envelope).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(StoreError::TemplateIo {
            path: tmp_path,
            source,
        });
    }
    drop(file);

    fs::rename(&tmp_path, &dst).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        StoreError::TemplateIo {
            path: dst.clone(),
            source,
        }
    })?;
    Ok(dst)
}

pub fn load_template(
    templates_dir: &Path,
    master_key: &[u8; 32],
    username: &str,
    expected_model_sha256: &str,
) -> Result<StoredTemplatePayload, StoreError> {
    let path = template_path(templates_dir, username)?;
    let raw = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(StoreError::TemplateNotFound(username.to_string()));
        }
        Err(source) => return Err(StoreError::TemplateIo { path, source }),
    };

    if raw.len() < 8 + 4 + 12 + 16 {
        return Err(StoreError::CorruptEnvelope(
            username.to_string(),
            "envelope shorter than header+tag".to_string(),
        ));
    }
    if &raw[0..8] != MAGIC {
        return Err(StoreError::CorruptEnvelope(
            username.to_string(),
            "bad magic".to_string(),
        ));
    }
    let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    if version != FORMAT_VERSION {
        return Err(StoreError::CorruptEnvelope(
            username.to_string(),
            format!("unsupported envelope version {version}"),
        ));
    }

    let nonce = Nonce::from_slice(&raw[12..24]);
    let ciphertext = &raw[24..];
    let aad = build_aad(username, expected_model_sha256);

    let cipher = ChaCha20Poly1305::new(Key::from_slice(master_key));
    let plaintext = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| StoreError::DecryptionOrModelMismatch(username.to_string()))?;

    let payload: StoredTemplatePayload = serde_json::from_slice(&plaintext)
        .map_err(|e| StoreError::CorruptEnvelope(username.to_string(), e.to_string()))?;

    if payload.username != username || payload.model_sha256 != expected_model_sha256 {
        return Err(StoreError::DecryptionOrModelMismatch(username.to_string()));
    }
    if payload.centroid.len() != 512 {
        return Err(StoreError::CorruptEnvelope(
            username.to_string(),
            format!("expected 512-d centroid, got {}", payload.centroid.len()),
        ));
    }
    Ok(payload)
}

pub fn template_modality_for_user(
    templates_dir: &Path,
    master_key: &[u8; 32],
    username: &str,
    expected_model_sha256: &str,
) -> Option<String> {
    load_template(templates_dir, master_key, username, expected_model_sha256)
        .ok()
        .map(|t| t.normalized_modality().to_string())
}

pub fn delete_template(templates_dir: &Path, username: &str) -> Result<(), StoreError> {
    let path = template_path(templates_dir, username)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(StoreError::TemplateNotFound(username.to_string()))
        }
        Err(source) => Err(StoreError::TemplateIo { path, source }),
    }
}

pub fn list_enrolled_users(templates_dir: &Path) -> Result<Vec<String>, StoreError> {
    if !templates_dir.exists() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(templates_dir).map_err(|source| StoreError::TemplateIo {
        path: templates_dir.to_path_buf(),
        source,
    })?;
    let mut users = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension().and_then(|e| e.to_str()) == Some("bin")
            && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            && !stem.starts_with('.')
        {
            users.push(stem.to_string());
        }
    }
    users.sort();
    Ok(users)
}
