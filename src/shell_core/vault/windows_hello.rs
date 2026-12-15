//! Windows Hello OS user-verification and DPAPI-bound DEK wrapping for Naru Vault.
//!
//! Security invariants:
//! - Strictly loads `webauthn.dll` and `credui.dll` from `%SystemRoot%\System32` using
//!   `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` (never CWD/PATH fallback).
//! - NEVER uses `CREDUIWIN_GENERIC`: `CredUIPromptForWindowsCredentialsW` is invoked strictly
//!   with `CREDUIWIN_ENUMERATE_CURRENT_USER` and the returned `pvOutAuthBuffer` is
//!   cryptographically verified against the active Windows logon session AND the current
//!   process token's `TokenUser` SID via SSPI loopback (`Negotiate` package:
//!   `AcquireCredentialsHandleW` -> `InitializeSecurityContextW` <-> `AcceptSecurityContext` ->
//!   `QuerySecurityContextToken` -> `GetTokenInformation(TokenUser)` -> `EqualSid`).
//! - All authentication buffers (`pvOutAuthBuffer`, unpacked UTF-16 credential buffers, DPAPI
//!   buffers, and entropy digests) are wiped via `write_volatile(0)` + `SeqCst` fence in RAII
//!   `Drop` guards on both `Ok` and `Err` paths.

use super::{
    lock::{VaultDek, VaultLockError},
    wipe, Secret,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HELLO_SLOT_VERSION: u8 = 1;
pub const HELLO_NONCE_BYTES: usize = 16;
pub const MAX_HELLO_DPAPI_BLOB_BYTES: usize = 8 * 1024;
const DEK_BYTES: usize = 32;
const HELLO_ENTROPY_DOMAIN: &[u8] = b"naru-vault-hello-dek-v1:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloWrappedSlot {
    pub version: u8,
    /// 16-byte random entropy binding salt (combined with `HELLO_ENTROPY_DOMAIN`).
    pub nonce_b64: String,
    /// User-scoped DPAPI blob (`CryptProtectData` with SHA-256 domain+nonce entropy, `CRYPTPROTECT_UI_FORBIDDEN`).
    pub dpapi_blob_b64: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloVerifyOutcome {
    Verified,
    Cancelled,
    Unavailable,
    Failed,
}

pub trait HelloAuthenticator: Send + Sync {
    fn is_available(&self) -> bool;
    fn verify_user_presence(&self, prompt_caption: &str, prompt_message: &str) -> HelloVerifyOutcome;
}

pub struct WindowsHelloAuthenticator;

impl HelloAuthenticator for WindowsHelloAuthenticator {
    fn is_available(&self) -> bool {
        #[cfg(windows)]
        {
            win32::is_platform_authenticator_available()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn verify_user_presence(
        &self,
        prompt_caption: &str,
        prompt_message: &str,
    ) -> HelloVerifyOutcome {
        #[cfg(windows)]
        {
            win32::verify_current_user_via_credui_sspi(prompt_caption, prompt_message)
        }
        #[cfg(not(windows))]
        {
            let _ = (prompt_caption, prompt_message);
            HelloVerifyOutcome::Unavailable
        }
    }
}

struct ZeroizingEntropy([u8; 32]);

impl Drop for ZeroizingEntropy {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

fn compute_hello_entropy(nonce: &[u8]) -> ZeroizingEntropy {
    let mut hasher = Sha256::new();
    hasher.update(HELLO_ENTROPY_DOMAIN);
    hasher.update(nonce);
    let digest = hasher.finalize();
    let mut out = ZeroizingEntropy([0u8; 32]);
    out.0.copy_from_slice(&digest);
    out
}

/// Wraps an unlocked 32-byte `VaultDek` into a user-scoped DPAPI `HelloWrappedSlot`
/// bound to a fresh 16-byte CSPRNG entropy salt.
pub fn wrap_dek_for_hello(dek: &VaultDek) -> Result<HelloWrappedSlot, VaultLockError> {
    let raw_dek = dek.as_bytes();
    if raw_dek.len() != DEK_BYTES {
        return Err(VaultLockError::CryptoFailure);
    }

    let mut nonce = [0u8; HELLO_NONCE_BYTES];
    #[cfg(windows)]
    {
        use ring::rand::{SecureRandom, SystemRandom};
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| VaultLockError::CryptoFailure)?;
    }
    #[cfg(not(windows))]
    {
        let _ = (raw_dek, nonce);
        return Err(VaultLockError::CryptoFailure);
    }

    #[cfg(windows)]
    {
        let entropy = compute_hello_entropy(&nonce);
        let protected = win32::dpapi_protect_with_entropy(raw_dek, &entropy.0)?;
        if protected.is_empty() || protected.len() > MAX_HELLO_DPAPI_BLOB_BYTES {
            return Err(VaultLockError::CryptoFailure);
        }

        let slot = HelloWrappedSlot {
            version: HELLO_SLOT_VERSION,
            nonce_b64: STANDARD.encode(nonce),
            dpapi_blob_b64: STANDARD.encode(&protected),
        };
        wipe(&mut nonce);
        Ok(slot)
    }
}

/// Validates and unwraps a `HelloWrappedSlot` back into an exact 32-byte `VaultDek`.
/// Enforces version == 1, exact 16-byte nonce, <= 8 KiB DPAPI blob, and exact 32-byte DEK output.
pub fn unwrap_dek_for_hello(slot: &HelloWrappedSlot) -> Result<VaultDek, VaultLockError> {
    if slot.version != HELLO_SLOT_VERSION {
        return Err(VaultLockError::CorruptedEnvelope);
    }
    // Pre-decode length caps prevent oversized base64 allocations.
    if slot.nonce_b64.len() > 64 || slot.dpapi_blob_b64.len() > (MAX_HELLO_DPAPI_BLOB_BYTES * 4 / 3 + 8)
    {
        return Err(VaultLockError::CorruptedEnvelope);
    }

    let mut nonce = STANDARD
        .decode(&slot.nonce_b64)
        .map_err(|_| VaultLockError::CorruptedEnvelope)?;
    if nonce.len() != HELLO_NONCE_BYTES {
        wipe(&mut nonce);
        return Err(VaultLockError::CorruptedEnvelope);
    }

    let blob = STANDARD
        .decode(&slot.dpapi_blob_b64)
        .map_err(|_| VaultLockError::CorruptedEnvelope)?;
    if blob.is_empty() || blob.len() > MAX_HELLO_DPAPI_BLOB_BYTES {
        wipe(&mut nonce);
        return Err(VaultLockError::CorruptedEnvelope);
    }

    let entropy = compute_hello_entropy(&nonce);
    wipe(&mut nonce);

    #[cfg(windows)]
    let plain = win32::dpapi_unprotect_with_entropy(&blob, &entropy.0)?;
    #[cfg(not(windows))]
    let plain: Secret = {
        let _ = (&blob, &entropy);
        return Err(VaultLockError::CryptoFailure);
    };

    if plain.as_bytes().len() != DEK_BYTES {
        drop(plain);
        return Err(VaultLockError::CorruptedEnvelope);
    }
    VaultDek::from_secret(plain)
}

fn split_domain_user_utf16(user: &[u16]) -> Option<(&[u16], &[u16])> {
    let sep = user.iter().position(|&u| u == u16::from(b'\\'))?;
    if sep == 0 || sep + 1 >= user.len() {
        return None;
    }
    Some((&user[..sep], &user[sep + 1..]))
}

#[cfg(windows)]
mod win32 {
    use super::{wipe, HelloVerifyOutcome, Secret, VaultLockError};
    use std::{
        ffi::c_void,
        ptr,
        sync::atomic::{compiler_fence, Ordering},
    };
    use windows::{
        core::PCWSTR,
        Win32::Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    const CREDUIWIN_ENUMERATE_CURRENT_USER: u32 = 0x0000_0200;
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_CANCELLED: u32 = 1223;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    const SECPKG_CRED_INBOUND: u32 = 0x0000_0001;
    const SECPKG_CRED_OUTBOUND: u32 = 0x0000_0002;
    const SECURITY_NATIVE_DREP: u32 = 0x0000_0010;
    const ISC_REQ_ALLOCATE_MEMORY: u32 = 0x0000_0100;
    const ISC_REQ_CONNECTION: u32 = 0x0000_0800;
    const ASC_REQ_ALLOCATE_MEMORY: u32 = 0x0000_0100;
    const ASC_REQ_CONNECTION: u32 = 0x0000_0800;
    const SECBUFFER_VERSION: u32 = 0;
    const SECBUFFER_TOKEN: u32 = 2;
    const SEC_WINNT_AUTH_IDENTITY_UNICODE: u32 = 0x0000_0002;
    const SEC_E_OK: i32 = 0;
    const SEC_I_CONTINUE_NEEDED: i32 = 0x0009_0312;
    const SEC_I_COMPLETE_NEEDED: i32 = 0x0009_0313;
    const SEC_I_COMPLETE_AND_CONTINUE: i32 = 0x0009_0314;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: i32 = 1;
    const MAX_TOKEN_USER_BYTES: usize = 4_096;
    const MAX_UNPACKED_WIDE_CHARS: u32 = 1_024;
    const MAX_SSPI_ROUNDS: usize = 8;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            lp_lib_file_name: *const u16,
            h_file: *mut c_void,
            dw_flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut c_void,
            token_information_class: i32,
            token_information: *mut c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn EqualSid(p_sid1: *mut c_void, p_sid2: *mut c_void) -> i32;
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SecHandle {
        dw_lower: usize,
        dw_upper: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TimeStamp {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    struct SecBuffer {
        cb_buffer: u32,
        buffer_type: u32,
        pv_buffer: *mut c_void,
    }

    #[repr(C)]
    struct SecBufferDesc {
        ul_version: u32,
        c_buffers: u32,
        p_buffers: *mut SecBuffer,
    }

    #[repr(C)]
    struct SecWinntAuthIdentityW {
        user: *mut u16,
        user_length: u32,
        domain: *mut u16,
        domain_length: u32,
        password: *mut u16,
        password_length: u32,
        flags: u32,
    }

    #[repr(C)]
    struct CredUiInfoW {
        cb_size: u32,
        hwnd_parent: *mut c_void,
        psz_message_text: *const u16,
        psz_caption_text: *const u16,
        hbm_banner: *mut c_void,
    }

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }

    #[link(name = "secur32")]
    unsafe extern "system" {
        fn AcquireCredentialsHandleW(
            psz_principal: *const u16,
            psz_package: *const u16,
            f_credential_use: u32,
            pv_logon_id: *mut c_void,
            p_auth_data: *mut c_void,
            p_get_key_fn: *mut c_void,
            pv_get_key_argument: *mut c_void,
            ph_credential: *mut SecHandle,
            pts_expiry: *mut TimeStamp,
        ) -> i32;
        fn FreeCredentialsHandle(ph_credential: *mut SecHandle) -> i32;
        fn InitializeSecurityContextW(
            ph_credential: *mut SecHandle,
            ph_context: *mut SecHandle,
            psz_target_name: *const u16,
            f_context_req: u32,
            reserved1: u32,
            target_data_rep: u32,
            p_input: *mut SecBufferDesc,
            reserved2: u32,
            ph_new_context: *mut SecHandle,
            p_output: *mut SecBufferDesc,
            pf_context_attr: *mut u32,
            pts_expiry: *mut TimeStamp,
        ) -> i32;
        fn AcceptSecurityContext(
            ph_credential: *mut SecHandle,
            ph_context: *mut SecHandle,
            p_input: *mut SecBufferDesc,
            f_context_req: u32,
            target_data_rep: u32,
            ph_new_context: *mut SecHandle,
            p_output: *mut SecBufferDesc,
            pf_context_attr: *mut u32,
            pts_time_stamp: *mut TimeStamp,
        ) -> i32;
        fn DeleteSecurityContext(ph_context: *mut SecHandle) -> i32;
        fn QuerySecurityContextToken(
            ph_context: *mut SecHandle,
            ph_token: *mut *mut c_void,
        ) -> i32;
        fn FreeContextBuffer(pv_context_buffer: *mut c_void) -> i32;
    }

    struct SystemLibrary(*mut c_void);

    impl SystemLibrary {
        fn load_system32(dll_name: &str) -> Option<Self> {
            let wide: Vec<u16> = dll_name.encode_utf16().chain(Some(0)).collect();
            let handle =
                unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if handle.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }

        fn proc_addr(&self, name_nul_terminated: &'static [u8]) -> Option<*mut c_void> {
            let ptr = unsafe { GetProcAddress(self.0, name_nul_terminated.as_ptr()) };
            if ptr.is_null() {
                None
            } else {
                Some(ptr)
            }
        }
    }

    impl Drop for SystemLibrary {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    struct OwnedHandle(*mut c_void);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    struct LocalDpapiBuffer {
        ptr: *mut u8,
        len: usize,
        wipe_on_drop: bool,
    }

    impl Drop for LocalDpapiBuffer {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                if self.wipe_on_drop && self.len > 0 {
                    let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
                    wipe(slice);
                }
                unsafe {
                    let _ = LocalFree(self.ptr.cast::<c_void>());
                }
                self.ptr = ptr::null_mut();
                self.len = 0;
            }
        }
    }

    struct CoTaskAuthBuffer {
        ptr: *mut c_void,
        len: usize,
    }

    impl Drop for CoTaskAuthBuffer {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                if self.len > 0 {
                    let slice =
                        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast::<u8>(), self.len) };
                    wipe(slice);
                }
                unsafe {
                    CoTaskMemFree(self.ptr);
                }
                self.ptr = ptr::null_mut();
                self.len = 0;
            }
        }
    }

    struct ZeroizingWideBuf(Vec<u16>);

    impl Drop for ZeroizingWideBuf {
        fn drop(&mut self) {
            wipe(&mut self.0);
            for uninit in self.0.spare_capacity_mut() {
                unsafe { ptr::write_volatile(uninit.as_mut_ptr(), 0) };
            }
            compiler_fence(Ordering::SeqCst);
        }
    }

    struct SspiCredGuard {
        handle: SecHandle,
        active: bool,
    }

    impl Drop for SspiCredGuard {
        fn drop(&mut self) {
            if self.active {
                unsafe {
                    let _ = FreeCredentialsHandle(&mut self.handle);
                }
                self.active = false;
            }
        }
    }

    struct SspiContextGuard {
        handle: SecHandle,
        active: bool,
    }

    impl Drop for SspiContextGuard {
        fn drop(&mut self) {
            if self.active {
                unsafe {
                    let _ = DeleteSecurityContext(&mut self.handle);
                }
                self.active = false;
            }
        }
    }

    struct SspiAuthIdentityGuard {
        ptr: *mut c_void,
        zero_fn: Option<unsafe extern "system" fn(*mut c_void)>,
        free_fn: unsafe extern "system" fn(*mut c_void),
        _lib: SystemLibrary,
    }

    impl Drop for SspiAuthIdentityGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                if let Some(zero) = self.zero_fn {
                    unsafe {
                        zero(self.ptr);
                    }
                }
                unsafe {
                    (self.free_fn)(self.ptr);
                }
                self.ptr = ptr::null_mut();
            }
        }
    }

    struct SecContextBufGuard {
        ptr: *mut c_void,
        len: usize,
    }

    impl Drop for SecContextBufGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                if self.len > 0 {
                    let slice =
                        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast::<u8>(), self.len) };
                    wipe(slice);
                }
                unsafe {
                    let _ = FreeContextBuffer(self.ptr);
                }
                self.ptr = ptr::null_mut();
                self.len = 0;
            }
        }
    }

    fn wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16()
            .filter(|&u| u != 0)
            .chain(Some(0))
            .collect()
    }

    pub(super) fn dpapi_protect_with_entropy(
        plaintext: &[u8],
        entropy: &[u8; 32],
    ) -> Result<Vec<u8>, VaultLockError> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plaintext.len()).map_err(|_| VaultLockError::CryptoFailure)?,
            pbData: plaintext.as_ptr().cast_mut(),
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: entropy.len() as u32,
            pbData: entropy.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy_blob),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|_| VaultLockError::CryptoFailure)?;
        }
        let guard = LocalDpapiBuffer {
            ptr: output.pbData,
            len: output.cbData as usize,
            wipe_on_drop: false,
        };
        if guard.ptr.is_null() || guard.len == 0 {
            return Err(VaultLockError::CryptoFailure);
        }
        let bytes = unsafe { std::slice::from_raw_parts(guard.ptr, guard.len) }.to_vec();
        drop(guard);
        Ok(bytes)
    }

    pub(super) fn dpapi_unprotect_with_entropy(
        ciphertext: &[u8],
        entropy: &[u8; 32],
    ) -> Result<Secret, VaultLockError> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(ciphertext.len()).map_err(|_| VaultLockError::CorruptedEnvelope)?,
            pbData: ciphertext.as_ptr().cast_mut(),
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: entropy.len() as u32,
            pbData: entropy.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy_blob),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|_| VaultLockError::InvalidCredentials)?;
        }
        let guard = LocalDpapiBuffer {
            ptr: output.pbData,
            len: output.cbData as usize,
            wipe_on_drop: true,
        };
        if guard.ptr.is_null() || guard.len == 0 {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        let plain = Secret(unsafe { std::slice::from_raw_parts(guard.ptr, guard.len) }.to_vec());
        drop(guard);
        Ok(plain)
    }

    pub(super) fn is_platform_authenticator_available() -> bool {
        let Some(lib) = SystemLibrary::load_system32("webauthn.dll") else {
            return false;
        };
        let Some(sym) = lib.proc_addr(b"WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable\0")
        else {
            return false;
        };
        type CheckFn = unsafe extern "system" fn(*mut i32) -> i32;
        let check: CheckFn = unsafe { std::mem::transmute(sym) };
        let mut available: i32 = 0;
        let hr = unsafe { check(&mut available) };
        hr == 0 && available != 0
    }

    fn read_token_user_buf(token: *mut c_void) -> Option<Vec<usize>> {
        let mut needed: u32 = 0;
        unsafe {
            let _ = GetTokenInformation(token, TOKEN_USER_CLASS, ptr::null_mut(), 0, &mut needed);
        }
        let size = needed as usize;
        if size < std::mem::size_of::<SidAndAttributes>() || size > MAX_TOKEN_USER_BYTES {
            return None;
        }
        let word_align = std::mem::size_of::<usize>();
        let words = size.div_ceil(word_align);
        let mut buf = vec![0usize; words];
        let mut cap_bytes = (words * word_align) as u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TOKEN_USER_CLASS,
                buf.as_mut_ptr().cast::<c_void>(),
                cap_bytes,
                &mut cap_bytes,
            )
        };
        if ok == 0 {
            return None;
        }
        Some(buf)
    }

    fn verify_token_matches_current_process_user(auth_token: *mut c_void) -> bool {
        let mut proc_token_raw: *mut c_void = ptr::null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut proc_token_raw) };
        if opened == 0 || proc_token_raw.is_null() {
            return false;
        }
        let proc_token = OwnedHandle(proc_token_raw);

        let Some(proc_buf) = read_token_user_buf(proc_token.0) else {
            return false;
        };
        let Some(auth_buf) = read_token_user_buf(auth_token) else {
            return false;
        };

        let proc_sid =
            unsafe { ptr::read_unaligned(proc_buf.as_ptr().cast::<SidAndAttributes>()) }.sid;
        let auth_sid =
            unsafe { ptr::read_unaligned(auth_buf.as_ptr().cast::<SidAndAttributes>()) }.sid;
        if proc_sid.is_null() || auth_sid.is_null() {
            return false;
        }
        unsafe { EqualSid(auth_sid, proc_sid) != 0 }
    }

    fn sspi_loopback_verify_identity(auth_data: *mut c_void) -> bool {
        if auth_data.is_null() {
            return false;
        }
        let package = wide_nul("Negotiate");
        let mut expiry = TimeStamp::default();

        let mut client_cred = SspiCredGuard {
            handle: SecHandle::default(),
            active: false,
        };
        let rc_client = unsafe {
            AcquireCredentialsHandleW(
                ptr::null(),
                package.as_ptr(),
                SECPKG_CRED_OUTBOUND,
                ptr::null_mut(),
                auth_data,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut client_cred.handle,
                &mut expiry,
            )
        };
        if rc_client != SEC_E_OK {
            return false;
        }
        client_cred.active = true;

        let mut server_cred = SspiCredGuard {
            handle: SecHandle::default(),
            active: false,
        };
        let rc_server = unsafe {
            AcquireCredentialsHandleW(
                ptr::null(),
                package.as_ptr(),
                SECPKG_CRED_INBOUND,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut server_cred.handle,
                &mut expiry,
            )
        };
        if rc_server != SEC_E_OK {
            return false;
        }
        server_cred.active = true;

        let mut client_ctx = SspiContextGuard {
            handle: SecHandle::default(),
            active: false,
        };
        let mut server_ctx = SspiContextGuard {
            handle: SecHandle::default(),
            active: false,
        };

        let mut server_to_client_buf: Option<SecContextBufGuard> = None;
        let mut client_done = false;
        let mut server_done = false;

        for _ in 0..MAX_SSPI_ROUNDS {
            let mut in_sec_buf = SecBuffer {
                cb_buffer: server_to_client_buf.as_ref().map_or(0, |b| b.len as u32),
                buffer_type: SECBUFFER_TOKEN,
                pv_buffer: server_to_client_buf
                    .as_ref()
                    .map_or(ptr::null_mut(), |b| b.ptr),
            };
            let mut in_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 1,
                p_buffers: &mut in_sec_buf,
            };
            let in_desc_ptr = if server_to_client_buf.is_some() {
                &mut in_desc as *mut SecBufferDesc
            } else {
                ptr::null_mut()
            };

            let mut client_out_buf = SecBuffer {
                cb_buffer: 0,
                buffer_type: SECBUFFER_TOKEN,
                pv_buffer: ptr::null_mut(),
            };
            let mut client_out_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 1,
                p_buffers: &mut client_out_buf,
            };
            let mut client_attr: u32 = 0;

            let client_ctx_ptr = ptr::addr_of_mut!(client_ctx.handle);
            let existing_client_ctx = if client_ctx.active {
                client_ctx_ptr
            } else {
                ptr::null_mut()
            };
            let client_status = unsafe {
                InitializeSecurityContextW(
                    &mut client_cred.handle,
                    existing_client_ctx,
                    ptr::null(),
                    ISC_REQ_ALLOCATE_MEMORY | ISC_REQ_CONNECTION,
                    0,
                    SECURITY_NATIVE_DREP,
                    in_desc_ptr,
                    0,
                    client_ctx_ptr,
                    &mut client_out_desc,
                    &mut client_attr,
                    &mut expiry,
                )
            };
            // Release previous server token buffer immediately.
            server_to_client_buf = None;

            let client_out_guard = SecContextBufGuard {
                ptr: client_out_buf.pv_buffer,
                len: client_out_buf.cb_buffer as usize,
            };

            if client_status < 0 {
                return false;
            }
            client_ctx.active = true;
            if client_status == SEC_E_OK {
                client_done = true;
            } else if client_status != SEC_I_CONTINUE_NEEDED
                && client_status != SEC_I_COMPLETE_NEEDED
                && client_status != SEC_I_COMPLETE_AND_CONTINUE
            {
                return false;
            }

            if client_out_guard.len > 0 && !client_out_guard.ptr.is_null() {
                let mut srv_in_buf = SecBuffer {
                    cb_buffer: client_out_guard.len as u32,
                    buffer_type: SECBUFFER_TOKEN,
                    pv_buffer: client_out_guard.ptr,
                };
                let mut srv_in_desc = SecBufferDesc {
                    ul_version: SECBUFFER_VERSION,
                    c_buffers: 1,
                    p_buffers: &mut srv_in_buf,
                };
                let mut srv_out_buf = SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_TOKEN,
                    pv_buffer: ptr::null_mut(),
                };
                let mut srv_out_desc = SecBufferDesc {
                    ul_version: SECBUFFER_VERSION,
                    c_buffers: 1,
                    p_buffers: &mut srv_out_buf,
                };
                let mut server_attr: u32 = 0;

                let server_ctx_ptr = ptr::addr_of_mut!(server_ctx.handle);
                let existing_server_ctx = if server_ctx.active {
                    server_ctx_ptr
                } else {
                    ptr::null_mut()
                };
                let server_status = unsafe {
                    AcceptSecurityContext(
                        &mut server_cred.handle,
                        existing_server_ctx,
                        &mut srv_in_desc,
                        ASC_REQ_ALLOCATE_MEMORY | ASC_REQ_CONNECTION,
                        SECURITY_NATIVE_DREP,
                        server_ctx_ptr,
                        &mut srv_out_desc,
                        &mut server_attr,
                        &mut expiry,
                    )
                };
                drop(client_out_guard);

                let srv_out_guard = SecContextBufGuard {
                    ptr: srv_out_buf.pv_buffer,
                    len: srv_out_buf.cb_buffer as usize,
                };

                if server_status < 0 {
                    return false;
                }
                server_ctx.active = true;
                if server_status == SEC_E_OK {
                    server_done = true;
                } else if server_status != SEC_I_CONTINUE_NEEDED
                    && server_status != SEC_I_COMPLETE_NEEDED
                    && server_status != SEC_I_COMPLETE_AND_CONTINUE
                {
                    return false;
                }

                if srv_out_guard.len > 0 && !srv_out_guard.ptr.is_null() {
                    server_to_client_buf = Some(srv_out_guard);
                }
            } else {
                drop(client_out_guard);
            }

            if client_done && server_done {
                break;
            }
        }

        if !(client_done && server_done && server_ctx.active) {
            return false;
        }

        let mut auth_token_raw: *mut c_void = ptr::null_mut();
        let rc_token = unsafe { QuerySecurityContextToken(&mut server_ctx.handle, &mut auth_token_raw) };
        if rc_token != SEC_E_OK || auth_token_raw.is_null() {
            return false;
        }
        let auth_token = OwnedHandle(auth_token_raw);
        verify_token_matches_current_process_user(auth_token.0)
    }

    fn try_unmarshal_sspi_identity(auth_bytes: *const u8, auth_len: u32) -> Option<SspiAuthIdentityGuard> {
        let lib = SystemLibrary::load_system32("sspicli.dll")
            .or_else(|| SystemLibrary::load_system32("secur32.dll"))?;
        let unmarshal_sym = lib.proc_addr(b"SspiUnmarshalAuthIdentity\0")?;
        let free_sym = lib.proc_addr(b"SspiFreeAuthIdentity\0")?;
        let zero_fn = lib
            .proc_addr(b"SspiZeroAuthIdentity\0")
            .map(|sym| unsafe { std::mem::transmute::<*mut c_void, unsafe extern "system" fn(*mut c_void)>(sym) });

        type UnmarshalFn = unsafe extern "system" fn(u32, *const u8, *mut *mut c_void) -> i32;
        type FreeFn = unsafe extern "system" fn(*mut c_void);

        let unmarshal_fn: UnmarshalFn = unsafe { std::mem::transmute(unmarshal_sym) };
        let free_fn: FreeFn = unsafe { std::mem::transmute(free_sym) };

        let mut opaque_ptr: *mut c_void = ptr::null_mut();
        let rc = unsafe { unmarshal_fn(auth_len, auth_bytes, &mut opaque_ptr) };
        if rc != SEC_E_OK || opaque_ptr.is_null() {
            return None;
        }
        Some(SspiAuthIdentityGuard {
            ptr: opaque_ptr,
            zero_fn,
            free_fn,
            _lib: lib,
        })
    }

    pub(super) fn verify_current_user_via_credui_sspi(
        prompt_caption: &str,
        prompt_message: &str,
    ) -> HelloVerifyOutcome {
        let Some(credui) = SystemLibrary::load_system32("credui.dll") else {
            return HelloVerifyOutcome::Unavailable;
        };
        let Some(prompt_sym) = credui.proc_addr(b"CredUIPromptForWindowsCredentialsW\0") else {
            return HelloVerifyOutcome::Unavailable;
        };
        let unpack_sym = credui.proc_addr(b"CredUnPackAuthenticationBufferW\0");

        type PromptFn = unsafe extern "system" fn(
            *const CredUiInfoW,
            u32,
            *mut u32,
            *const c_void,
            u32,
            *mut *mut c_void,
            *mut u32,
            *mut i32,
            u32,
        ) -> u32;
        type UnpackFn = unsafe extern "system" fn(
            u32,
            *const c_void,
            u32,
            *mut u16,
            *mut u32,
            *mut u16,
            *mut u32,
            *mut u16,
            *mut u32,
        ) -> i32;

        let prompt_fn: PromptFn = unsafe { std::mem::transmute(prompt_sym) };

        let caption_w = wide_nul(prompt_caption);
        let message_w = wide_nul(prompt_message);
        let ui_info = CredUiInfoW {
            cb_size: std::mem::size_of::<CredUiInfoW>() as u32,
            hwnd_parent: ptr::null_mut(),
            psz_message_text: message_w.as_ptr(),
            psz_caption_text: caption_w.as_ptr(),
            hbm_banner: ptr::null_mut(),
        };

        let mut auth_pkg: u32 = 0;
        let mut out_auth_buf: *mut c_void = ptr::null_mut();
        let mut out_auth_len: u32 = 0;
        let mut save_flag: i32 = 0;

        // Strictly forbid CREDUIWIN_GENERIC; enumerate only the current Windows logon user.
        let status = unsafe {
            prompt_fn(
                &ui_info,
                0,
                &mut auth_pkg,
                ptr::null(),
                0,
                &mut out_auth_buf,
                &mut out_auth_len,
                &mut save_flag,
                CREDUIWIN_ENUMERATE_CURRENT_USER,
            )
        };

        // Immediately attach RAII volatile-wipe + CoTaskMemFree guard before any branch.
        let auth_guard = CoTaskAuthBuffer {
            ptr: out_auth_buf,
            len: out_auth_len as usize,
        };

        if status == ERROR_CANCELLED {
            return HelloVerifyOutcome::Cancelled;
        }
        if status != ERROR_SUCCESS || auth_guard.ptr.is_null() || auth_guard.len == 0 {
            return HelloVerifyOutcome::Failed;
        }

        // Preferred path: unmarshal opaque SSPI auth identity (handles Windows Hello PIN/biometrics NGC
        // and smart-card/Kerberos/password buffers natively).
        if let Some(opaque_guard) =
            try_unmarshal_sspi_identity(auth_guard.ptr.cast::<u8>(), out_auth_len)
        {
            drop(auth_guard);
            let verified = sspi_loopback_verify_identity(opaque_guard.ptr);
            drop(opaque_guard);
            return if verified {
                HelloVerifyOutcome::Verified
            } else {
                HelloVerifyOutcome::Failed
            };
        }

        let Some(unpack_sym) = unpack_sym else {
            return HelloVerifyOutcome::Failed;
        };
        let unpack_fn: UnpackFn = unsafe { std::mem::transmute(unpack_sym) };

        // Fallback path for packed WinNT password buffers: query required UTF-16 sizes.
        let mut user_len: u32 = 0;
        let mut domain_len: u32 = 0;
        let mut pass_len: u32 = 0;
        let probe_ok = unsafe {
            unpack_fn(
                0,
                auth_guard.ptr,
                out_auth_len,
                ptr::null_mut(),
                &mut user_len,
                ptr::null_mut(),
                &mut domain_len,
                ptr::null_mut(),
                &mut pass_len,
            )
        };
        if probe_ok == 0 && unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return HelloVerifyOutcome::Failed;
        }
        if user_len == 0
            || pass_len == 0
            || user_len > MAX_UNPACKED_WIDE_CHARS
            || domain_len > MAX_UNPACKED_WIDE_CHARS
            || pass_len > MAX_UNPACKED_WIDE_CHARS
        {
            return HelloVerifyOutcome::Failed;
        }

        let mut user_buf = ZeroizingWideBuf(vec![0u16; user_len as usize]);
        let mut domain_buf = ZeroizingWideBuf(vec![0u16; domain_len.max(1) as usize]);
        let mut pass_buf = ZeroizingWideBuf(vec![0u16; pass_len.max(1) as usize]);

        let unpacked = unsafe {
            unpack_fn(
                0,
                auth_guard.ptr,
                out_auth_len,
                user_buf.0.as_mut_ptr(),
                &mut user_len,
                if domain_len > 0 {
                    domain_buf.0.as_mut_ptr()
                } else {
                    ptr::null_mut()
                },
                &mut domain_len,
                pass_buf.0.as_mut_ptr(),
                &mut pass_len,
            )
        };
        drop(auth_guard);
        if unpacked == 0 {
            return HelloVerifyOutcome::Failed;
        }

        let effective_len = |buf: &[u16]| -> u32 {
            buf.iter().position(|&u| u == 0).unwrap_or(buf.len()) as u32
        };
        let u_chars = effective_len(&user_buf.0);
        let d_chars = if domain_len > 0 {
            effective_len(&domain_buf.0)
        } else {
            0
        };
        let p_chars = effective_len(&pass_buf.0);
        // Fail closed if username or password is empty (never pass null password to SSPI).
        if u_chars == 0 || p_chars == 0 {
            return HelloVerifyOutcome::Failed;
        }

        let (final_user_ptr, final_user_len, final_domain_ptr, final_domain_len) =
            if d_chars == 0 {
                if let Some((dom_slice, usr_slice)) =
                    super::split_domain_user_utf16(&user_buf.0[..(u_chars as usize)])
                {
                    (
                        usr_slice.as_ptr().cast_mut(),
                        usr_slice.len() as u32,
                        dom_slice.as_ptr().cast_mut(),
                        dom_slice.len() as u32,
                    )
                } else {
                    (user_buf.0.as_mut_ptr(), u_chars, ptr::null_mut(), 0)
                }
            } else {
                (
                    user_buf.0.as_mut_ptr(),
                    u_chars,
                    domain_buf.0.as_mut_ptr(),
                    d_chars,
                )
            };

        let mut identity = SecWinntAuthIdentityW {
            user: final_user_ptr,
            user_length: final_user_len,
            domain: final_domain_ptr,
            domain_length: final_domain_len,
            password: pass_buf.0.as_mut_ptr(),
            password_length: p_chars,
            flags: SEC_WINNT_AUTH_IDENTITY_UNICODE,
        };

        let verified =
            sspi_loopback_verify_identity((&mut identity as *mut SecWinntAuthIdentityW).cast::<c_void>());
        drop(pass_buf);
        drop(domain_buf);
        drop(user_buf);

        if verified {
            HelloVerifyOutcome::Verified
        } else {
            HelloVerifyOutcome::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn dpapi_hello_slot_roundtrip_and_strict_bounds() {
        let dek = VaultDek::from_secret(Secret(vec![0x5Au8; 32])).unwrap();
        let slot = wrap_dek_for_hello(&dek).unwrap();
        assert_eq!(slot.version, HELLO_SLOT_VERSION);
        assert_eq!(STANDARD.decode(&slot.nonce_b64).unwrap().len(), HELLO_NONCE_BYTES);

        let unwrapped = unwrap_dek_for_hello(&slot).unwrap();
        assert_eq!(unwrapped.as_bytes(), dek.as_bytes());

        // Version mismatch fails closed
        let mut bad_ver = slot.clone();
        bad_ver.version = 2;
        assert_eq!(
            unwrap_dek_for_hello(&bad_ver).unwrap_err(),
            VaultLockError::CorruptedEnvelope
        );

        // Wrong nonce length (15 bytes instead of 16) fails closed
        let mut short_nonce = slot.clone();
        short_nonce.nonce_b64 = STANDARD.encode([0x11u8; 15]);
        assert_eq!(
            unwrap_dek_for_hello(&short_nonce).unwrap_err(),
            VaultLockError::CorruptedEnvelope
        );

        // Tampered nonce fails DPAPI entropy check
        let mut tampered_nonce = slot.clone();
        let mut other_nonce = STANDARD.decode(&slot.nonce_b64).unwrap();
        other_nonce[0] ^= 0xFF;
        tampered_nonce.nonce_b64 = STANDARD.encode(other_nonce);
        assert_eq!(
            unwrap_dek_for_hello(&tampered_nonce).unwrap_err(),
            VaultLockError::InvalidCredentials
        );

        // Oversized DPAPI blob (> 8 KiB) fails closed before DPAPI call
        let mut huge = slot.clone();
        huge.dpapi_blob_b64 = STANDARD.encode(vec![0xAAu8; MAX_HELLO_DPAPI_BLOB_BYTES + 1]);
        assert_eq!(
            unwrap_dek_for_hello(&huge).unwrap_err(),
            VaultLockError::CorruptedEnvelope
        );

        // Non-32-byte decrypted payload fails closed
        let nonce_bytes = STANDARD.decode(&slot.nonce_b64).unwrap();
        let entropy = compute_hello_entropy(&nonce_bytes);
        let short_blob = win32::dpapi_protect_with_entropy(&[0x42u8; 16], &entropy.0).unwrap();
        let bad_dek_slot = HelloWrappedSlot {
            version: HELLO_SLOT_VERSION,
            nonce_b64: slot.nonce_b64.clone(),
            dpapi_blob_b64: STANDARD.encode(short_blob),
        };
        assert_eq!(
            unwrap_dek_for_hello(&bad_dek_slot).unwrap_err(),
            VaultLockError::CorruptedEnvelope
        );
    }

    #[test]
    fn hello_slot_rejects_unknown_json_fields() {
        let json_str = r#"{"version":1,"nonce_b64":"AAAAAAAAAAAAAAAAAAAAAA==","dpapi_blob_b64":"AA==","extra":1}"#;
        assert!(serde_json::from_str::<HelloWrappedSlot>(json_str).is_err());
    }

    #[test]
    fn domain_user_utf16_split_handles_domain_backslash_and_rejects_malformed() {
        let combined: Vec<u16> = "CORP\\alice".encode_utf16().collect();
        let (dom, usr) = split_domain_user_utf16(&combined).unwrap();
        assert_eq!(String::from_utf16_lossy(dom), "CORP");
        assert_eq!(String::from_utf16_lossy(usr), "alice");

        let plain: Vec<u16> = "alice".encode_utf16().collect();
        assert!(split_domain_user_utf16(&plain).is_none());

        let leading: Vec<u16> = "\\alice".encode_utf16().collect();
        assert!(split_domain_user_utf16(&leading).is_none());

        let trailing: Vec<u16> = "CORP\\".encode_utf16().collect();
        assert!(split_domain_user_utf16(&trailing).is_none());
    }
}
