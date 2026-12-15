//! Runtime Windows Authenticode verification for bundled binaries before `LoadLibrary` / `CreateProcess`.

use std::path::{Path, PathBuf};

/// Build-time optional SHA-256 leaf certificate thumbprint (64 hex chars) pinned for release builds.
pub const EXPECTED_PUBLISHER_SHA256: Option<&str> = option_env!("NARU_EXPECTED_PUBLISHER_SHA256");

/// Canonical Naru release binaries subject to Authenticode SHA-256 + RFC 3161 signing.
pub const RELEASE_SIGNED_BINARIES: [&str; 6] = [
    "bootstrap.exe",
    "naru-cef.dll",
    "naru-cli.exe",
    "naru-pdf-text.exe",
    "naru-server.exe",
    "naru-open.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureStatus {
    ValidTrustedPublisher { thumbprint_sha256: String },
    Unsigned,
    UntrustedOrTampered { win32_status: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignaturePolicy<'a> {
    /// When `true`, `Unsigned` binaries are rejected alongside `UntrustedOrTampered`.
    /// When `false` (local dev builds), `Unsigned` is permitted ONLY if no tampered signature exists.
    pub require_signed: bool,
    pub expected_thumbprint: Option<&'a str>,
}

impl<'a> SignaturePolicy<'a> {
    pub const fn release(expected_thumbprint: Option<&'a str>) -> Self {
        Self {
            require_signed: true,
            expected_thumbprint,
        }
    }

    pub fn from_build_env() -> Self {
        Self {
            require_signed: compute_require_signed(
                cfg!(debug_assertions),
                option_env!("NARU_REQUIRE_AUTHENTICODE"),
                EXPECTED_PUBLISHER_SHA256,
            ),
            expected_thumbprint: EXPECTED_PUBLISHER_SHA256,
        }
    }
}

pub(crate) fn compute_require_signed(
    is_debug_build: bool,
    env_flag: Option<&str>,
    expected_thumbprint: Option<&str>,
) -> bool {
    // Release builds (`!is_debug_build`) and any build with a pinned publisher
    // thumbprint MUST fail closed (`require_signed == true`) unconditionally!
    if !is_debug_build || expected_thumbprint.is_some() {
        return true;
    }
    env_flag.is_some_and(|v| matches!(v, "1" | "true" | "TRUE"))
}

/// Holds a read-only (`FILE_SHARE_READ` exclusively — no write/delete sharing)
/// kernel file handle open across `CreateProcess` / `LoadLibrary` so the verified
/// PE image on disk cannot be modified, replaced, renamed, or deleted after
/// Authenticode verification (`A-M3`).
#[derive(Debug)]
pub struct VerifiedBinaryGuard {
    path: PathBuf,
    status: SignatureStatus,
    #[cfg(windows)]
    _file: std::fs::File,
}

impl VerifiedBinaryGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn status(&self) -> &SignatureStatus {
        &self.status
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseBinaryCheck {
    pub binary_name: String,
    pub status: SignatureStatus,
}

/// Evaluates `path` against `policy`. Any `UntrustedOrTampered` binary fails closed
/// even in development mode.
#[cfg(windows)]
pub fn check_binary_with_policy(
    path: &Path,
    policy: SignaturePolicy<'_>,
) -> Result<SignatureStatus, SignatureStatus> {
    check_and_pin_binary(path, policy).map(|guard| guard.status)
}

/// Evaluates `path` against `policy` and returns a [`VerifiedBinaryGuard`] keeping
/// the underlying PE file locked with `FILE_SHARE_READ` until the caller finishes
/// launching or loading the binary.
#[cfg(windows)]
pub fn check_and_pin_binary(
    path: &Path,
    policy: SignaturePolicy<'_>,
) -> Result<VerifiedBinaryGuard, SignatureStatus> {
    let (status, file_opt) = imp::verify_pe_signature_windows(path, policy.expected_thumbprint);
    match (&status, file_opt) {
        (SignatureStatus::ValidTrustedPublisher { .. }, Some(file)) => Ok(VerifiedBinaryGuard {
            path: path.to_path_buf(),
            status,
            _file: file,
        }),
        (SignatureStatus::Unsigned, Some(file)) if !policy.require_signed => {
            Ok(VerifiedBinaryGuard {
                path: path.to_path_buf(),
                status,
                _file: file,
            })
        }
        _ => Err(status),
    }
}

#[cfg(not(windows))]
pub fn verify_pe_signature(_path: &Path, _expected_thumbprint: Option<&str>) -> SignatureStatus {
    SignatureStatus::UntrustedOrTampered {
        win32_status: 0x8000_4001, // E_NOTIMPL
    }
}

/// Calls `WinVerifyTrust(WINTRUST_ACTION_GENERIC_VERIFY_V2)` with
/// `WTD_REVOKE_WHOLECHAIN` and `WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_DISABLE_MD2_MD4`,
/// pinning the open file handle (`FILE_FLAG_OPEN_REPARSE_POINT`, read-only share)
/// and comparing the signer leaf certificate SHA-256 thumbprint in constant time
/// when `expected_thumbprint` is supplied.
#[cfg(windows)]
pub fn verify_pe_signature(path: &Path, expected_thumbprint: Option<&str>) -> SignatureStatus {
    imp::verify_pe_signature_windows(path, expected_thumbprint).0
}

pub(crate) fn normalize_sha256_hex(raw: &str) -> Option<[u8; 64]> {
    let mut out = [0u8; 64];
    let mut idx = 0usize;
    for byte in raw.bytes() {
        if matches!(byte, b' ' | b':' | b'-' | b'\t') {
            continue;
        }
        let lower = match byte {
            b'0'..=b'9' | b'a'..=b'f' => byte,
            b'A'..=b'F' => byte.to_ascii_lowercase(),
            _ => return None,
        };
        if idx >= 64 {
            return None;
        }
        out[idx] = lower;
        idx += 1;
    }
    (idx == 64).then_some(out)
}

pub(crate) fn constant_time_eq_64(a: &[u8; 64], b: &[u8; 64]) -> bool {
    let mut diff = 0u8;
    let mut i = 0usize;
    while i < 64 {
        diff |= a[i] ^ b[i];
        i += 1;
    }
    diff == 0
}

#[cfg(windows)]
mod imp {
    use super::{constant_time_eq_64, normalize_sha256_hex, SignatureStatus};
    use sha2::{Digest, Sha256};
    use std::{
        fs::OpenOptions,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::{Component, Path, Prefix},
        slice,
    };
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{GetLastError, HANDLE, HWND},
            Security::WinTrust::{
                WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
                WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2,
                WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL,
                WTD_CHOICE_FILE, WTD_DISABLE_MD2_MD4, WTD_REVOKE_WHOLECHAIN,
                WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
            },
            Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            },
        },
    };

    const TRUST_E_NOSIGNATURE_CODE: u32 = 0x800B_0100;
    const TRUST_E_SUBJECT_FORM_UNKNOWN_CODE: u32 = 0x800B_0003;
    const TRUST_E_PROVIDER_UNKNOWN_CODE: u32 = 0x800B_0001;
    const TRUST_E_EXPLICIT_DISTRUST_CODE: u32 = 0x800B_0111;
    const ERROR_BAD_PATHNAME_WIN32: u32 = 0x8007_00A1;
    const ERROR_ACCESS_DENIED_HRESULT: u32 = 0x8007_0005;

    fn is_clean_local_path(path: &Path) -> bool {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return false;
        }
        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }

    fn verify_ancestor_directories_no_reparse(path: &Path) -> Option<Vec<std::fs::File>> {
        let mut ancestors: Vec<&Path> = path.parent().into_iter().flat_map(Path::ancestors).collect();
        ancestors.reverse();
        let mut pinned = Vec::with_capacity(ancestors.len());
        for dir in ancestors {
            let dir_handle = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES.0)
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(dir)
                .ok()?;
            let meta = dir_handle.metadata().ok()?;
            if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
                return None;
            }
            pinned.push(dir_handle);
        }
        Some(pinned)
    }

    pub(super) fn verify_pe_signature_windows(
        path: &Path,
        expected_thumbprint: Option<&str>,
    ) -> (SignatureStatus, Option<std::fs::File>) {
        let expected_norm = match expected_thumbprint {
            Some(raw) => match normalize_sha256_hex(raw) {
                Some(norm) => Some(norm),
                None => {
                    return (
                        SignatureStatus::UntrustedOrTampered {
                            win32_status: TRUST_E_EXPLICIT_DISTRUST_CODE,
                        },
                        None,
                    );
                }
            },
            None => None,
        };

        if !is_clean_local_path(path) {
            return (
                SignatureStatus::UntrustedOrTampered {
                    win32_status: ERROR_BAD_PATHNAME_WIN32,
                },
                None,
            );
        }

        let Some(_ancestor_guards) = verify_ancestor_directories_no_reparse(path) else {
            return (
                SignatureStatus::UntrustedOrTampered {
                    win32_status: ERROR_ACCESS_DENIED_HRESULT,
                },
                None,
            );
        };

        // Pin the file with FILE_SHARE_READ only (blocks concurrent writes/renames/deletes)
        // and FILE_FLAG_OPEN_REPARSE_POINT so symlinks/junctions are never traversed.
        let Ok(file) = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
        else {
            return (
                SignatureStatus::UntrustedOrTampered {
                    win32_status: ERROR_ACCESS_DENIED_HRESULT,
                },
                None,
            );
        };
        let Ok(meta) = file.metadata() else {
            return (
                SignatureStatus::UntrustedOrTampered {
                    win32_status: ERROR_ACCESS_DENIED_HRESULT,
                },
                None,
            );
        };
        if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return (
                SignatureStatus::UntrustedOrTampered {
                    win32_status: ERROR_ACCESS_DENIED_HRESULT,
                },
                None,
            );
        }

        let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(wide_path.as_ptr()),
            hFile: HANDLE(file.as_raw_handle()),
            ..Default::default()
        };
        let mut trust = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_DISABLE_MD2_MD4,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

        let raw_status = unsafe {
            WinVerifyTrust(
                HWND::default(),
                &mut action,
                (&mut trust as *mut WINTRUST_DATA).cast(),
            )
        } as u32;
        // Capture `GetLastError()` immediately before `WTD_STATEACTION_CLOSE` can clobber it:
        // `WinVerifyTrust` returns `TRUST_E_NOSIGNATURE` for corrupted PKCS#7 structures as well!
        let verify_last_error = unsafe { GetLastError().0 };

        let leaf_sha256 = if raw_status == 0 {
            unsafe { extract_signer_cert_sha256(trust.hWVTStateData) }
        } else {
            None
        };

        // Always close WVT state handle before returning.
        trust.dwStateAction = WTD_STATEACTION_CLOSE;
        unsafe {
            let _ = WinVerifyTrust(
                HWND::default(),
                &mut action,
                (&mut trust as *mut WINTRUST_DATA).cast(),
            );
        }

        if raw_status == 0 {
            let Some((thumb_str, thumb_bytes)) = leaf_sha256 else {
                return (
                    SignatureStatus::UntrustedOrTampered {
                        win32_status: TRUST_E_EXPLICIT_DISTRUST_CODE,
                    },
                    None,
                );
            };
            if let Some(expected) = &expected_norm {
                if !constant_time_eq_64(&thumb_bytes, expected) {
                    return (
                        SignatureStatus::UntrustedOrTampered {
                            win32_status: TRUST_E_EXPLICIT_DISTRUST_CODE,
                        },
                        None,
                    );
                }
            }
            return (
                SignatureStatus::ValidTrustedPublisher {
                    thumbprint_sha256: thumb_str,
                },
                Some(file),
            );
        }

        if raw_status == TRUST_E_NOSIGNATURE_CODE
            && matches!(
                verify_last_error,
                TRUST_E_NOSIGNATURE_CODE
                    | TRUST_E_SUBJECT_FORM_UNKNOWN_CODE
                    | TRUST_E_PROVIDER_UNKNOWN_CODE
            )
        {
            return (SignatureStatus::Unsigned, Some(file));
        }

        let effective_err = if raw_status == TRUST_E_NOSIGNATURE_CODE && verify_last_error != 0 {
            verify_last_error
        } else {
            raw_status
        };
        (
            SignatureStatus::UntrustedOrTampered {
                win32_status: effective_err,
            },
            None,
        )
    }

    unsafe fn extract_signer_cert_sha256(state: HANDLE) -> Option<(String, [u8; 64])> {
        let provider = unsafe { WTHelperProvDataFromStateData(state) };
        if provider.is_null() {
            return None;
        }
        let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, false, 0).as_ref() }?;
        if signer.dwError != 0 {
            return None;
        }
        let signer_mut = std::ptr::from_ref(signer).cast_mut();
        let leaf = unsafe { WTHelperGetProvCertFromChain(signer_mut, 0).as_ref() }?;
        if leaf.dwError != 0 || leaf.pCert.is_null() {
            return None;
        }
        let cert = unsafe { &*leaf.pCert };
        if cert.pbCertEncoded.is_null() || cert.cbCertEncoded == 0 || cert.cbCertEncoded > 1024 * 1024
        {
            return None;
        }
        let der = unsafe { slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize) };
        let digest = Sha256::digest(der);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut ascii = [0u8; 64];
        for (idx, &byte) in digest.iter().enumerate() {
            ascii[idx * 2] = HEX[usize::from(byte >> 4)];
            ascii[idx * 2 + 1] = HEX[usize::from(byte & 0x0f)];
        }
        let text = String::from_utf8(ascii.to_vec()).ok()?;
        Some((text, ascii))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::fs;
    use std::path::PathBuf;

    fn find_signed_windows_pe() -> PathBuf {
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let mut candidates = vec![
            sys_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            sys_root.join(r"System32\notepad.exe"),
            sys_root.join(r"System32\cmd.exe"),
            sys_root.join(r"explorer.exe"),
            sys_root.join(r"System32\kernel32.dll"),
            sys_root.join(r"System32\ntdll.dll"),
        ];
        if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
            let pf86 = PathBuf::from(pf86);
            candidates.push(pf86.join(r"Microsoft\EdgeWebView\Application\msedgewebview2.exe"));
            candidates.push(pf86.join(r"Microsoft\Edge\Application\msedge.exe"));
            candidates.push(pf86.join(r"Windows Defender\MpCmdRun.exe"));
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            let pf = PathBuf::from(pf);
            candidates.push(pf.join(r"Microsoft\Edge\Application\msedge.exe"));
            candidates.push(pf.join(r"Windows Defender\MpCmdRun.exe"));
        }
        for candidate in candidates {
            if candidate.is_file()
                && candidate
                    .metadata()
                    .is_ok_and(|m| m.len() <= 32 * 1024 * 1024)
                && matches!(
                    verify_pe_signature(&candidate, None),
                    SignatureStatus::ValidTrustedPublisher { .. }
                )
            {
                return candidate;
            }
        }
        panic!("expected at least one embedded-Authenticode signed Windows PE binary");
    }

    #[test]
    fn verifies_signed_pe_pins_expected_thumbprint_and_rejects_mismatch() {
        let signed = find_signed_windows_pe();
        let status = verify_pe_signature(&signed, None);
        let SignatureStatus::ValidTrustedPublisher { thumbprint_sha256 } = status else {
            panic!("expected ValidTrustedPublisher, got {status:?}");
        };
        assert_eq!(thumbprint_sha256.len(), 64);
        assert!(thumbprint_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));

        // Exact thumbprint (case-insensitive) succeeds
        let upper = thumbprint_sha256.to_ascii_uppercase();
        assert_eq!(
            verify_pe_signature(&signed, Some(&upper)),
            SignatureStatus::ValidTrustedPublisher {
                thumbprint_sha256: thumbprint_sha256.clone()
            }
        );

        // Mismatched publisher thumbprint fails closed
        let wrong = "0000000000000000000000000000000000000000000000000000000000000000";
        assert!(matches!(
            verify_pe_signature(&signed, Some(wrong)),
            SignatureStatus::UntrustedOrTampered { .. }
        ));
    }

    #[test]
    fn classifies_unsigned_binary_and_detects_single_byte_tampering() {
        // 1. Current test runner binary has no Authenticode signature -> Unsigned
        let unsigned_exe = std::env::current_exe().unwrap();
        assert_eq!(
            verify_pe_signature(&unsigned_exe, None),
            SignatureStatus::Unsigned
        );
        assert!(check_binary_with_policy(
            &unsigned_exe,
            SignaturePolicy {
                require_signed: false,
                expected_thumbprint: None,
            }
        )
        .is_ok());
        assert!(check_binary_with_policy(&unsigned_exe, SignaturePolicy::release(None)).is_err());

        // 2. Copy an embedded-Authenticode signed PE and flip 1 byte in its body -> UntrustedOrTampered!
        let signed_src = find_signed_windows_pe();
        let dir = TestDir::new();
        let copy_path = dir.path().join("signed-copy.exe");
        fs::copy(&signed_src, &copy_path).unwrap();
        assert!(matches!(
            verify_pe_signature(&copy_path, None),
            SignatureStatus::ValidTrustedPublisher { .. }
        ));

        let mut bytes = fs::read(&copy_path).unwrap();
        assert!(bytes.len() > 2048);
        // Flip 1 byte inside the PE payload (after DOS/PE headers, before PKCS#7 signature table)
        let flip_idx = bytes.len() / 2;
        bytes[flip_idx] ^= 0xFF;
        fs::write(&copy_path, &bytes).unwrap();

        let tampered = verify_pe_signature(&copy_path, None);
        assert!(
            matches!(tampered, SignatureStatus::UntrustedOrTampered { .. }),
            "1-byte tampering must be blocked as UntrustedOrTampered, got {tampered:?}"
        );
        // Even in dev mode (`require_signed: false`), a tampered signature MUST fail closed!
        assert!(check_binary_with_policy(
            &copy_path,
            SignaturePolicy {
                require_signed: false,
                expected_thumbprint: None,
            }
        )
        .is_err());
    }

    #[test]
    fn rejects_relative_unc_and_missing_paths() {
        for bad in [
            Path::new("relative\\naru-cef.dll"),
            Path::new(r"\\server\share\naru-cef.dll"),
            Path::new(r"C:\Windows\System32\..\notepad.exe"),
            Path::new(r"C:\nonexistent-naru-binary-999999.exe"),
        ] {
            assert!(matches!(
                verify_pe_signature(bad, None),
                SignatureStatus::UntrustedOrTampered { .. }
            ));
        }

        // `compute_require_signed` MUST fail closed (`true`) in release builds or when a thumbprint is pinned.
        assert!(compute_require_signed(false, None, None));
        assert!(compute_require_signed(false, Some("0"), None));
        assert!(compute_require_signed(
            true,
            None,
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        ));
        assert!(compute_require_signed(true, Some("1"), None));
        assert!(!compute_require_signed(true, None, None));

        // `VerifiedBinaryGuard` keeps the file locked with `FILE_SHARE_READ` so concurrent
        // overwrite or delete attempts fail while the guard is alive!
        let dir = TestDir::new();
        let guarded_bin = dir.path().join("guarded.exe");
        fs::copy(std::env::current_exe().unwrap(), &guarded_bin).unwrap();
        let guard = check_and_pin_binary(
            &guarded_bin,
            SignaturePolicy {
                require_signed: false,
                expected_thumbprint: None,
            },
        )
        .expect("pin unsigned dev binary");
        assert!(fs::write(&guarded_bin, b"tamper-while-pinned").is_err());
        assert!(fs::remove_file(&guarded_bin).is_err());
        drop(guard);
        assert!(fs::remove_file(&guarded_bin).is_ok());
    }
}
