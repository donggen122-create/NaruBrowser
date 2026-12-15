//! M3 macOS security & runtime design/implementation (`App-Sandboxed XPC Service`,
//! Hardened Runtime + Notarization, Keychain `biometryCurrentSet`, `O_NOFOLLOW` + `F_FULLFSYNC`).
//!
//! Explicitly prohibits Apple's deprecated `sandbox_init` string-profile API as a long-term
//! boundary in favor of App-Sandboxed XPC Services (`docs/CROSS_PLATFORM_ROADMAP.md` §3.1).

use super::{
    PlatformCefCapabilities, PlatformCefHost, PlatformIsolatedPlugin, PlatformKind,
    PlatformPluginBinaryProof, PlatformPluginLaunchPolicy, PlatformPluginLimits,
    PlatformSandboxCapabilities,
};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacOsPluginArchitecture {
    /// Long-term standard: isolated `.xpc` service inside app bundle with `app-sandbox = true`
    /// and zero user/home/vault filesystem entitlements.
    AppSandboxedXpcService,
    /// Short-term transition only: Hardened Runtime + SecStaticCode signature + SHA-256 pin.
    NotarizedHardenedRuntimeShortTerm,
}

impl MacOsPluginArchitecture {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppSandboxedXpcService => "macos-app-sandboxed-xpc-service",
            Self::NotarizedHardenedRuntimeShortTerm => "macos-hardened-runtime-short-term",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacOsTokenTransport {
    XpcMemoryZeroized,
    ArgvOrEnvDisallowed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsXpcEntitlements {
    pub app_sandbox: bool,
    pub allow_user_selected_files: bool,
    pub allow_home_dir: bool,
    pub allow_network_server: bool,
    pub disable_library_validation: bool,
    pub allow_unsigned_executable_memory: bool,
    pub hardened_runtime: bool,
    pub token_transport: MacOsTokenTransport,
    pub uses_deprecated_seatbelt_string_profile: bool,
}

impl Default for MacOsXpcEntitlements {
    fn default() -> Self {
        Self::strict_default()
    }
}

impl MacOsXpcEntitlements {
    pub const fn strict_default() -> Self {
        Self {
            app_sandbox: true,
            allow_user_selected_files: false,
            allow_home_dir: false,
            allow_network_server: false,
            disable_library_validation: false,
            allow_unsigned_executable_memory: false,
            hardened_runtime: true,
            token_transport: MacOsTokenTransport::XpcMemoryZeroized,
            uses_deprecated_seatbelt_string_profile: false,
        }
    }
}

/// Validates macOS XPC plugin service entitlements (`docs/CROSS_PLATFORM_ROADMAP.md` §3.1).
/// Enforces fail-closed invariants so plugins cannot access `~/Library/Application Support/NaruBrowser`.
pub fn validate_xpc_entitlements(ent: &MacOsXpcEntitlements) -> Result<(), String> {
    if ent.uses_deprecated_seatbelt_string_profile {
        return Err("deprecated macOS Seatbelt string-profile initializer is forbidden".into());
    }
    if !ent.app_sandbox {
        return Err("com.apple.security.app-sandbox must be true for plugin XPC service".into());
    }
    if !ent.hardened_runtime {
        return Err("Hardened Runtime must be enabled for codesign/notarization".into());
    }
    if ent.allow_user_selected_files || ent.allow_home_dir {
        return Err("XPC plugin service must not hold home or user-selected file entitlements".into());
    }
    if ent.allow_network_server {
        return Err("XPC plugin service must not accept inbound network connections".into());
    }
    if ent.disable_library_validation || ent.allow_unsigned_executable_memory {
        return Err("Hardened Runtime cs.* security relaxations are prohibited".into());
    }
    if ent.token_transport != MacOsTokenTransport::XpcMemoryZeroized {
        return Err("channel tokens must be passed solely via zeroized XPC memory".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsKeychainPolicy {
    pub biometry_current_set: bool,
    pub this_device_only: bool,
    pub requires_notarized_codesign: bool,
}

impl Default for MacOsKeychainPolicy {
    fn default() -> Self {
        Self {
            biometry_current_set: true,
            this_device_only: true,
            requires_notarized_codesign: true,
        }
    }
}

pub struct MacOsIsolatedPlugin {
    pub architecture: MacOsPluginArchitecture,
    pub entitlements: MacOsXpcEntitlements,
}

impl Default for MacOsIsolatedPlugin {
    fn default() -> Self {
        Self {
            architecture: MacOsPluginArchitecture::AppSandboxedXpcService,
            entitlements: MacOsXpcEntitlements::strict_default(),
        }
    }
}

impl PlatformIsolatedPlugin for MacOsIsolatedPlugin {
    fn backend_name(&self) -> &'static str {
        self.architecture.as_str()
    }

    fn sandbox_capabilities(&self) -> PlatformSandboxCapabilities {
        PlatformSandboxCapabilities {
            platform: PlatformKind::MacOs,
            mechanism: "App-Sandboxed XPC Service + Hardened Runtime + SecStaticCode + SHA-256 Pin",
            anti_toctou_pinned_open: true,
            network_isolation_supported: true,
            fail_closed_on_missing_primitive: true,
            runtime_wired: false,
        }
    }

    fn verify_pinned_binary(
        &self,
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PlatformPluginBinaryProof, String> {
        #[cfg(target_os = "macos")]
        {
            native::verify_pinned_binary_macos(path, expected_sha256_hex)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (path, expected_sha256_hex);
            Err("macOS XPC/Mach-O binary pinning requires macOS runtime".into())
        }
    }

    fn build_launch_policy(
        &self,
        limits: PlatformPluginLimits,
    ) -> Result<PlatformPluginLaunchPolicy, String> {
        validate_xpc_entitlements(&self.entitlements)?;
        Ok(PlatformPluginLaunchPolicy {
            platform: PlatformKind::MacOs,
            isolation_mode: self.architecture.as_str(),
            clear_environment: true,
            token_in_stdin_or_xpc_only: true,
            max_active_processes: limits.max_active_processes.clamp(1, 1),
            max_memory_bytes: if limits.max_memory_bytes == 0 {
                256 * 1024 * 1024
            } else {
                limits.max_memory_bytes.clamp(64 * 1024 * 1024, 1024 * 1024 * 1024)
            },
        })
    }
}

pub struct MacOsCefHost;

impl PlatformCefHost for MacOsCefHost {
    fn host_capabilities(&self) -> PlatformCefCapabilities {
        PlatformCefCapabilities {
            platform: PlatformKind::MacOs,
            window_backend: "cocoa-nswindow-cef-views",
            runtime_style: "cef-alloy-views",
            otr_zero_disk_bytes: true,
            restricted_page_enforced: true,
            runtime_wired: false,
        }
    }
}

#[cfg(target_os = "macos")]
pub use native::{open_and_verify_pinned_binary_macos, MacOsPrivateFs, MacOsSecretStore, PinnedMacOsBinary};

#[cfg(target_os = "macos")]
mod native {
    use super::super::{
        validate_private_file_name, PlatformFsAudit, PlatformKind, PlatformPluginBinaryProof,
        PlatformPrivateFs, PlatformSecretStore,
    };
    use super::MacOsKeychainPolicy;
    use crate::channels::ZeroizingBytes;
    use sha2::{Digest, Sha256};
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
    use std::path::Path;

    const O_RDONLY: c_int = 0x0000;
    const O_WRONLY: c_int = 0x0001;
    const O_CREAT: c_int = 0x0200;
    const O_EXCL: c_int = 0x0800;
    const O_NOFOLLOW: c_int = 0x0100;
    const O_CLOEXEC: c_int = 0x0100_0000;
    const F_FULLFSYNC: c_int = 51;
    const MAX_HARDEN_DEPTH: usize = 32;

    #[link(name = "c")]
    unsafe extern "C" {
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        fn geteuid() -> c_uint;
        fn rename(old: *const c_char, new: *const c_char) -> c_int;
    }

    pub struct PinnedMacOsBinary {
        pub proof: PlatformPluginBinaryProof,
        file: File,
    }

    impl PinnedMacOsBinary {
        pub fn as_raw_fd(&self) -> RawFd {
            self.file.as_raw_fd()
        }
    }

    fn path_to_cstr(path: &Path) -> io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in path"))
    }

    pub fn open_and_verify_pinned_binary_macos(
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PinnedMacOsBinary, String> {
        let norm_expected = expected_sha256_hex.trim().to_ascii_lowercase();
        if norm_expected.len() != 64
            || !norm_expected
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("invalid expected SHA-256 hex digest".into());
        }
        let c_path = path_to_cstr(path).map_err(|e| e.to_string())?;
        let fd = unsafe { open(c_path.as_ptr(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC, 0) };
        if fd < 0 {
            return Err(format!(
                "open(O_NOFOLLOW) failed: {}",
                io::Error::last_os_error()
            ));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("plugin target is not a regular file".into());
        }
        if meta.nlink() != 1 {
            return Err("plugin binary with multiple hardlinks is rejected".into());
        }
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = file.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let actual_sha256: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if actual_sha256 != norm_expected {
            return Err("macOS plugin SHA-256 mismatch".into());
        }
        let canonical_path = fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        Ok(PinnedMacOsBinary {
            proof: PlatformPluginBinaryProof {
                canonical_path,
                sha256_hex: actual_sha256,
                hardlink_verified: true,
                non_reparse_verified: true,
            },
            file,
        })
    }

    pub fn verify_pinned_binary_macos(
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PlatformPluginBinaryProof, String> {
        open_and_verify_pinned_binary_macos(path, expected_sha256_hex).map(|pinned| pinned.proof)
    }

    #[derive(Debug, Clone, Default)]
    pub struct MacOsSecretStore {
        pub policy: MacOsKeychainPolicy,
    }

    impl PlatformSecretStore for MacOsSecretStore {
        fn backend_name(&self) -> &'static str {
            if self.policy.biometry_current_set {
                "macos-keychain-biometry-current-set"
            } else {
                "macos-keychain-this-device-only"
            }
        }

        fn hardware_backed(&self) -> bool {
            false
        }

        fn seal(&self, _plaintext: &[u8]) -> Result<Vec<u8>, String> {
            Err("macOS Keychain SecAccessControl item must be provisioned in signed .app".into())
        }

        fn unseal(&self, _ciphertext: &[u8]) -> Result<ZeroizingBytes, String> {
            Err("macOS Keychain SecAccessControl item must be provisioned in signed .app".into())
        }
    }

    fn harden_tree_recursive(path: &Path, is_root: bool, depth: usize) -> io::Result<()> {
        if depth > MAX_HARDEN_DEPTH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private tree depth limit exceeded",
            ));
        }
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing symlink inside private tree",
            ));
        }
        if meta.is_dir() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                harden_tree_recursive(&entry.path(), false, depth + 1)?;
            }
            Ok(())
        } else if meta.is_file() && !is_root {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unexpected non-regular entry inside private tree",
            ))
        }
    }

    pub struct MacOsPrivateFs;

    impl PlatformPrivateFs for MacOsPrivateFs {
        fn backend_name(&self) -> &'static str {
            "macos-o-nofollow-f-fullfsync"
        }

        fn prepare_private_directory(
            &self,
            path: &Path,
            _allow_insecure_dev_fs: bool,
        ) -> io::Result<PlatformFsAudit> {
            if !path.exists() {
                let mut builder = fs::DirBuilder::new();
                builder.recursive(true).mode(0o700);
                builder.create(path)?;
            }
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked private directory",
                ));
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            self.audit_path(path)
        }

        fn harden_existing_tree(
            &self,
            root: &Path,
            allow_insecure_dev_fs: bool,
        ) -> io::Result<PlatformFsAudit> {
            let _ = allow_insecure_dev_fs;
            if !root.exists() {
                return self.prepare_private_directory(root, allow_insecure_dev_fs);
            }
            harden_tree_recursive(root, true, 0)?;
            self.audit_path(root)
        }

        fn audit_path(&self, path: &Path) -> io::Result<PlatformFsAudit> {
            let meta = fs::symlink_metadata(path)?;
            let is_sym = meta.file_type().is_symlink();
            let mode = meta.mode() & 0o777;
            let owner_only_mode = (mode & 0o077) == 0;
            let owner_matches = meta.uid() == unsafe { geteuid() };
            let unexpected_aces = usize::from(!owner_only_mode) + usize::from(!owner_matches);
            Ok(PlatformFsAudit {
                platform: PlatformKind::MacOs,
                persistent_acls: false,
                owner_only_protected: owner_only_mode && owner_matches && !is_sym,
                is_reparse_or_symlink: is_sym,
                hardlink_count: meta.nlink() as u32,
                unexpected_aces,
            })
        }

        fn write_atomic_private_file(
            &self,
            dir: &Path,
            file_name: &str,
            bytes: &[u8],
            allow_insecure_dev_fs: bool,
        ) -> io::Result<()> {
            validate_private_file_name(file_name)?;
            self.prepare_private_directory(dir, allow_insecure_dev_fs)?;

            let tmp_name = format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4().simple());
            let tmp_path = dir.join(&tmp_name);
            let dst_path = dir.join(file_name);
            let tmp_c = path_to_cstr(&tmp_path)?;
            let dst_c = path_to_cstr(&dst_path)?;
            let dir_c = path_to_cstr(dir)?;

            // Strict `O_NOFOLLOW` without any symlink-open flag (`ELOOP` on pre-planted symlink).
            let fd = unsafe {
                open(
                    tmp_c.as_ptr(),
                    O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC,
                    0o600 as c_uint,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut file = unsafe { File::from_raw_fd(fd) };
            let write_res = (|| -> io::Result<()> {
                file.write_all(bytes)?;
                if unsafe { fcntl(file.as_raw_fd(), F_FULLFSYNC) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                drop(file);
                if unsafe { rename(tmp_c.as_ptr(), dst_c.as_ptr()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                let dir_fd = unsafe { open(dir_c.as_ptr(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC, 0) };
                if dir_fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let dir_file = unsafe { File::from_raw_fd(dir_fd) };
                let dir_meta = dir_file.metadata()?;
                if !dir_meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "private directory changed to non-directory",
                    ));
                }
                if unsafe { fcntl(dir_file.as_raw_fd(), F_FULLFSYNC) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })();
            if write_res.is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
            write_res
        }
    }
}
