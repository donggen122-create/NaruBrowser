//! Cross-platform security boundary abstractions (`docs/CROSS_PLATFORM_ROADMAP.md`, M1–M4).
//!
//! Guarantees 1:1 parity across Windows, Linux (Kernel 6.2+ / Ubuntu 24.04+ AppArmor fallback),
//! and macOS (App-Sandboxed XPC Service + Keychain + `F_FULLFSYNC` + Notarization) without weakening
//! any Chapter 3 security invariant (`PROTECTED_DACL`, `FILE_FLAG_OPEN_REPARSE_POINT`, Low IL +
//! Job Object, DPAPI/ZeroizingBytes).

pub mod linux;
pub mod macos;
#[cfg(windows)]
pub mod windows;

use crate::channels::ZeroizingBytes;
use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformKind {
    Windows,
    Linux,
    MacOs,
    Other,
}

impl PlatformKind {
    pub const fn current() -> Self {
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            Self::Other
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformFsAudit {
    pub platform: PlatformKind,
    pub persistent_acls: bool,
    pub owner_only_protected: bool,
    pub is_reparse_or_symlink: bool,
    pub hardlink_count: u32,
    pub unexpected_aces: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformSandboxCapabilities {
    pub platform: PlatformKind,
    pub mechanism: &'static str,
    pub anti_toctou_pinned_open: bool,
    pub network_isolation_supported: bool,
    pub fail_closed_on_missing_primitive: bool,
    pub runtime_wired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformPluginLimits {
    pub max_active_processes: u32,
    pub max_memory_bytes: usize,
    pub io_timeout_secs: u64,
}

impl Default for PlatformPluginLimits {
    fn default() -> Self {
        Self {
            max_active_processes: 1,
            max_memory_bytes: 256 * 1024 * 1024,
            io_timeout_secs: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformPluginBinaryProof {
    pub canonical_path: String,
    pub sha256_hex: String,
    pub hardlink_verified: bool,
    pub non_reparse_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformPluginLaunchPolicy {
    pub platform: PlatformKind,
    pub isolation_mode: &'static str,
    pub clear_environment: bool,
    pub token_in_stdin_or_xpc_only: bool,
    pub max_active_processes: u32,
    pub max_memory_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformCefCapabilities {
    pub platform: PlatformKind,
    pub window_backend: &'static str,
    pub runtime_style: &'static str,
    pub otr_zero_disk_bytes: bool,
    pub restricted_page_enforced: bool,
    pub runtime_wired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformSummary {
    pub platform: PlatformKind,
    pub secret_store_backend: &'static str,
    pub hardware_secret_seal: bool,
    pub private_fs_backend: &'static str,
    pub isolated_plugin_backend: &'static str,
    pub cef_host_capabilities: PlatformCefCapabilities,
}

/// Seals and unseals profile/device secrets using OS user protection without ever leaving
/// plaintext DEKs unencrypted on disk or surviving drops in non-zeroized buffers.
pub trait PlatformSecretStore: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn hardware_backed(&self) -> bool;
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String>;
    fn unseal(&self, ciphertext: &[u8]) -> Result<ZeroizingBytes, String>;
}

/// Enforces non-reparse, single-hardlink, owner-protected private directories and crash-safe
/// atomic file replacement across OS filesystems.
pub trait PlatformPrivateFs: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn prepare_private_directory(
        &self,
        path: &Path,
        allow_insecure_dev_fs: bool,
    ) -> io::Result<PlatformFsAudit>;
    fn harden_existing_tree(
        &self,
        root: &Path,
        allow_insecure_dev_fs: bool,
    ) -> io::Result<PlatformFsAudit>;
    fn audit_path(&self, path: &Path) -> io::Result<PlatformFsAudit>;
    fn write_atomic_private_file(
        &self,
        dir: &Path,
        file_name: &str,
        bytes: &[u8],
        allow_insecure_dev_fs: bool,
    ) -> io::Result<()>;
}

/// Pins and isolates external channel plugin binaries with TOCTOU-free handle/hash validation
/// and fail-closed OS process containment.
pub trait PlatformIsolatedPlugin: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn sandbox_capabilities(&self) -> PlatformSandboxCapabilities;
    fn verify_pinned_binary(
        &self,
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PlatformPluginBinaryProof, String>;
    fn build_launch_policy(
        &self,
        limits: PlatformPluginLimits,
    ) -> Result<PlatformPluginLaunchPolicy, String>;
}

/// Describes the CEF host frame & OTR isolation surface invariants for the active OS.
pub trait PlatformCefHost: Send + Sync {
    fn host_capabilities(&self) -> PlatformCefCapabilities;
}

/// Validates a single relative filename (no separators, drive letters, trailing dot/space, or NUL).
pub fn validate_private_file_name(file_name: &str) -> io::Result<()> {
    if file_name.is_empty()
        || file_name.contains(['/', '\\', ':', '\0'])
        || file_name.ends_with([' ', '.'])
        || matches!(file_name, "." | "..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid private file name",
        ));
    }
    Ok(())
}

pub fn current_secret_store() -> Box<dyn PlatformSecretStore> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsSecretStore)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxSecretStore::default())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsSecretStore::default())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Box::new(UnsupportedPlatformBackend)
    }
}

pub fn current_private_fs() -> Box<dyn PlatformPrivateFs> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsPrivateFs)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxPrivateFs)
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsPrivateFs)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Box::new(UnsupportedPlatformBackend)
    }
}

pub fn current_isolated_plugin() -> Box<dyn PlatformIsolatedPlugin> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsIsolatedPlugin)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxIsolatedPlugin::default())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsIsolatedPlugin::default())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Box::new(UnsupportedPlatformBackend)
    }
}

pub fn current_cef_host() -> Box<dyn PlatformCefHost> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsCefHost)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxCefHost)
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsCefHost)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Box::new(UnsupportedPlatformBackend)
    }
}

pub fn current_platform_summary() -> PlatformSummary {
    let secret = current_secret_store();
    let fs_backend = current_private_fs();
    let plugin = current_isolated_plugin();
    let cef = current_cef_host();
    PlatformSummary {
        platform: PlatformKind::current(),
        secret_store_backend: secret.backend_name(),
        hardware_secret_seal: secret.hardware_backed(),
        private_fs_backend: fs_backend.backend_name(),
        isolated_plugin_backend: plugin.backend_name(),
        cef_host_capabilities: cef.host_capabilities(),
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
struct UnsupportedPlatformBackend;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl PlatformSecretStore for UnsupportedPlatformBackend {
    fn backend_name(&self) -> &'static str {
        "unsupported"
    }
    fn hardware_backed(&self) -> bool {
        false
    }
    fn seal(&self, _plaintext: &[u8]) -> Result<Vec<u8>, String> {
        Err("unsupported platform secret store".into())
    }
    fn unseal(&self, _ciphertext: &[u8]) -> Result<ZeroizingBytes, String> {
        Err("unsupported platform secret store".into())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl PlatformPrivateFs for UnsupportedPlatformBackend {
    fn backend_name(&self) -> &'static str {
        "unsupported"
    }
    fn prepare_private_directory(
        &self,
        _path: &Path,
        _allow_insecure_dev_fs: bool,
    ) -> io::Result<PlatformFsAudit> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported platform private fs",
        ))
    }
    fn harden_existing_tree(
        &self,
        _root: &Path,
        _allow_insecure_dev_fs: bool,
    ) -> io::Result<PlatformFsAudit> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported platform private fs",
        ))
    }
    fn audit_path(&self, _path: &Path) -> io::Result<PlatformFsAudit> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported platform private fs",
        ))
    }
    fn write_atomic_private_file(
        &self,
        _dir: &Path,
        _file_name: &str,
        _bytes: &[u8],
        _allow_insecure_dev_fs: bool,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported platform private fs",
        ))
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl PlatformIsolatedPlugin for UnsupportedPlatformBackend {
    fn backend_name(&self) -> &'static str {
        "unsupported"
    }
    fn sandbox_capabilities(&self) -> PlatformSandboxCapabilities {
        PlatformSandboxCapabilities {
            platform: PlatformKind::Other,
            mechanism: "unsupported",
            anti_toctou_pinned_open: false,
            network_isolation_supported: false,
            fail_closed_on_missing_primitive: true,
            runtime_wired: false,
        }
    }
    fn verify_pinned_binary(
        &self,
        _path: &Path,
        _expected_sha256_hex: &str,
    ) -> Result<PlatformPluginBinaryProof, String> {
        Err("unsupported platform plugin sandbox".into())
    }
    fn build_launch_policy(
        &self,
        _limits: PlatformPluginLimits,
    ) -> Result<PlatformPluginLaunchPolicy, String> {
        Err("unsupported platform plugin sandbox".into())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl PlatformCefHost for UnsupportedPlatformBackend {
    fn host_capabilities(&self) -> PlatformCefCapabilities {
        PlatformCefCapabilities {
            platform: PlatformKind::Other,
            window_backend: "unsupported",
            runtime_style: "unsupported",
            otr_zero_disk_bytes: false,
            restricted_page_enforced: false,
            runtime_wired: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_platform_summary_and_file_name_validation() {
        let summary = current_platform_summary();
        assert_eq!(summary.platform, PlatformKind::current());
        assert!(summary.cef_host_capabilities.otr_zero_disk_bytes);
        assert!(summary.cef_host_capabilities.restricted_page_enforced);

        assert!(validate_private_file_name("workspace-sessions.json").is_ok());
        assert!(validate_private_file_name("").is_err());
        assert!(validate_private_file_name("../vault.dpapi").is_err());
        assert!(validate_private_file_name("bad:name").is_err());
        assert!(validate_private_file_name("dot.").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_m1_parity_secret_fs_and_plugin_policy() {
        let secret = current_secret_store();
        assert_eq!(secret.backend_name(), "windows-dpapi");
        assert!(!secret.hardware_backed());
        let sealed = secret.seal(b"naru-m1-secret").unwrap();
        assert_ne!(sealed, b"naru-m1-secret");
        let unsealed = secret.unseal(&sealed).unwrap();
        assert_eq!(unsealed.as_bytes(), b"naru-m1-secret");
        assert!(format!("{unsealed:?}").contains("REDACTED"));

        let fs_backend = current_private_fs();
        assert_eq!(fs_backend.backend_name(), "windows-ntfs-protected-dacl");
        let tmp_dir = std::env::temp_dir().join(format!("naru-m1-fs-{}", uuid::Uuid::new_v4()));
        let prep = fs_backend.prepare_private_directory(&tmp_dir, true).unwrap();
        assert!(!prep.is_reparse_or_symlink);

        fs_backend
            .write_atomic_private_file(&tmp_dir, "state.json", b"{\"v\":1}", true)
            .unwrap();
        assert_eq!(
            std::fs::read(tmp_dir.join("state.json")).unwrap(),
            b"{\"v\":1}"
        );
        let audit = fs_backend.audit_path(&tmp_dir.join("state.json")).unwrap();
        assert!(!audit.is_reparse_or_symlink);
        assert_eq!(audit.hardlink_count, 1);

        let _ = std::fs::remove_dir_all(&tmp_dir);

        let plugin = current_isolated_plugin();
        let caps = plugin.sandbox_capabilities();
        assert!(caps.anti_toctou_pinned_open);
        assert!(caps.fail_closed_on_missing_primitive);
        assert!(caps.runtime_wired);
        assert!(current_cef_host().host_capabilities().runtime_wired);
        let policy = plugin
            .build_launch_policy(PlatformPluginLimits::default())
            .unwrap();
        assert!(policy.clear_environment);
        assert!(policy.token_in_stdin_or_xpc_only);
        assert!(plugin
            .verify_pinned_binary(Path::new("C:\\Windows\\System32\\cmd.exe"), &"0".repeat(64))
            .is_err());
    }

    #[test]
    fn linux_m2_isolation_planning_and_binary_validation() {
        use super::linux::*;

        // Normal Linux Kernel 6.2+ with userns enabled
        let ok_userns = LinuxHostProbe {
            kernel: LinuxKernelVersion::new(6, 2, 0),
            landlock_abi: 3,
            seccomp_available: true,
            apparmor_restrict_unprivileged_userns: false,
            unprivileged_userns_clone_allowed: true,
        };
        let plan_u = plan_linux_isolation(&ok_userns, PlatformPluginLimits::default()).unwrap();
        assert_eq!(plan_u.mode, LinuxIsolationMode::UserNamespaceAndLandlock);
        assert!(plan_u.use_close_range_unshare);
        assert!(plan_u.enforce_no_new_privs);

        // Ubuntu 24.04 AppArmor restricts unprivileged userns -> fail-closed fallback
        let ubuntu_2404 = LinuxHostProbe {
            kernel: LinuxKernelVersion::new(6, 8, 0),
            landlock_abi: 4,
            seccomp_available: true,
            apparmor_restrict_unprivileged_userns: true,
            unprivileged_userns_clone_allowed: false,
        };
        let plan_aa = plan_linux_isolation(&ubuntu_2404, PlatformPluginLimits::default()).unwrap();
        assert_eq!(
            plan_aa.mode,
            LinuxIsolationMode::AppArmorFallbackNoNewPrivsLandlockSeccomp
        );

        // Fail-closed rejections: old kernel, low Landlock ABI, or missing seccomp
        let old_58 = LinuxHostProbe {
            kernel: LinuxKernelVersion::new(5, 8, 9),
            ..ok_userns
        };
        assert!(plan_linux_isolation(&old_58, PlatformPluginLimits::default()).is_err());

        let old_61 = LinuxHostProbe {
            kernel: LinuxKernelVersion::new(6, 1, 15),
            ..ok_userns
        };
        assert!(plan_linux_isolation(&old_61, PlatformPluginLimits::default()).is_err());

        let low_landlock = LinuxHostProbe {
            landlock_abi: 2,
            ..ubuntu_2404
        };
        assert!(plan_linux_isolation(&low_landlock, PlatformPluginLimits::default()).is_err());

        let no_seccomp = LinuxHostProbe {
            seccomp_available: false,
            ..ubuntu_2404
        };
        assert!(plan_linux_isolation(&no_seccomp, PlatformPluginLimits::default()).is_err());

        // Stat validation: 0o100755, nlink=1, uid=1000
        assert!(validate_linux_binary_stat(1, 0o100_755, 1000, 1000).is_ok());
        assert!(validate_linux_binary_stat(1, 0o100_755, 0, 1000).is_ok());
        assert!(validate_linux_binary_stat(2, 0o100_755, 1000, 1000).is_err());
        assert!(validate_linux_binary_stat(1, 0o100_775, 1000, 1000).is_err());
        assert!(validate_linux_binary_stat(1, 0o100_644, 1000, 1000).is_err());
        assert!(validate_linux_binary_stat(1, 0o040_755, 1000, 1000).is_err());
        assert!(validate_linux_binary_stat(1, 0o100_755, 2000, 1000).is_err());

        // Keyring tier selection
        assert_eq!(
            select_linux_keyring_mode(true, true),
            LinuxKeyringMode::Tpm2Pkcs11
        );
        assert_eq!(
            select_linux_keyring_mode(true, false),
            LinuxKeyringMode::SecretServiceLibsecret
        );
        assert_eq!(
            select_linux_keyring_mode(false, false),
            LinuxKeyringMode::MasterPasswordFailClosed
        );

        let default_linux_plugin = LinuxIsolatedPlugin::default();
        assert!(default_linux_plugin
            .build_launch_policy(PlatformPluginLimits::default())
            .is_err());
        assert!(!default_linux_plugin.sandbox_capabilities().runtime_wired);
        assert!(!LinuxCefHost.host_capabilities().runtime_wired);

        let linux_plugin = LinuxIsolatedPlugin { probe: ubuntu_2404 };
        let lpol = linux_plugin
            .build_launch_policy(PlatformPluginLimits::default())
            .unwrap();
        assert_eq!(lpol.platform, PlatformKind::Linux);
        assert!(lpol.clear_environment);

        assert_eq!(expected_linux_o_nofollow("x86_64"), Some(0x20000));
        assert_eq!(expected_linux_o_nofollow("aarch64"), Some(0x8000));
        assert!(compute_close_range_spans(2).is_err());
        assert_eq!(compute_close_range_spans(3).unwrap(), vec![(4, u32::MAX)]);
        assert_eq!(
            compute_close_range_spans(5).unwrap(),
            vec![(3, 4), (6, u32::MAX)]
        );
    }

    #[test]
    fn macos_m3_xpc_entitlements_and_keychain_contract() {
        use super::macos::*;

        let strict = MacOsXpcEntitlements::strict_default();
        assert!(validate_xpc_entitlements(&strict).is_ok());

        let with_deprecated = MacOsXpcEntitlements {
            uses_deprecated_seatbelt_string_profile: true,
            ..strict.clone()
        };
        assert!(validate_xpc_entitlements(&with_deprecated).is_err());

        let no_sandbox = MacOsXpcEntitlements {
            app_sandbox: false,
            ..strict.clone()
        };
        assert!(validate_xpc_entitlements(&no_sandbox).is_err());

        let home_leak = MacOsXpcEntitlements {
            allow_home_dir: true,
            ..strict.clone()
        };
        assert!(validate_xpc_entitlements(&home_leak).is_err());

        let user_files = MacOsXpcEntitlements {
            allow_user_selected_files: true,
            ..strict.clone()
        };
        assert!(validate_xpc_entitlements(&user_files).is_err());

        let jit_relaxed = MacOsXpcEntitlements {
            allow_unsigned_executable_memory: true,
            ..strict.clone()
        };
        assert!(validate_xpc_entitlements(&jit_relaxed).is_err());

        let bad_transport = MacOsXpcEntitlements {
            token_transport: MacOsTokenTransport::ArgvOrEnvDisallowed,
            ..strict
        };
        assert!(validate_xpc_entitlements(&bad_transport).is_err());

        let mac_plugin = MacOsIsolatedPlugin::default();
        assert!(!mac_plugin.sandbox_capabilities().runtime_wired);
        assert!(!MacOsCefHost.host_capabilities().runtime_wired);
        let mpol = mac_plugin
            .build_launch_policy(PlatformPluginLimits::default())
            .unwrap();
        assert_eq!(mpol.platform, PlatformKind::MacOs);
        assert_eq!(mpol.isolation_mode, "macos-app-sandboxed-xpc-service");

        let kc = MacOsKeychainPolicy::default();
        assert!(kc.biometry_current_set);
        assert!(kc.this_device_only);
        assert!(kc.requires_notarized_codesign);
    }
}
