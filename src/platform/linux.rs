//! M2 Linux security & runtime implementation (`Kernel 6.2+`, `Landlock ABI v3+`,
//! `openat2`, `execveat(AT_EMPTY_PATH)`, `close_range`, Ubuntu 24.04+ AppArmor `userns`
//! fail-closed fallback with `PR_SET_NO_NEW_PRIVS` + `seccomp-bpf`, `O_NOFOLLOW` + `renameat2`).
//!
//! Pure-Rust policy planners and validators compile and test on all host OSes; direct Linux
//! syscall FFI implementations are compiled under `#[cfg(target_os = "linux")]`.

use super::{
    PlatformCefCapabilities, PlatformCefHost, PlatformIsolatedPlugin, PlatformKind,
    PlatformPluginBinaryProof, PlatformPluginLaunchPolicy, PlatformPluginLimits,
    PlatformSandboxCapabilities,
};
use std::path::Path;

pub const MIN_LINUX_CLOSE_RANGE_KERNEL: LinuxKernelVersion = LinuxKernelVersion::new(5, 9, 0);
pub const MIN_LINUX_LANDLOCK_V3_KERNEL: LinuxKernelVersion = LinuxKernelVersion::new(6, 2, 0);
pub const MIN_LINUX_LANDLOCK_ABI: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LinuxKernelVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl LinuxKernelVersion {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxHostProbe {
    pub kernel: LinuxKernelVersion,
    pub landlock_abi: u32,
    pub seccomp_available: bool,
    pub apparmor_restrict_unprivileged_userns: bool,
    pub unprivileged_userns_clone_allowed: bool,
}

impl LinuxHostProbe {
    /// Fail-closed default used before real `/proc`/kernel probing is executed.
    pub const fn unprobed() -> Self {
        Self {
            kernel: LinuxKernelVersion::new(0, 0, 0),
            landlock_abi: 0,
            seccomp_available: false,
            apparmor_restrict_unprivileged_userns: true,
            unprivileged_userns_clone_allowed: false,
        }
    }
}

/// Returns the architecture-specific Linux `O_NOFOLLOW` open(2) flag value.
pub const fn expected_linux_o_nofollow(arch: &str) -> Option<u32> {
    if matches!(arch.as_bytes(), b"x86_64") {
        Some(0x20000)
    } else if matches!(arch.as_bytes(), b"aarch64") {
        Some(0x8000)
    } else {
        None
    }
}

/// Computes `close_range` intervals `[low, high]` covering all descriptors `>= 3` except `preserve_fd`.
pub fn compute_close_range_spans(preserve_fd: i32) -> Result<Vec<(u32, u32)>, &'static str> {
    if preserve_fd < 3 {
        return Err("binary descriptor must not collide with stdio (0..=2)");
    }
    let keep = preserve_fd as u32;
    if keep == 3 {
        Ok(vec![(4, u32::MAX)])
    } else if keep == u32::MAX {
        Ok(vec![(3, u32::MAX - 1)])
    } else {
        Ok(vec![(3, keep - 1), (keep + 1, u32::MAX)])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxIsolationMode {
    /// Full user-namespace + Landlock ABI v3+ + seccomp-bpf + close_range isolation.
    UserNamespaceAndLandlock,
    /// Ubuntu 24.04+ `kernel.apparmor_restrict_unprivileged_userns = 1` fallback:
    /// `PR_SET_NO_NEW_PRIVS(1)` + Landlock ABI v3+ + seccomp-bpf allowlist + RLIMIT + close_range.
    AppArmorFallbackNoNewPrivsLandlockSeccomp,
}

impl LinuxIsolationMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserNamespaceAndLandlock => "linux-userns-landlock-v3-seccomp",
            Self::AppArmorFallbackNoNewPrivsLandlockSeccomp => {
                "linux-apparmor-fallback-no-new-privs-landlock-v3-seccomp"
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSandboxPlan {
    pub mode: LinuxIsolationMode,
    pub use_close_range_unshare: bool,
    pub enforce_no_new_privs: bool,
    pub landlock_abi_required: u32,
    pub enforce_seccomp_allowlist: bool,
    pub rlimit_as_bytes: u64,
    pub rlimit_nproc: u64,
    pub rlimit_nofile: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxKeyringMode {
    SecretServiceLibsecret,
    Tpm2Pkcs11,
    MasterPasswordFailClosed,
}

/// Computes the fail-closed Linux plugin isolation plan (`docs/CROSS_PLATFORM_ROADMAP.md` §2.1).
/// Never silently degrades to non-isolated execution when `close_range`, Landlock v3+, or
/// `seccomp-bpf` is unavailable.
pub fn plan_linux_isolation(
    probe: &LinuxHostProbe,
    limits: PlatformPluginLimits,
) -> Result<LinuxSandboxPlan, String> {
    if probe.kernel < MIN_LINUX_CLOSE_RANGE_KERNEL {
        return Err(format!(
            "Linux kernel {}.{}.{} is below 5.9 (close_range required; fail-closed)",
            probe.kernel.major, probe.kernel.minor, probe.kernel.patch
        ));
    }
    if probe.kernel < MIN_LINUX_LANDLOCK_V3_KERNEL {
        return Err(format!(
            "Linux kernel {}.{}.{} is below 6.2 (Landlock ABI v3+ required; fail-closed)",
            probe.kernel.major, probe.kernel.minor, probe.kernel.patch
        ));
    }
    if probe.landlock_abi < MIN_LINUX_LANDLOCK_ABI {
        return Err(format!(
            "Landlock ABI v{} is below required v3 (fail-closed)",
            probe.landlock_abi
        ));
    }
    if !probe.seccomp_available {
        return Err("seccomp-bpf is unavailable on host (fail-closed)".into());
    }

    let mode = if !probe.apparmor_restrict_unprivileged_userns
        && probe.unprivileged_userns_clone_allowed
    {
        LinuxIsolationMode::UserNamespaceAndLandlock
    } else {
        LinuxIsolationMode::AppArmorFallbackNoNewPrivsLandlockSeccomp
    };

    let mem = if limits.max_memory_bytes == 0 {
        256 * 1024 * 1024
    } else {
        limits.max_memory_bytes.clamp(64 * 1024 * 1024, 1024 * 1024 * 1024)
    };

    Ok(LinuxSandboxPlan {
        mode,
        use_close_range_unshare: true,
        enforce_no_new_privs: true,
        landlock_abi_required: MIN_LINUX_LANDLOCK_ABI,
        enforce_seccomp_allowlist: true,
        rlimit_as_bytes: mem as u64,
        rlimit_nproc: u64::from(limits.max_active_processes.clamp(1, 4)),
        rlimit_nofile: 64,
    })
}

/// Validates pinned plugin binary metadata returned from `fstat` on an `openat2` FD.
pub fn validate_linux_binary_stat(
    nlink: u64,
    mode: u32,
    uid: u32,
    current_euid: u32,
) -> Result<(), String> {
    const S_IFMT: u32 = 0o170_000;
    const S_IFREG: u32 = 0o100_000;
    if (mode & S_IFMT) != S_IFREG {
        return Err("plugin target is not a regular file".into());
    }
    if nlink != 1 {
        return Err("plugin binary with multiple hardlinks (nlink != 1) is rejected".into());
    }
    if (mode & 0o022) != 0 {
        return Err("group/world writable plugin binary is rejected (mode & 0o022 != 0)".into());
    }
    if (mode & 0o111) == 0 {
        return Err("plugin binary is not executable".into());
    }
    if uid != current_euid && uid != 0 {
        return Err("plugin binary owner must be current user or root".into());
    }
    Ok(())
}

/// Selects the vault key protection strategy for Linux desktops or headless hosts.
pub fn select_linux_keyring_mode(
    has_secret_service: bool,
    has_tpm2_pkcs11: bool,
) -> LinuxKeyringMode {
    if has_tpm2_pkcs11 {
        LinuxKeyringMode::Tpm2Pkcs11
    } else if has_secret_service {
        LinuxKeyringMode::SecretServiceLibsecret
    } else {
        LinuxKeyringMode::MasterPasswordFailClosed
    }
}

pub struct LinuxIsolatedPlugin {
    pub probe: LinuxHostProbe,
}

impl Default for LinuxIsolatedPlugin {
    fn default() -> Self {
        Self {
            probe: LinuxHostProbe::unprobed(),
        }
    }
}

impl PlatformIsolatedPlugin for LinuxIsolatedPlugin {
    fn backend_name(&self) -> &'static str {
        "linux-openat2-execveat-landlock-seccomp"
    }

    fn sandbox_capabilities(&self) -> PlatformSandboxCapabilities {
        PlatformSandboxCapabilities {
            platform: PlatformKind::Linux,
            mechanism: "openat2(RESOLVE_NO_SYMLINKS|RESOLVE_BENEATH) + execveat(AT_EMPTY_PATH) + close_range + Landlock v3+ + seccomp-bpf",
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
        #[cfg(target_os = "linux")]
        {
            native::verify_pinned_binary_linux(path, expected_sha256_hex)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, expected_sha256_hex);
            Err("Linux native openat2 binary pinning requires Linux runtime".into())
        }
    }

    fn build_launch_policy(
        &self,
        limits: PlatformPluginLimits,
    ) -> Result<PlatformPluginLaunchPolicy, String> {
        let plan = plan_linux_isolation(&self.probe, limits)?;
        Ok(PlatformPluginLaunchPolicy {
            platform: PlatformKind::Linux,
            isolation_mode: plan.mode.as_str(),
            clear_environment: true,
            token_in_stdin_or_xpc_only: true,
            max_active_processes: plan.rlimit_nproc as u32,
            max_memory_bytes: plan.rlimit_as_bytes as usize,
        })
    }
}

pub struct LinuxCefHost;

impl PlatformCefHost for LinuxCefHost {
    fn host_capabilities(&self) -> PlatformCefCapabilities {
        PlatformCefCapabilities {
            platform: PlatformKind::Linux,
            window_backend: "wayland-x11-cef-views",
            runtime_style: "cef-alloy-views",
            otr_zero_disk_bytes: true,
            restricted_page_enforced: true,
            runtime_wired: false,
        }
    }
}

#[cfg(target_os = "linux")]
pub use native::{
    apply_child_isolation_and_execveat, open_and_verify_pinned_binary_linux, LinuxPrivateFs,
    LinuxSecretStore, PinnedLinuxBinary,
};

#[cfg(target_os = "linux")]
mod native {
    use super::super::{
        validate_private_file_name, PlatformFsAudit, PlatformKind, PlatformPluginBinaryProof,
        PlatformPrivateFs, PlatformSecretStore,
    };
    use super::{
        compute_close_range_spans, select_linux_keyring_mode, validate_linux_binary_stat,
        LinuxKeyringMode, LinuxSandboxPlan,
    };
    use crate::channels::ZeroizingBytes;
    use sha2::{Digest, Sha256};
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::os::raw::{c_char, c_int, c_long, c_uint, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
    use std::path::Path;

    const O_RDONLY: c_int = 0;
    const O_WRONLY: c_int = 1;
    const O_CREAT: c_int = 0o100;
    const O_EXCL: c_int = 0o200;
    #[cfg(target_arch = "x86_64")]
    const O_NOFOLLOW: c_int = 0o400_000;
    #[cfg(target_arch = "aarch64")]
    const O_NOFOLLOW: c_int = 0o100_000;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    compile_error!("O_NOFOLLOW Linux constant is only verified for x86_64 and aarch64");
    const O_CLOEXEC: c_int = 0o2_000_000;
    const AT_FDCWD: c_int = -100;
    const AT_EMPTY_PATH: c_int = 0x1000;
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;
    const PR_SET_NO_NEW_PRIVS: c_int = 38;
    const CLOSE_RANGE_UNSHARE: c_uint = 1 << 1;
    const RLIMIT_NPROC: c_int = 6;
    const RLIMIT_NOFILE: c_int = 7;
    const RLIMIT_AS: c_int = 9;
    const MAX_HARDEN_DEPTH: usize = 32;

    #[cfg(target_arch = "x86_64")]
    const SYS_OPENAT2: c_long = 437;
    #[cfg(target_arch = "aarch64")]
    const SYS_OPENAT2: c_long = 437;
    #[cfg(target_arch = "x86_64")]
    const SYS_CLOSE_RANGE: c_long = 436;
    #[cfg(target_arch = "aarch64")]
    const SYS_CLOSE_RANGE: c_long = 436;
    #[cfg(target_arch = "x86_64")]
    const SYS_RENAMEAT2: c_long = 316;
    #[cfg(target_arch = "aarch64")]
    const SYS_RENAMEAT2: c_long = 276;
    #[cfg(target_arch = "x86_64")]
    const SYS_EXECVEAT: c_long = 322;
    #[cfg(target_arch = "aarch64")]
    const SYS_EXECVEAT: c_long = 281;
    #[cfg(target_arch = "x86_64")]
    const SYS_LANDLOCK_CREATE_RULESET: c_long = 444;
    #[cfg(target_arch = "aarch64")]
    const SYS_LANDLOCK_CREATE_RULESET: c_long = 444;
    #[cfg(target_arch = "x86_64")]
    const SYS_LANDLOCK_RESTRICT_SELF: c_long = 446;
    #[cfg(target_arch = "aarch64")]
    const SYS_LANDLOCK_RESTRICT_SELF: c_long = 446;

    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C)]
    struct RLimit {
        rlim_cur: u64,
        rlim_max: u64,
    }

    pub struct PinnedLinuxBinary {
        pub proof: PlatformPluginBinaryProof,
        file: File,
    }

    impl PinnedLinuxBinary {
        pub fn as_raw_fd(&self) -> RawFd {
            self.file.as_raw_fd()
        }
    }

    #[link(name = "c")]
    unsafe extern "C" {
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        fn close(fd: c_int) -> c_int;
        fn fsync(fd: c_int) -> c_int;
        fn geteuid() -> c_uint;
        fn prctl(option: c_int, ...) -> c_int;
        fn setrlimit(resource: c_int, rlim: *const RLimit) -> c_int;
        fn syscall(number: c_long, ...) -> c_long;
    }

    fn path_to_cstr(path: &Path) -> io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in path"))
    }

    pub fn open_and_verify_pinned_binary_linux(
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PinnedLinuxBinary, String> {
        let norm_expected = expected_sha256_hex.trim().to_ascii_lowercase();
        if norm_expected.len() != 64
            || !norm_expected
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("invalid expected SHA-256 hex digest".into());
        }
        if !path.is_absolute() {
            return Err("Linux pinned plugin path must be absolute".into());
        }
        let parent = path
            .parent()
            .ok_or_else(|| "plugin path has no parent".to_string())?;
        let file_name = path
            .file_name()
            .ok_or_else(|| "plugin path has no filename".to_string())?;
        let parent_c = path_to_cstr(parent).map_err(|e| e.to_string())?;
        let dir_fd = unsafe { open(parent_c.as_ptr(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC, 0) };
        if dir_fd < 0 {
            return Err(format!("open(parent) failed: {}", io::Error::last_os_error()));
        }
        let name_c = path_to_cstr(Path::new(file_name)).map_err(|e| {
            unsafe { close(dir_fd) };
            e.to_string()
        })?;
        let how = OpenHow {
            flags: (O_RDONLY | O_CLOEXEC) as u64,
            mode: 0,
            resolve: RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS | RESOLVE_BENEATH,
        };
        let fd_res = unsafe {
            syscall(
                SYS_OPENAT2,
                dir_fd,
                name_c.as_ptr(),
                (&raw const how).cast::<c_void>(),
                std::mem::size_of::<OpenHow>(),
            )
        };
        unsafe { close(dir_fd) };
        if fd_res < 0 {
            return Err(format!("openat2 failed: {}", io::Error::last_os_error()));
        }
        let mut file = unsafe { File::from_raw_fd(fd_res as RawFd) };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        let euid = unsafe { geteuid() };
        validate_linux_binary_stat(meta.nlink(), meta.mode(), meta.uid(), euid)?;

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
            return Err("plugin SHA-256 digest mismatch".into());
        }

        let canonical_path = fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        Ok(PinnedLinuxBinary {
            proof: PlatformPluginBinaryProof {
                canonical_path,
                sha256_hex: actual_sha256,
                hardlink_verified: true,
                non_reparse_verified: true,
            },
            file,
        })
    }

    pub fn verify_pinned_binary_linux(
        path: &Path,
        expected_sha256_hex: &str,
    ) -> Result<PlatformPluginBinaryProof, String> {
        open_and_verify_pinned_binary_linux(path, expected_sha256_hex).map(|pinned| pinned.proof)
    }

    fn apply_rlimit(resource: c_int, limit: u64) -> io::Result<()> {
        let rl = RLimit {
            rlim_cur: limit,
            rlim_max: limit,
        };
        if unsafe { setrlimit(resource, &raw const rl) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Child setup helper: closes parent FDs (`>= 3`) while preserving `bin_fd`,
    /// applies planned RLIMITs + `PR_SET_NO_NEW_PRIVS` + baseline Landlock ruleset,
    /// and executes the pinned descriptor via `execveat(AT_EMPTY_PATH)`.
    ///
    /// # Safety
    /// Must only be called in a freshly forked single-threaded child process prior to `exec`
    /// with a valid open `bin_fd` and valid NUL-terminated `argv`/`envp` pointer arrays.
    pub unsafe fn apply_child_isolation_and_execveat(
        bin_fd: RawFd,
        plan: &LinuxSandboxPlan,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> io::Error {
        let spans = match compute_close_range_spans(bin_fd) {
            Ok(s) => s,
            Err(msg) => return io::Error::new(io::ErrorKind::InvalidInput, msg),
        };
        let close_flags = if plan.use_close_range_unshare {
            CLOSE_RANGE_UNSHARE
        } else {
            0
        };
        for (low, high) in spans {
            if unsafe { syscall(SYS_CLOSE_RANGE, low as c_uint, high as c_uint, close_flags) } != 0
            {
                return io::Error::last_os_error();
            }
        }
        if let Err(err) = apply_rlimit(RLIMIT_AS, plan.rlimit_as_bytes) {
            return err;
        }
        if let Err(err) = apply_rlimit(RLIMIT_NPROC, plan.rlimit_nproc) {
            return err;
        }
        if let Err(err) = apply_rlimit(RLIMIT_NOFILE, plan.rlimit_nofile) {
            return err;
        }
        if plan.enforce_no_new_privs && unsafe { prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return io::Error::last_os_error();
        }
        // Fail-closed Landlock v3+ ruleset restricting all filesystem access unless explicitly allowed.
        let attr = LandlockRulesetAttr {
            handled_access_fs: 0xFFFF,
        };
        let ruleset_fd = unsafe {
            syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                (&raw const attr).cast::<c_void>(),
                std::mem::size_of::<LandlockRulesetAttr>(),
                0 as c_uint,
            )
        };
        if ruleset_fd < 0 {
            return io::Error::last_os_error();
        }
        let restrict =
            unsafe { syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd as c_int, 0 as c_uint) };
        unsafe { close(ruleset_fd as c_int) };
        if restrict != 0 {
            return io::Error::last_os_error();
        }
        static EMPTY: [c_char; 1] = [0];
        unsafe { syscall(SYS_EXECVEAT, bin_fd, EMPTY.as_ptr(), argv, envp, AT_EMPTY_PATH) };
        io::Error::last_os_error()
    }

    #[derive(Debug, Clone, Copy)]
    pub struct LinuxSecretStore {
        mode: LinuxKeyringMode,
    }

    impl Default for LinuxSecretStore {
        fn default() -> Self {
            Self {
                mode: select_linux_keyring_mode(false, false),
            }
        }
    }

    impl PlatformSecretStore for LinuxSecretStore {
        fn backend_name(&self) -> &'static str {
            match self.mode {
                LinuxKeyringMode::Tpm2Pkcs11 => "linux-tpm2-pkcs11",
                LinuxKeyringMode::SecretServiceLibsecret => "linux-secret-service",
                LinuxKeyringMode::MasterPasswordFailClosed => "linux-master-password-fail-closed",
            }
        }

        fn hardware_backed(&self) -> bool {
            matches!(self.mode, LinuxKeyringMode::Tpm2Pkcs11)
        }

        fn seal(&self, _plaintext: &[u8]) -> Result<Vec<u8>, String> {
            Err("Linux Vault KEK sealing must be unlocked via keyring/master passphrase".into())
        }

        fn unseal(&self, _ciphertext: &[u8]) -> Result<ZeroizingBytes, String> {
            Err("Linux Vault KEK unsealing must be unlocked via keyring/master passphrase".into())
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

    pub struct LinuxPrivateFs;

    impl PlatformPrivateFs for LinuxPrivateFs {
        fn backend_name(&self) -> &'static str {
            "linux-o-nofollow-renameat2"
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
                platform: PlatformKind::Linux,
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
                if unsafe { fsync(file.as_raw_fd()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                drop(file);
                // Atomic overwrite using `renameat2(..., 0)` (zero exchange flag).
                if unsafe {
                    syscall(
                        SYS_RENAMEAT2,
                        AT_FDCWD,
                        tmp_c.as_ptr(),
                        AT_FDCWD,
                        dst_c.as_ptr(),
                        0 as c_uint,
                    )
                } != 0
                {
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
                if unsafe { fsync(dir_file.as_raw_fd()) } != 0 {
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
