use std::ffi::{CString, c_char, c_void};
use std::fmt;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::ops::Deref;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering, compiler_fence};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Exact ESYS constants verified against `/usr/include/tss2/tss2_esys.h`.
pub const ESYS_TR_NONE: u32 = 0xfff;
pub const ESYS_TR_PASSWORD: u32 = 0x0ff;
pub const ESYS_TR_RH_OWNER: u32 = 0x101;

const TSS2_RC_SUCCESS: u32 = 0;
const TSS2_BASE_RC_MASK: u32 = 0xffff;
const TSS2_BASE_RC_NO_CONNECTION: u32 = 8;
const TSS2_BASE_RC_IO_ERROR: u32 = 10;
const TSS2_BASE_RC_NOT_PERMITTED: u32 = 12;
const TSS2_BASE_RC_PATH_NOT_FOUND: u32 = 36;
const TSS2_BASE_RC_NO_TPM: u32 = 49;

pub const DEFAULT_TPM_TCTI: &str = "device:/dev/tpmrm0";
pub const MIRUTPM1_MAGIC: &[u8; 8] = b"MIRUTPM1";
pub const MIRUTPM1_VERSION: u8 = 1;
const MAX_TPM2B_WIRE_LEN: usize = 4096;

/// Wire-encoded ECC NIST P-256 Owner SRK `TPM2B_PUBLIC` (verified against `Tss2_MU_TPM2B_PUBLIC_Marshal`):
/// - `type = TPM2_ALG_ECC (0x0023)`, `nameAlg = TPM2_ALG_SHA256 (0x000b)`
/// - `objectAttributes = FIXEDTPM | FIXEDPARENT | SENSITIVEDATAORIGIN | USERWITHAUTH | NODA | RESTRICTED | DECRYPT` (`0x00030472`)
/// - `symmetric = AES-128-CFB`, `scheme = NULL`, `curveID = NIST_P256 (0x0003)`, `kdf = NULL`
const ECC_P256_SRK_PUBLIC_WIRE: &[u8] = &[
    0x00, 0x1a, 0x00, 0x23, 0x00, 0x0b, 0x00, 0x03, 0x04, 0x72, 0x00, 0x00, 0x00, 0x06, 0x00,
    0x80, 0x00, 0x43, 0x00, 0x10, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00,
];

/// Wire-encoded `TPM2_ALG_KEYEDHASH` sealed object `TPM2B_PUBLIC`:
/// - `type = TPM2_ALG_KEYEDHASH (0x0008)`, `nameAlg = TPM2_ALG_SHA256 (0x000b)`
/// - `objectAttributes = FIXEDTPM | FIXEDPARENT | USERWITHAUTH` (`0x00000052`)
/// - `scheme = TPM2_ALG_NULL`
const SEALED_OBJECT_PUBLIC_WIRE: &[u8] = &[
    0x00, 0x0e, 0x00, 0x08, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x52, 0x00, 0x00, 0x00, 0x10, 0x00,
    0x00,
];

/// Wire-encoded empty `TPM2B_SENSITIVE_CREATE` (`userAuth = ""`, `data = ""`).
const EMPTY_SENSITIVE_CREATE_WIRE: &[u8] = &[0x00, 0x04, 0x00, 0x00, 0x00, 0x00];

/// 32-byte key buffer that deterministically wipes its contents using volatile writes on `Drop`.
#[repr(transparent)]
pub struct ZeroizingKey([u8; 32]);

impl ZeroizingKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn from_slice(slice: &[u8]) -> Result<Self, Tpm2Error> {
        if slice.len() != 32 {
            return Err(Tpm2Error::InvalidFormat(format!(
                "expected 32-byte key, got {} bytes",
                slice.len()
            )));
        }
        let mut buf = [0u8; 32];
        buf.copy_from_slice(slice);
        Ok(Self(buf))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn zeroize_in_place(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

impl Clone for ZeroizingKey {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

impl Deref for ZeroizingKey {
    type Target = [u8; 32];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl fmt::Debug for ZeroizingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZeroizingKey([REDACTED])")
    }
}

impl Drop for ZeroizingKey {
    fn drop(&mut self) {
        self.zeroize_in_place();
    }
}

fn zeroize_slice(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` points to valid, aligned, mutable memory owned by `buf`.
        unsafe { ptr::write_volatile(b, 0u8) };
    }
    compiler_fence(Ordering::SeqCst);
}

#[repr(C, align(16))]
struct AlignedTss2Buf([u8; MAX_TPM2B_WIRE_LEN]);

impl AlignedTss2Buf {
    fn zeroed() -> Self {
        Self([0u8; MAX_TPM2B_WIRE_LEN])
    }

    fn as_mut_c_ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }

    fn as_c_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast()
    }
}

impl Drop for AlignedTss2Buf {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

struct ZeroizingVec(Vec<u8>);

impl Drop for ZeroizingVec {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SrkAlgorithm {
    EccP256 = 1,
    Rsa2048 = 2,
}

impl SrkAlgorithm {
    pub fn from_u8(v: u8) -> Result<Self, Tpm2Error> {
        match v {
            1 => Ok(Self::EccP256),
            2 => Ok(Self::Rsa2048),
            other => Err(Tpm2Error::InvalidFormat(format!(
                "unsupported MIRUTPM1 srk_alg {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedBlob {
    pub version: u8,
    pub srk_alg: SrkAlgorithm,
    pub public_bytes: Vec<u8>,
    pub private_bytes: Vec<u8>,
}

pub fn encode_mirutpm1(blob: &SealedBlob) -> Result<Vec<u8>, Tpm2Error> {
    if blob.version != MIRUTPM1_VERSION {
        return Err(Tpm2Error::InvalidFormat(format!(
            "unsupported MIRUTPM1 version {}",
            blob.version
        )));
    }
    if blob.public_bytes.is_empty() || blob.public_bytes.len() > MAX_TPM2B_WIRE_LEN {
        return Err(Tpm2Error::InvalidFormat(format!(
            "invalid MIRUTPM1 public length {}",
            blob.public_bytes.len()
        )));
    }
    if blob.private_bytes.is_empty() || blob.private_bytes.len() > MAX_TPM2B_WIRE_LEN {
        return Err(Tpm2Error::InvalidFormat(format!(
            "invalid MIRUTPM1 private length {}",
            blob.private_bytes.len()
        )));
    }
    let pub_len = u32::try_from(blob.public_bytes.len())
        .map_err(|_| Tpm2Error::InvalidFormat("public blob too large".to_string()))?;
    let priv_len = u32::try_from(blob.private_bytes.len())
        .map_err(|_| Tpm2Error::InvalidFormat("private blob too large".to_string()))?;

    let mut out = Vec::with_capacity(
        8 + 1 + 1 + 2 + 4 + blob.public_bytes.len() + 4 + blob.private_bytes.len(),
    );
    out.extend_from_slice(MIRUTPM1_MAGIC);
    out.push(blob.version);
    out.push(blob.srk_alg as u8);
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&pub_len.to_le_bytes());
    out.extend_from_slice(&blob.public_bytes);
    out.extend_from_slice(&priv_len.to_le_bytes());
    out.extend_from_slice(&blob.private_bytes);
    Ok(out)
}

pub fn decode_mirutpm1(raw: &[u8]) -> Result<SealedBlob, Tpm2Error> {
    if raw.len() < 20 {
        return Err(Tpm2Error::InvalidFormat(
            "MIRUTPM1 blob shorter than header".to_string(),
        ));
    }
    if &raw[0..8] != MIRUTPM1_MAGIC {
        return Err(Tpm2Error::InvalidFormat(
            "bad MIRUTPM1 magic header".to_string(),
        ));
    }
    let version = raw[8];
    if version != MIRUTPM1_VERSION {
        return Err(Tpm2Error::InvalidFormat(format!(
            "unsupported MIRUTPM1 version {version}"
        )));
    }
    let srk_alg = SrkAlgorithm::from_u8(raw[9])?;
    if raw[10..12] != [0, 0] {
        return Err(Tpm2Error::InvalidFormat(
            "non-zero reserved bytes in MIRUTPM1 header".to_string(),
        ));
    }

    let pub_len = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
    if pub_len == 0 || pub_len > MAX_TPM2B_WIRE_LEN {
        return Err(Tpm2Error::InvalidFormat(format!(
            "invalid MIRUTPM1 public length {pub_len}"
        )));
    }
    let pub_end = 16usize
        .checked_add(pub_len)
        .ok_or_else(|| Tpm2Error::InvalidFormat("MIRUTPM1 pub_len overflow".to_string()))?;
    let priv_len_end = pub_end
        .checked_add(4)
        .ok_or_else(|| Tpm2Error::InvalidFormat("MIRUTPM1 priv_len overflow".to_string()))?;
    if raw.len() < priv_len_end {
        return Err(Tpm2Error::InvalidFormat(
            "truncated MIRUTPM1 public payload".to_string(),
        ));
    }
    let public_bytes = raw[16..pub_end].to_vec();

    let priv_len = u32::from_le_bytes([
        raw[pub_end],
        raw[pub_end + 1],
        raw[pub_end + 2],
        raw[pub_end + 3],
    ]) as usize;
    if priv_len == 0 || priv_len > MAX_TPM2B_WIRE_LEN {
        return Err(Tpm2Error::InvalidFormat(format!(
            "invalid MIRUTPM1 private length {priv_len}"
        )));
    }
    let priv_end = priv_len_end
        .checked_add(priv_len)
        .ok_or_else(|| Tpm2Error::InvalidFormat("MIRUTPM1 priv_end overflow".to_string()))?;
    if raw.len() != priv_end {
        return Err(Tpm2Error::InvalidFormat(format!(
            "MIRUTPM1 length mismatch: expected {priv_end}, got {}",
            raw.len()
        )));
    }
    let private_bytes = raw[priv_len_end..priv_end].to_vec();

    Ok(SealedBlob {
        version,
        srk_alg,
        public_bytes,
        private_bytes,
    })
}

#[derive(Debug, Error)]
pub enum Tpm2Error {
    #[error("TPM 2.0 libraries unavailable: {0}")]
    LibraryUnavailable(String),
    #[error("TPM 2.0 device access denied ({tcti}): {detail}")]
    DeviceAccessDenied { tcti: String, detail: String },
    #[error("TPM 2.0 device unavailable ({tcti}): {detail}")]
    DeviceUnavailable { tcti: String, detail: String },
    #[error("TPM 2.0 {op} failed with TSS2_RC=0x{rc:08x}: {detail}")]
    Tss2Call {
        op: &'static str,
        rc: u32,
        detail: String,
    },
    #[error("invalid TPM sealed key format: {0}")]
    InvalidFormat(String),
    #[error("TPM I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl Tpm2Error {
    /// Returns `true` only when the TPM subsystem/device is absent or inaccessible
    /// (for `TpmKeyMode::Auto` fresh-install fallback when `.tpm2` does not yet exist).
    pub fn is_unavailable_or_eacces(&self) -> bool {
        matches!(
            self,
            Self::LibraryUnavailable(_)
                | Self::DeviceAccessDenied { .. }
                | Self::DeviceUnavailable { .. }
        )
    }
}

pub trait TpmSealBackend: Send + Sync {
    fn backend_id(&self) -> String;
    fn get_random_32(&self) -> Result<ZeroizingKey, Tpm2Error>;
    fn seal_key(&self, key: &[u8; 32]) -> Result<Vec<u8>, Tpm2Error>;
    fn unseal_key(&self, blob: &[u8]) -> Result<ZeroizingKey, Tpm2Error>;
}

type TctiLdrInitializeFn =
    unsafe extern "C" fn(name_conf: *const c_char, context: *mut *mut c_void) -> u32;
type TctiLdrFinalizeFn = unsafe extern "C" fn(context: *mut *mut c_void);

type EsysInitializeFn = unsafe extern "C" fn(
    esys_context: *mut *mut c_void,
    tcti: *mut c_void,
    abi_version: *mut c_void,
) -> u32;
type EsysFinalizeFn = unsafe extern "C" fn(context: *mut *mut c_void);
type EsysFreeFn = unsafe extern "C" fn(ptr: *mut c_void);
type EsysFlushContextFn = unsafe extern "C" fn(esys_context: *mut c_void, flush_handle: u32) -> u32;
type EsysGetRandomFn = unsafe extern "C" fn(
    esys_context: *mut c_void,
    shandle1: u32,
    shandle2: u32,
    shandle3: u32,
    bytes_requested: u16,
    random_bytes: *mut *mut c_void,
) -> u32;
type EsysCreatePrimaryFn = unsafe extern "C" fn(
    esys_context: *mut c_void,
    primary_handle: u32,
    shandle1: u32,
    shandle2: u32,
    shandle3: u32,
    in_sensitive: *const c_void,
    in_public: *const c_void,
    outside_info: *const c_void,
    creation_pcr: *const c_void,
    object_handle: *mut u32,
    out_public: *mut *mut c_void,
    creation_data: *mut *mut c_void,
    creation_hash: *mut *mut c_void,
    creation_ticket: *mut *mut c_void,
) -> u32;
type EsysCreateFn = unsafe extern "C" fn(
    esys_context: *mut c_void,
    parent_handle: u32,
    shandle1: u32,
    shandle2: u32,
    shandle3: u32,
    in_sensitive: *const c_void,
    in_public: *const c_void,
    outside_info: *const c_void,
    creation_pcr: *const c_void,
    out_private: *mut *mut c_void,
    out_public: *mut *mut c_void,
    creation_data: *mut *mut c_void,
    creation_hash: *mut *mut c_void,
    creation_ticket: *mut *mut c_void,
) -> u32;
type EsysLoadFn = unsafe extern "C" fn(
    esys_context: *mut c_void,
    parent_handle: u32,
    shandle1: u32,
    shandle2: u32,
    shandle3: u32,
    in_private: *const c_void,
    in_public: *const c_void,
    object_handle: *mut u32,
) -> u32;
type EsysUnsealFn = unsafe extern "C" fn(
    esys_context: *mut c_void,
    item_handle: u32,
    shandle1: u32,
    shandle2: u32,
    shandle3: u32,
    out_data: *mut *mut c_void,
) -> u32;

type MuMarshalFn = unsafe extern "C" fn(
    src: *const c_void,
    buffer: *mut u8,
    buffer_size: usize,
    offset: *mut usize,
) -> u32;
type MuUnmarshalFn = unsafe extern "C" fn(
    buffer: *const u8,
    buffer_size: usize,
    offset: *mut usize,
    dest: *mut c_void,
) -> u32;

struct Tss2Symbols {
    _esys_lib: *mut c_void,
    _tctildr_lib: *mut c_void,
    _mu_lib: *mut c_void,
    tcti_init: TctiLdrInitializeFn,
    tcti_finalize: TctiLdrFinalizeFn,
    esys_init: EsysInitializeFn,
    esys_finalize: EsysFinalizeFn,
    esys_free: EsysFreeFn,
    esys_flush_context: EsysFlushContextFn,
    esys_get_random: EsysGetRandomFn,
    esys_create_primary: EsysCreatePrimaryFn,
    esys_create: EsysCreateFn,
    esys_load: EsysLoadFn,
    esys_unseal: EsysUnsealFn,
    mu_public_marshal: MuMarshalFn,
    mu_public_unmarshal: MuUnmarshalFn,
    mu_private_marshal: MuMarshalFn,
    mu_private_unmarshal: MuUnmarshalFn,
    mu_sensitive_create_unmarshal: MuUnmarshalFn,
    mu_digest_marshal: MuMarshalFn,
    mu_sensitive_data_marshal: MuMarshalFn,
    mu_data_unmarshal: MuUnmarshalFn,
    mu_pcr_selection_unmarshal: MuUnmarshalFn,
}

// SAFETY: loaded ELF shared library handles and function pointers are process-global
// and thread-safe for read-only symbol lookup/calls (each operation uses its own ESYS/TCTI context).
unsafe impl Send for Tss2Symbols {}
unsafe impl Sync for Tss2Symbols {}

static TSS2_SYMBOLS: OnceLock<Result<Tss2Symbols, String>> = OnceLock::new();

fn dlopen_so(name: &str) -> Result<*mut c_void, String> {
    let cname = CString::new(name).map_err(|e| format!("invalid library name {name}: {e}"))?;
    // SAFETY: `cname` is a valid NUL-terminated string; `RTLD_NOW | RTLD_LOCAL` avoids polluting global symbols.
    let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        // SAFETY: `dlerror()` returns thread-local diagnostic or NULL.
        let err_ptr = unsafe { libc::dlerror() };
        let detail = if err_ptr.is_null() {
            "unknown dlopen error".to_string()
        } else {
            // SAFETY: `dlerror()` returns valid NUL-terminated C string when non-null.
            unsafe { std::ffi::CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        return Err(format!("dlopen({name}) failed: {detail}"));
    }
    Ok(handle)
}

unsafe fn dlsym_fn<T: Copy>(lib: *mut c_void, sym: &str) -> Result<T, String> {
    let csym = CString::new(sym).map_err(|e| format!("invalid symbol {sym}: {e}"))?;
    // SAFETY: clears thread-local dlerror before dlsym.
    unsafe { libc::dlerror() };
    // SAFETY: `lib` is a valid dlopen handle and `csym` is NUL-terminated.
    let raw = unsafe { libc::dlsym(lib, csym.as_ptr()) };
    // SAFETY: reads thread-local dlerror after dlsym.
    let err_ptr = unsafe { libc::dlerror() };
    if !err_ptr.is_null() || raw.is_null() {
        let detail = if err_ptr.is_null() {
            "symbol resolved to NULL".to_string()
        } else {
            // SAFETY: `dlerror()` returns valid C string when non-null.
            unsafe { std::ffi::CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        return Err(format!("dlsym({sym}) failed: {detail}"));
    }
    // SAFETY: caller guarantees `T` matches the exact C ABI function pointer type of `sym`.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&raw) })
}

fn load_tss2_symbols() -> Result<&'static Tss2Symbols, Tpm2Error> {
    let res = TSS2_SYMBOLS.get_or_init(|| {
        let esys_lib = dlopen_so("libtss2-esys.so.0")?;
        let tctildr_lib = dlopen_so("libtss2-tctildr.so.0")?;
        let mu_lib = dlopen_so("libtss2-mu.so.0")?;

        // SAFETY: function signatures verified directly against `/usr/include/tss2/tss2_{esys,tctildr,mu}.h`.
        unsafe {
            Ok(Tss2Symbols {
                _esys_lib: esys_lib,
                _tctildr_lib: tctildr_lib,
                _mu_lib: mu_lib,
                tcti_init: dlsym_fn(tctildr_lib, "Tss2_TctiLdr_Initialize")?,
                tcti_finalize: dlsym_fn(tctildr_lib, "Tss2_TctiLdr_Finalize")?,
                esys_init: dlsym_fn(esys_lib, "Esys_Initialize")?,
                esys_finalize: dlsym_fn(esys_lib, "Esys_Finalize")?,
                esys_free: dlsym_fn(esys_lib, "Esys_Free")?,
                esys_flush_context: dlsym_fn(esys_lib, "Esys_FlushContext")?,
                esys_get_random: dlsym_fn(esys_lib, "Esys_GetRandom")?,
                esys_create_primary: dlsym_fn(esys_lib, "Esys_CreatePrimary")?,
                esys_create: dlsym_fn(esys_lib, "Esys_Create")?,
                esys_load: dlsym_fn(esys_lib, "Esys_Load")?,
                esys_unseal: dlsym_fn(esys_lib, "Esys_Unseal")?,
                mu_public_marshal: dlsym_fn(mu_lib, "Tss2_MU_TPM2B_PUBLIC_Marshal")?,
                mu_public_unmarshal: dlsym_fn(mu_lib, "Tss2_MU_TPM2B_PUBLIC_Unmarshal")?,
                mu_private_marshal: dlsym_fn(mu_lib, "Tss2_MU_TPM2B_PRIVATE_Marshal")?,
                mu_private_unmarshal: dlsym_fn(mu_lib, "Tss2_MU_TPM2B_PRIVATE_Unmarshal")?,
                mu_sensitive_create_unmarshal: dlsym_fn(
                    mu_lib,
                    "Tss2_MU_TPM2B_SENSITIVE_CREATE_Unmarshal",
                )?,
                mu_digest_marshal: dlsym_fn(mu_lib, "Tss2_MU_TPM2B_DIGEST_Marshal")?,
                mu_sensitive_data_marshal: dlsym_fn(
                    mu_lib,
                    "Tss2_MU_TPM2B_SENSITIVE_DATA_Marshal",
                )?,
                mu_data_unmarshal: dlsym_fn(mu_lib, "Tss2_MU_TPM2B_DATA_Unmarshal")?,
                mu_pcr_selection_unmarshal: dlsym_fn(
                    mu_lib,
                    "Tss2_MU_TPML_PCR_SELECTION_Unmarshal",
                )?,
            })
        }
    });
    res.as_ref()
        .map_err(|msg| Tpm2Error::LibraryUnavailable(msg.clone()))
}

struct TctiGuard<'a> {
    syms: &'a Tss2Symbols,
    ctx: *mut c_void,
}

impl<'a> Drop for TctiGuard<'a> {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: `self.ctx` was initialized by `Tss2_TctiLdr_Initialize`.
            unsafe { (self.syms.tcti_finalize)(&mut self.ctx) };
        }
    }
}

struct EsysGuard<'a> {
    syms: &'a Tss2Symbols,
    ctx: *mut c_void,
}

impl<'a> Drop for EsysGuard<'a> {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: `self.ctx` was initialized by `Esys_Initialize`.
            unsafe { (self.syms.esys_finalize)(&mut self.ctx) };
        }
    }
}

struct EsysHandleGuard<'a> {
    syms: &'a Tss2Symbols,
    esys_ctx: *mut c_void,
    handle: u32,
}

impl<'a> Drop for EsysHandleGuard<'a> {
    fn drop(&mut self) {
        if self.handle != ESYS_TR_NONE && !self.esys_ctx.is_null() {
            // SAFETY: `esys_ctx` outlives this guard and `handle` is an active ESYS transient handle.
            let _ = unsafe { (self.syms.esys_flush_context)(self.esys_ctx, self.handle) };
            self.handle = ESYS_TR_NONE;
        }
    }
}

struct EsysAllocGuard<'a> {
    syms: &'a Tss2Symbols,
    ptr: *mut c_void,
    wipe_bytes: usize,
}

impl<'a> Drop for EsysAllocGuard<'a> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if self.wipe_bytes > 0 {
                // SAFETY: caller provides exact size of the TSS2-allocated buffer when wiping sensitive memory.
                let slice =
                    unsafe { std::slice::from_raw_parts_mut(self.ptr.cast::<u8>(), self.wipe_bytes) };
                zeroize_slice(slice);
            }
            // SAFETY: `ptr` was allocated by `Esys_*`.
            unsafe { (self.syms.esys_free)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

struct Tss2Session<'a> {
    syms: &'a Tss2Symbols,
    // Field order is load-bearing: `esys` MUST drop before `tcti` so `Esys_Finalize`
    // completes before `Tss2_TctiLdr_Finalize`.
    esys: EsysGuard<'a>,
    _tcti: TctiGuard<'a>,
}

impl<'a> Tss2Session<'a> {
    fn open(tcti_spec: &str) -> Result<Self, Tpm2Error> {
        let syms = load_tss2_symbols()?;

        if let Some(dev_path) = tcti_spec.strip_prefix("device:") {
            match OpenOptions::new().read(true).write(true).open(dev_path) {
                Ok(f) => drop(f),
                Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                    return Err(Tpm2Error::DeviceAccessDenied {
                        tcti: tcti_spec.to_string(),
                        detail: e.to_string(),
                    });
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    return Err(Tpm2Error::DeviceUnavailable {
                        tcti: tcti_spec.to_string(),
                        detail: e.to_string(),
                    });
                }
                Err(e) => {
                    return Err(Tpm2Error::DeviceUnavailable {
                        tcti: tcti_spec.to_string(),
                        detail: e.to_string(),
                    });
                }
            }
        }

        let c_tcti = CString::new(tcti_spec).map_err(|e| {
            Tpm2Error::InvalidFormat(format!("invalid TCTI string '{tcti_spec}': {e}"))
        })?;
        let mut tcti_ctx: *mut c_void = ptr::null_mut();
        // SAFETY: `c_tcti` is NUL-terminated and `tcti_ctx` is a valid out-pointer.
        let rc = unsafe { (syms.tcti_init)(c_tcti.as_ptr(), &mut tcti_ctx) };
        if rc != TSS2_RC_SUCCESS || tcti_ctx.is_null() {
            let base = rc & TSS2_BASE_RC_MASK;
            return Err(match base {
                TSS2_BASE_RC_NOT_PERMITTED => Tpm2Error::DeviceAccessDenied {
                    tcti: tcti_spec.to_string(),
                    detail: format!("Tss2_TctiLdr_Initialize returned 0x{rc:08x}"),
                },
                TSS2_BASE_RC_IO_ERROR
                | TSS2_BASE_RC_NO_CONNECTION
                | TSS2_BASE_RC_PATH_NOT_FOUND
                | TSS2_BASE_RC_NO_TPM => Tpm2Error::DeviceUnavailable {
                    tcti: tcti_spec.to_string(),
                    detail: format!("Tss2_TctiLdr_Initialize returned 0x{rc:08x}"),
                },
                _ => Tpm2Error::Tss2Call {
                    op: "Tss2_TctiLdr_Initialize",
                    rc,
                    detail: format!("failed to initialize TCTI '{tcti_spec}'"),
                },
            });
        }
        let tcti_guard = TctiGuard {
            syms,
            ctx: tcti_ctx,
        };

        let mut esys_ctx: *mut c_void = ptr::null_mut();
        // SAFETY: `tcti_guard.ctx` is valid and `abiVersion = NULL` uses the library default ABI.
        let rc = unsafe { (syms.esys_init)(&mut esys_ctx, tcti_guard.ctx, ptr::null_mut()) };
        if rc != TSS2_RC_SUCCESS || esys_ctx.is_null() {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_Initialize",
                rc,
                detail: "failed to initialize ESYS context".to_string(),
            });
        }
        let esys_guard = EsysGuard {
            syms,
            ctx: esys_ctx,
        };

        Ok(Self {
            syms,
            esys: esys_guard,
            _tcti: tcti_guard,
        })
    }

    fn unmarshal_with(&self, op: &'static str, f: MuUnmarshalFn, wire: &[u8]) -> Result<AlignedTss2Buf, Tpm2Error> {
        let mut dest = AlignedTss2Buf::zeroed();
        let mut offset: usize = 0;
        // SAFETY: `wire` and 4 KiB 16-byte-aligned `dest` are valid for `Tss2_MU_*_Unmarshal`.
        let rc = unsafe { f(wire.as_ptr(), wire.len(), &mut offset, dest.as_mut_c_ptr()) };
        if rc != TSS2_RC_SUCCESS {
            return Err(Tpm2Error::Tss2Call {
                op,
                rc,
                detail: format!("unmarshal failed at offset {offset}"),
            });
        }
        if offset != wire.len() {
            return Err(Tpm2Error::InvalidFormat(format!(
                "{op} consumed {offset} of {} bytes",
                wire.len()
            )));
        }
        Ok(dest)
    }

    fn marshal_with(
        &self,
        op: &'static str,
        f: MuMarshalFn,
        src: *const c_void,
    ) -> Result<Vec<u8>, Tpm2Error> {
        let mut out = AlignedTss2Buf::zeroed();
        let mut offset: usize = 0;
        // SAFETY: `src` is a valid TSS2 struct allocated by `Esys_*`, `out` is 4 KiB aligned.
        let rc = unsafe { f(src, out.0.as_mut_ptr(), out.0.len(), &mut offset) };
        if rc != TSS2_RC_SUCCESS {
            return Err(Tpm2Error::Tss2Call {
                op,
                rc,
                detail: "marshal failed".to_string(),
            });
        }
        Ok(out.0[..offset].to_vec())
    }

    fn create_owner_ecc_srk(&self) -> Result<EsysHandleGuard<'a>, Tpm2Error> {
        let sens_buf = self.unmarshal_with(
            "Tss2_MU_TPM2B_SENSITIVE_CREATE_Unmarshal",
            self.syms.mu_sensitive_create_unmarshal,
            EMPTY_SENSITIVE_CREATE_WIRE,
        )?;
        let pub_buf = self.unmarshal_with(
            "Tss2_MU_TPM2B_PUBLIC_Unmarshal",
            self.syms.mu_public_unmarshal,
            ECC_P256_SRK_PUBLIC_WIRE,
        )?;
        let outside_info = self.unmarshal_with(
            "Tss2_MU_TPM2B_DATA_Unmarshal",
            self.syms.mu_data_unmarshal,
            &[0x00, 0x00],
        )?;
        let creation_pcr = self.unmarshal_with(
            "Tss2_MU_TPML_PCR_SELECTION_Unmarshal",
            self.syms.mu_pcr_selection_unmarshal,
            &[0x00, 0x00, 0x00, 0x00],
        )?;

        let mut srk_handle: u32 = ESYS_TR_NONE;
        // SAFETY: all input structures were populated via official `libtss2-mu` unmarshalers
        // into 4 KiB aligned buffers; optional out-pointers are NULL per `tss2_esys.h`.
        let rc = unsafe {
            (self.syms.esys_create_primary)(
                self.esys.ctx,
                ESYS_TR_RH_OWNER,
                ESYS_TR_PASSWORD,
                ESYS_TR_NONE,
                ESYS_TR_NONE,
                sens_buf.as_c_ptr(),
                pub_buf.as_c_ptr(),
                outside_info.as_c_ptr(),
                creation_pcr.as_c_ptr(),
                &mut srk_handle,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if rc != TSS2_RC_SUCCESS || srk_handle == ESYS_TR_NONE {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_CreatePrimary",
                rc,
                detail: "failed to create ECC P-256 Owner SRK".to_string(),
            });
        }
        Ok(EsysHandleGuard {
            syms: self.syms,
            esys_ctx: self.esys.ctx,
            handle: srk_handle,
        })
    }
}

/// Real TPM 2.0 sealing/unsealing backend using dynamically loaded `libtss2-esys.so.0`,
/// `libtss2-tctildr.so.0`, and `libtss2-mu.so.0`.
#[derive(Debug, Clone)]
pub struct Tss2EsysBackend {
    tcti: String,
}

impl Tss2EsysBackend {
    pub fn new(tcti: impl Into<String>) -> Self {
        Self { tcti: tcti.into() }
    }

    pub fn tcti(&self) -> &str {
        &self.tcti
    }
}

impl Default for Tss2EsysBackend {
    fn default() -> Self {
        Self::new(DEFAULT_TPM_TCTI)
    }
}

impl TpmSealBackend for Tss2EsysBackend {
    fn backend_id(&self) -> String {
        if let Some(dev) = self.tcti.strip_prefix("device:") {
            format!("tpm2:{dev}")
        } else {
            format!("tpm2:{}", self.tcti)
        }
    }

    fn get_random_32(&self) -> Result<ZeroizingKey, Tpm2Error> {
        let session = Tss2Session::open(&self.tcti)?;
        let mut random_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `session.esys.ctx` is initialized and `random_ptr` is a valid out-pointer.
        let rc = unsafe {
            (session.syms.esys_get_random)(
                session.esys.ctx,
                ESYS_TR_NONE,
                ESYS_TR_NONE,
                ESYS_TR_NONE,
                32,
                &mut random_ptr,
            )
        };
        let _alloc_guard = EsysAllocGuard {
            syms: session.syms,
            ptr: random_ptr,
            wipe_bytes: 2 + 32,
        };
        if rc != TSS2_RC_SUCCESS || random_ptr.is_null() {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_GetRandom",
                rc,
                detail: "TPM RNG failed to return 32 bytes".to_string(),
            });
        }

        let wire = ZeroizingVec(session.marshal_with(
            "Tss2_MU_TPM2B_DIGEST_Marshal",
            session.syms.mu_digest_marshal,
            random_ptr,
        )?);
        if wire.0.len() < 2 {
            return Err(Tpm2Error::InvalidFormat(
                "short TPM2B_DIGEST from Esys_GetRandom".to_string(),
            ));
        }
        let len = u16::from_be_bytes([wire.0[0], wire.0[1]]) as usize;
        if len != 32 || wire.0.len() != 2 + len {
            return Err(Tpm2Error::InvalidFormat(format!(
                "expected 32 random bytes from TPM, got {len}"
            )));
        }
        ZeroizingKey::from_slice(&wire.0[2..34])
    }

    fn seal_key(&self, key: &[u8; 32]) -> Result<Vec<u8>, Tpm2Error> {
        let session = Tss2Session::open(&self.tcti)?;
        let srk_guard = session.create_owner_ecc_srk()?;

        let mut sens_wire = ZeroizingVec(Vec::with_capacity(2 + 2 + 2 + 32));
        // TPM2B_SENSITIVE_CREATE: size(36) | userAuth(0) | data(32, key)
        sens_wire.0.extend_from_slice(&(36u16).to_be_bytes());
        sens_wire.0.extend_from_slice(&(0u16).to_be_bytes());
        sens_wire.0.extend_from_slice(&(32u16).to_be_bytes());
        sens_wire.0.extend_from_slice(key);

        let sens_buf = session.unmarshal_with(
            "Tss2_MU_TPM2B_SENSITIVE_CREATE_Unmarshal",
            session.syms.mu_sensitive_create_unmarshal,
            &sens_wire.0,
        )?;
        let pub_buf = session.unmarshal_with(
            "Tss2_MU_TPM2B_PUBLIC_Unmarshal",
            session.syms.mu_public_unmarshal,
            SEALED_OBJECT_PUBLIC_WIRE,
        )?;
        let outside_info = session.unmarshal_with(
            "Tss2_MU_TPM2B_DATA_Unmarshal",
            session.syms.mu_data_unmarshal,
            &[0x00, 0x00],
        )?;
        let creation_pcr = session.unmarshal_with(
            "Tss2_MU_TPML_PCR_SELECTION_Unmarshal",
            session.syms.mu_pcr_selection_unmarshal,
            &[0x00, 0x00, 0x00, 0x00],
        )?;

        let mut out_private: *mut c_void = ptr::null_mut();
        let mut out_public: *mut c_void = ptr::null_mut();
        // SAFETY: `srk_guard.handle` is a live ECC P-256 SRK handle and all inputs are MU-unmarshaled.
        let rc = unsafe {
            (session.syms.esys_create)(
                session.esys.ctx,
                srk_guard.handle,
                ESYS_TR_PASSWORD,
                ESYS_TR_NONE,
                ESYS_TR_NONE,
                sens_buf.as_c_ptr(),
                pub_buf.as_c_ptr(),
                outside_info.as_c_ptr(),
                creation_pcr.as_c_ptr(),
                &mut out_private,
                &mut out_public,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let _priv_guard = EsysAllocGuard {
            syms: session.syms,
            ptr: out_private,
            wipe_bytes: 0,
        };
        let _pub_guard = EsysAllocGuard {
            syms: session.syms,
            ptr: out_public,
            wipe_bytes: 0,
        };
        if rc != TSS2_RC_SUCCESS || out_private.is_null() || out_public.is_null() {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_Create",
                rc,
                detail: "failed to seal 32-byte key under Owner SRK".to_string(),
            });
        }

        let public_bytes = session.marshal_with(
            "Tss2_MU_TPM2B_PUBLIC_Marshal",
            session.syms.mu_public_marshal,
            out_public,
        )?;
        let private_bytes = session.marshal_with(
            "Tss2_MU_TPM2B_PRIVATE_Marshal",
            session.syms.mu_private_marshal,
            out_private,
        )?;

        encode_mirutpm1(&SealedBlob {
            version: MIRUTPM1_VERSION,
            srk_alg: SrkAlgorithm::EccP256,
            public_bytes,
            private_bytes,
        })
    }

    fn unseal_key(&self, blob: &[u8]) -> Result<ZeroizingKey, Tpm2Error> {
        let parsed = decode_mirutpm1(blob)?;
        if parsed.srk_alg != SrkAlgorithm::EccP256 {
            return Err(Tpm2Error::InvalidFormat(format!(
                "unsupported SRK algorithm {:?} (expected EccP256)",
                parsed.srk_alg
            )));
        }

        let session = Tss2Session::open(&self.tcti)?;
        let in_public = session.unmarshal_with(
            "Tss2_MU_TPM2B_PUBLIC_Unmarshal",
            session.syms.mu_public_unmarshal,
            &parsed.public_bytes,
        )?;
        let in_private = session.unmarshal_with(
            "Tss2_MU_TPM2B_PRIVATE_Unmarshal",
            session.syms.mu_private_unmarshal,
            &parsed.private_bytes,
        )?;

        let srk_guard = session.create_owner_ecc_srk()?;
        let mut sealed_handle: u32 = ESYS_TR_NONE;
        // SAFETY: `srk_guard.handle` is valid and `in_private`/`in_public` were MU-unmarshaled.
        let rc = unsafe {
            (session.syms.esys_load)(
                session.esys.ctx,
                srk_guard.handle,
                ESYS_TR_PASSWORD,
                ESYS_TR_NONE,
                ESYS_TR_NONE,
                in_private.as_c_ptr(),
                in_public.as_c_ptr(),
                &mut sealed_handle,
            )
        };
        let _sealed_guard = EsysHandleGuard {
            syms: session.syms,
            esys_ctx: session.esys.ctx,
            handle: sealed_handle,
        };
        if rc != TSS2_RC_SUCCESS || sealed_handle == ESYS_TR_NONE {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_Load",
                rc,
                detail: "failed to load sealed key object under Owner SRK".to_string(),
            });
        }

        let mut unsealed_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `sealed_handle` is loaded in `session.esys.ctx`.
        let rc = unsafe {
            (session.syms.esys_unseal)(
                session.esys.ctx,
                sealed_handle,
                ESYS_TR_PASSWORD,
                ESYS_TR_NONE,
                ESYS_TR_NONE,
                &mut unsealed_ptr,
            )
        };
        let _unsealed_guard = EsysAllocGuard {
            syms: session.syms,
            ptr: unsealed_ptr,
            wipe_bytes: 2 + 32,
        };
        if rc != TSS2_RC_SUCCESS || unsealed_ptr.is_null() {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_Unseal",
                rc,
                detail: "failed to unseal 32-byte key from TPM object".to_string(),
            });
        }

        let wire = ZeroizingVec(session.marshal_with(
            "Tss2_MU_TPM2B_SENSITIVE_DATA_Marshal",
            session.syms.mu_sensitive_data_marshal,
            unsealed_ptr,
        )?);
        if wire.0.len() < 2 {
            return Err(Tpm2Error::InvalidFormat(
                "short TPM2B_SENSITIVE_DATA from Esys_Unseal".to_string(),
            ));
        }
        let len = u16::from_be_bytes([wire.0[0], wire.0[1]]) as usize;
        if len != 32 || wire.0.len() != 2 + len {
            return Err(Tpm2Error::InvalidFormat(format!(
                "expected 32 unsealed bytes from TPM, got {len}"
            )));
        }
        ZeroizingKey::from_slice(&wire.0[2..34])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockTpmFailure {
    AccessDenied,
    DeviceMissing,
    LibraryMissing,
    UnsealError,
    RngError,
}

/// Deterministic software `TpmSealBackend` for CI / non-root tests.
/// Uses `MIRUTPM1` framing with authenticated ChaCha20-Poly1305 wrapping keyed by `seed`.
pub struct MockTpmBackend {
    id: String,
    seed: [u8; 32],
    failure: Option<MockTpmFailure>,
    unseal_failure: bool,
    rng_counter: AtomicU64,
}

impl MockTpmBackend {
    pub fn new(seed: [u8; 32]) -> Self {
        Self {
            id: "tpm2:mock".to_string(),
            seed,
            failure: None,
            unseal_failure: false,
            rng_counter: AtomicU64::new(1),
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    pub fn with_failure(mut self, failure: MockTpmFailure) -> Self {
        self.failure = Some(failure);
        self
    }

    pub fn with_unseal_failure(mut self, fail: bool) -> Self {
        self.unseal_failure = fail;
        self
    }

    fn check_failure(&self) -> Result<(), Tpm2Error> {
        match self.failure {
            Some(MockTpmFailure::AccessDenied) => Err(Tpm2Error::DeviceAccessDenied {
                tcti: "device:/dev/tpmrm0".to_string(),
                detail: "Permission denied (os error 13)".to_string(),
            }),
            Some(MockTpmFailure::DeviceMissing) => Err(Tpm2Error::DeviceUnavailable {
                tcti: "device:/dev/tpmrm0".to_string(),
                detail: "No such file or directory (os error 2)".to_string(),
            }),
            Some(MockTpmFailure::LibraryMissing) => Err(Tpm2Error::LibraryUnavailable(
                "libtss2-esys.so.0: cannot open shared object file".to_string(),
            )),
            Some(MockTpmFailure::UnsealError) => Err(Tpm2Error::Tss2Call {
                op: "Esys_Unseal",
                rc: 0x0000_01df,
                detail: "simulated unseal failure".to_string(),
            }),
            Some(MockTpmFailure::RngError) => Err(Tpm2Error::Tss2Call {
                op: "Esys_GetRandom",
                rc: 0x0000_0100,
                detail: "simulated RNG failure".to_string(),
            }),
            None => Ok(()),
        }
    }
}

impl TpmSealBackend for MockTpmBackend {
    fn backend_id(&self) -> String {
        self.id.clone()
    }

    fn get_random_32(&self) -> Result<ZeroizingKey, Tpm2Error> {
        self.check_failure()?;
        let ctr = self.rng_counter.fetch_add(1, Ordering::Relaxed);
        let mut h = Sha256::new();
        h.update(b"MIRU-MOCK-RNG-V1");
        h.update(self.seed);
        h.update(ctr.to_le_bytes());
        let digest = h.finalize();
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        Ok(ZeroizingKey::new(key))
    }

    fn seal_key(&self, key: &[u8; 32]) -> Result<Vec<u8>, Tpm2Error> {
        self.check_failure()?;
        let ctr = self.rng_counter.fetch_add(1, Ordering::Relaxed);
        let mut nonce_hash = Sha256::new();
        nonce_hash.update(b"MIRU-MOCK-NONCE-V1");
        nonce_hash.update(self.seed);
        nonce_hash.update(ctr.to_le_bytes());
        nonce_hash.update(key);
        let nonce_digest = nonce_hash.finalize();
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&nonce_digest[..12]);

        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.seed));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: key,
                    aad: b"MIRUTPM1-MOCK-ECC-P256",
                },
            )
            .map_err(|_| Tpm2Error::Tss2Call {
                op: "Esys_Create",
                rc: 0x0007_0001,
                detail: "mock AEAD seal failed".to_string(),
            })?;

        let mut public_bytes = Vec::with_capacity(SEALED_OBJECT_PUBLIC_WIRE.len() + nonce.len());
        public_bytes.extend_from_slice(SEALED_OBJECT_PUBLIC_WIRE);
        public_bytes.extend_from_slice(&nonce);

        encode_mirutpm1(&SealedBlob {
            version: MIRUTPM1_VERSION,
            srk_alg: SrkAlgorithm::EccP256,
            public_bytes,
            private_bytes: ciphertext,
        })
    }

    fn unseal_key(&self, blob: &[u8]) -> Result<ZeroizingKey, Tpm2Error> {
        self.check_failure()?;
        if self.unseal_failure {
            return Err(Tpm2Error::Tss2Call {
                op: "Esys_Unseal",
                rc: 0x0000_01df,
                detail: "simulated unseal verification failure".to_string(),
            });
        }
        let parsed = decode_mirutpm1(blob)?;
        if parsed.srk_alg != SrkAlgorithm::EccP256 {
            return Err(Tpm2Error::InvalidFormat(format!(
                "unsupported SRK algorithm {:?}",
                parsed.srk_alg
            )));
        }
        if parsed.public_bytes.len() != SEALED_OBJECT_PUBLIC_WIRE.len() + 12
            || !parsed.public_bytes.starts_with(SEALED_OBJECT_PUBLIC_WIRE)
        {
            return Err(Tpm2Error::InvalidFormat(
                "tampered mock TPM2B_PUBLIC payload".to_string(),
            ));
        }
        let nonce = &parsed.public_bytes[SEALED_OBJECT_PUBLIC_WIRE.len()..];
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.seed));
        let plaintext = ZeroizingVec(
            cipher
                .decrypt(
                    Nonce::from_slice(nonce),
                    Payload {
                        msg: &parsed.private_bytes,
                        aad: b"MIRUTPM1-MOCK-ECC-P256",
                    },
                )
                .map_err(|_| Tpm2Error::Tss2Call {
                    op: "Esys_Unseal",
                    rc: 0x0000_0996,
                    detail: "TPM HMAC/unseal check failed (wrong TPM seed or tampered blob)"
                        .to_string(),
                })?,
        );
        ZeroizingKey::from_slice(&plaintext.0)
    }
}
