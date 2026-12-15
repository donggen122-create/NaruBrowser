//! M1 Windows 100% parity backend (`DPAPI`, `PROTECTED_DACL` + `FILE_FLAG_OPEN_REPARSE_POINT`,
//! Low IL Restricted Token + Job Object + Mitigation Policy, Win32 CEF Alloy Views).

use super::{
    validate_private_file_name, PlatformCefCapabilities, PlatformCefHost, PlatformFsAudit,
    PlatformIsolatedPlugin, PlatformKind, PlatformPluginBinaryProof, PlatformPluginLaunchPolicy,
    PlatformPluginLimits, PlatformPrivateFs, PlatformSandboxCapabilities, PlatformSecretStore,
};
use crate::ai::credentials;
use crate::channels::ZeroizingBytes;
use crate::channels_plugin::{
    pin_channel_plugin_exe, DEFAULT_JOB_MEMORY_BYTES, MAX_ACTIVE_PROCESSES, MAX_JOB_MEMORY_BYTES,
    MIN_JOB_MEMORY_BYTES,
};
use crate::windows_security::{audit_path, harden_existing_tree, prepare_private_directory, AclAuditReport, AclPolicy};
use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

pub struct WindowsSecretStore;

impl PlatformSecretStore for WindowsSecretStore {
    fn backend_name(&self) -> &'static str {
        "windows-dpapi"
    }

    fn hardware_backed(&self) -> bool {
        // User-scope DPAPI protects at rest under the OS account without guaranteeing TPM hardware sealing.
        false
    }

    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        credentials::protect(plaintext, true)
    }

    fn unseal(&self, ciphertext: &[u8]) -> Result<ZeroizingBytes, String> {
        let plain = credentials::protect(ciphertext, false)?;
        Ok(ZeroizingBytes::new(plain))
    }
}

pub struct WindowsPrivateFs;

fn to_platform_audit(report: AclAuditReport) -> PlatformFsAudit {
    PlatformFsAudit {
        platform: PlatformKind::Windows,
        persistent_acls: report.volume_persistent_acls,
        owner_only_protected: report.dacl_protected && report.unexpected_aces == 0,
        is_reparse_or_symlink: report.is_reparse_point,
        hardlink_count: report.hardlink_count,
        unexpected_aces: report.unexpected_aces,
    }
}

fn replace_file_write_through(source: &Path, target: &Path) -> io::Result<()> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    let src_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if src_w[..src_w.len() - 1].contains(&0) || dst_w[..dst_w.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains interior NUL",
        ));
    }
    if unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl PlatformPrivateFs for WindowsPrivateFs {
    fn backend_name(&self) -> &'static str {
        "windows-ntfs-protected-dacl"
    }

    fn prepare_private_directory(
        &self,
        path: &Path,
        allow_insecure_dev_fs: bool,
    ) -> io::Result<PlatformFsAudit> {
        let held = prepare_private_directory(
            path,
            AclPolicy {
                allow_insecure_dev_fs,
                is_directory: true,
            },
        )?;
        Ok(to_platform_audit(held.audit()?))
    }

    fn harden_existing_tree(
        &self,
        root: &Path,
        allow_insecure_dev_fs: bool,
    ) -> io::Result<PlatformFsAudit> {
        let report = harden_existing_tree(
            root,
            AclPolicy {
                allow_insecure_dev_fs,
                is_directory: true,
            },
        )?;
        Ok(to_platform_audit(report))
    }

    fn audit_path(&self, path: &Path) -> io::Result<PlatformFsAudit> {
        Ok(to_platform_audit(audit_path(path)?))
    }

    fn write_atomic_private_file(
        &self,
        dir: &Path,
        file_name: &str,
        bytes: &[u8],
        allow_insecure_dev_fs: bool,
    ) -> io::Result<()> {
        validate_private_file_name(file_name)?;
        let held = prepare_private_directory(
            dir,
            AclPolicy {
                allow_insecure_dev_fs,
                is_directory: true,
            },
        )?;
        let tmp_name = format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4().simple());
        let tmp_path = held.path().join(&tmp_name);
        let dst_path = held.path().join(file_name);

        let result = (|| -> io::Result<()> {
            let mut file = held.open_private_file(&tmp_name, false)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            replace_file_write_through(&tmp_path, &dst_path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        result
    }
}

pub struct WindowsIsolatedPlugin;

impl PlatformIsolatedPlugin for WindowsIsolatedPlugin {
    fn backend_name(&self) -> &'static str {
        "windows-low-il-restricted-job-mitigation"
    }

    fn sandbox_capabilities(&self) -> PlatformSandboxCapabilities {
        PlatformSandboxCapabilities {
            platform: PlatformKind::Windows,
            mechanism: "Low IL (S-1-16-4096) + Restricted Token + JobObject + MitigationPolicy + HandleList",
            anti_toctou_pinned_open: true,
            network_isolation_supported: false,
            fail_closed_on_missing_primitive: true,
            runtime_wired: true,
        }
    }

    fn verify_pinned_binary(
        &self,
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PlatformPluginBinaryProof, String> {
        let raw = path
            .to_str()
            .ok_or_else(|| "플러그인 실행 파일 경로가 올바른 UTF-8이 아닙니다.".to_string())?;
        let (canonical_path, sha256_hex) =
            pin_channel_plugin_exe(raw, Some(expected_sha256_hex))?;
        Ok(PlatformPluginBinaryProof {
            canonical_path,
            sha256_hex,
            hardlink_verified: true,
            non_reparse_verified: true,
        })
    }

    fn build_launch_policy(
        &self,
        limits: PlatformPluginLimits,
    ) -> Result<PlatformPluginLaunchPolicy, String> {
        let max_active_processes = if limits.max_active_processes == 0 {
            MAX_ACTIVE_PROCESSES
        } else {
            limits.max_active_processes.min(MAX_ACTIVE_PROCESSES)
        };
        let clamped_mem = limits
            .max_memory_bytes
            .clamp(MIN_JOB_MEMORY_BYTES, MAX_JOB_MEMORY_BYTES);
        let max_memory_bytes = if limits.max_memory_bytes == 0 {
            DEFAULT_JOB_MEMORY_BYTES
        } else {
            clamped_mem
        };
        Ok(PlatformPluginLaunchPolicy {
            platform: PlatformKind::Windows,
            isolation_mode: "restricted-token-low-il-job-object",
            clear_environment: true,
            token_in_stdin_or_xpc_only: true,
            max_active_processes,
            max_memory_bytes,
        })
    }
}

pub struct WindowsCefHost;

impl PlatformCefHost for WindowsCefHost {
    fn host_capabilities(&self) -> PlatformCefCapabilities {
        PlatformCefCapabilities {
            platform: PlatformKind::Windows,
            window_backend: "win32-hwnd-views",
            runtime_style: "cef-alloy-views",
            otr_zero_disk_bytes: true,
            restricted_page_enforced: true,
            runtime_wired: true,
        }
    }
}
