//! Enforces Windows NTFS `PROTECTED_DACL`, `FILE_PERSISTENT_ACLS`, and
//! anti-reparse / anti-hardlink boundary invariants for server data and browser profiles.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub use windows::Win32::Security::{ACL, PSID};

/// Maximum directory recursion depth accepted by `harden_existing_tree`.
pub const MAX_HARDEN_TREE_DEPTH: usize = 64;

/// Well-known LocalSystem SID string (`NT AUTHORITY\SYSTEM`).
pub const SYSTEM_SID_STR: &str = "S-1-5-18";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AclPolicy {
    /// `false` (default): volumes without `FILE_PERSISTENT_ACLS` (e.g. exFAT/FAT32)
    /// fail closed immediately with `PermissionDenied`.
    /// `true`: explicitly permitted only for `--allow-insecure-filesystem-for-dev`.
    pub allow_insecure_dev_fs: bool,
    /// `true`: grant `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE` on directory ACEs.
    pub is_directory: bool,
}

impl Default for AclPolicy {
    fn default() -> Self {
        Self {
            allow_insecure_dev_fs: false,
            is_directory: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AclAuditReport {
    pub volume_persistent_acls: bool,
    pub dacl_protected: bool,
    pub owner_sid: String,
    pub allowed_sids: Vec<String>,
    pub unexpected_aces: usize,
    pub is_reparse_point: bool,
    pub hardlink_count: u32,
}

/// Holds open handles (without `FILE_SHARE_DELETE`) for a validated private directory
/// chain so no ancestor can be swapped for a junction or deleted while in use.
#[derive(Debug)]
pub struct HeldDirectory {
    path: PathBuf,
    owner_sid: String,
    policy: AclPolicy,
    _handles: Vec<File>,
}

impl HeldDirectory {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn owner_sid(&self) -> &str {
        &self.owner_sid
    }

    pub fn policy(&self) -> AclPolicy {
        self.policy
    }

    pub fn audit(&self) -> io::Result<AclAuditReport> {
        audit_path(&self.path)
    }

    /// Creates or opens an unlinked, non-reparse private file inside this directory
    /// and enforces a strict non-inheriting `PROTECTED_DACL`.
    #[cfg(windows)]
    pub fn open_private_file(&self, file_name: &str, create_always: bool) -> io::Result<File> {
        imp::open_private_file_in_dir(self, file_name, create_always)
    }
}

pub trait NtfsBoundary {
    /// Verifies `FILE_PERSISTENT_ACLS`, rejects ancestor reparse points, applies
    /// `PROTECTED_DACL` (CurrentUser + SYSTEM only), and read-back verifies kernel ACLs.
    fn prepare_private_directory(path: &Path, policy: AclPolicy) -> io::Result<HeldDirectory>;

    /// Recursively migrates/repairs an existing directory tree by rejecting reparse points
    /// and multiply-linked files first, then stripping inherited ACEs via `PROTECTED_DACL`.
    fn harden_existing_tree(root: &Path, policy: AclPolicy) -> io::Result<AclAuditReport>;

    /// Audits volume capability, reparse/hardlink state, `SE_DACL_PROTECTED`, and ACE principals.
    fn audit_path(path: &Path) -> io::Result<AclAuditReport>;
}

pub struct WindowsNtfsBoundary;

impl NtfsBoundary for WindowsNtfsBoundary {
    fn prepare_private_directory(path: &Path, policy: AclPolicy) -> io::Result<HeldDirectory> {
        prepare_private_directory(path, policy)
    }

    fn harden_existing_tree(root: &Path, policy: AclPolicy) -> io::Result<AclAuditReport> {
        harden_existing_tree(root, policy)
    }

    fn audit_path(path: &Path) -> io::Result<AclAuditReport> {
        audit_path(path)
    }
}

pub fn prepare_private_directory(path: &Path, policy: AclPolicy) -> io::Result<HeldDirectory> {
    #[cfg(windows)]
    {
        imp::prepare_private_directory(path, policy)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, policy);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "NTFS security boundary is only supported on Windows",
        ))
    }
}

pub fn harden_existing_tree(root: &Path, policy: AclPolicy) -> io::Result<AclAuditReport> {
    #[cfg(windows)]
    {
        imp::harden_existing_tree(root, policy)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, policy);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "NTFS security boundary is only supported on Windows",
        ))
    }
}

pub fn audit_path(path: &Path) -> io::Result<AclAuditReport> {
    #[cfg(windows)]
    {
        imp::audit_path(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "NTFS security boundary is only supported on Windows",
        ))
    }
}

/// Checks whether `volume_flags` satisfies `FILE_PERSISTENT_ACLS` under `policy`.
pub(crate) fn verify_volume_persistent_acls(volume_flags: u32, policy: AclPolicy) -> io::Result<bool> {
    const FILE_PERSISTENT_ACLS_FLAG: u32 = 0x0000_0008;
    let supported = (volume_flags & FILE_PERSISTENT_ACLS_FLAG) != 0;
    if !supported && !policy.allow_insecure_dev_fs {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private storage requires an NTFS volume with FILE_PERSISTENT_ACLS",
        ));
    }
    Ok(supported)
}

#[cfg(windows)]
pub use imp::{apply_protected_dacl_by_name, build_strict_dacl};

#[cfg(windows)]
mod imp {
    use super::{
        verify_volume_persistent_acls, AclAuditReport, AclPolicy, HeldDirectory,
        MAX_HARDEN_TREE_DEPTH, SYSTEM_SID_STR,
    };
    use std::{
        ffi::{c_void, OsStr},
        fs::{self, File},
        io, iter,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        },
        path::{Component, Path, PathBuf, Prefix},
        ptr, slice,
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Security::{ACL, PSID},
        Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
    };

    const INVALID_HANDLE_VALUE_RAW: *mut c_void = (-1isize) as *mut c_void;
    const ACL_REVISION_CONST: u32 = 2;
    const SECURITY_DESCRIPTOR_REVISION_CONST: u32 = 1;
    const SDDL_REVISION_1_CONST: u32 = 1;
    const WIN_LOCAL_SYSTEM_SID: i32 = 22;
    const TOKEN_USER_CLASS: i32 = 1;
    const TOKEN_QUERY_ACCESS: u32 = 0x0008;

    const OBJECT_INHERIT_ACE_FLAG: u32 = 0x1;
    const CONTAINER_INHERIT_ACE_FLAG: u32 = 0x2;
    const INHERITED_ACE_FLAG: u8 = 0x10;
    const ACCESS_ALLOWED_ACE_TYPE_CONST: u8 = 0;

    const OWNER_SECURITY_INFO: u32 = 0x0000_0001;
    const DACL_SECURITY_INFO: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFO: u32 = 0x8000_0000;
    const SE_DACL_PROTECTED_BIT: u16 = 0x1000;

    const FILE_READ_ATTRIBUTES_ACCESS: u32 = 0x0080;
    const READ_CONTROL_ACCESS: u32 = 0x0002_0000;
    const WRITE_DAC_ACCESS: u32 = 0x0004_0000;
    const GENERIC_READ_ACCESS: u32 = 0x8000_0000;
    const GENERIC_WRITE_ACCESS: u32 = 0x4000_0000;
    const FILE_ALL_ACCESS_MASK: u32 = 0x001F_01FF;

    const FILE_SHARE_READ_MODE: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE_MODE: u32 = 0x0000_0002;
    const CREATE_NEW_DISP: u32 = 1;
    const OPEN_EXISTING_DISP: u32 = 3;

    const FILE_ATTRIBUTE_DIRECTORY_FLAG: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_REPARSE_POINT_FLAG: u32 = 0x0000_0400;
    const FILE_FLAG_BACKUP_SEMANTICS_CONST: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT_CONST: u32 = 0x0020_0000;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        security_descriptor: *mut c_void,
        inherit_handle: i32,
    }

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }

    #[repr(C)]
    struct TokenUser {
        user: SidAndAttributes,
    }

    #[repr(C)]
    struct AceHeader {
        ace_type: u8,
        ace_flags: u8,
        ace_size: u16,
    }

    #[repr(C)]
    struct AccessAllowedAce {
        header: AceHeader,
        mask: u32,
        sid_start: u32,
    }

    #[repr(C)]
    struct SecurityDescriptor {
        revision: u8,
        sbz1: u8,
        control: u16,
        owner: *mut c_void,
        group: *mut c_void,
        sacl: *mut ACL,
        dacl: *mut ACL,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn LocalFree(hMem: *mut c_void) -> *mut c_void;
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const SecurityAttributes,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut c_void,
        ) -> *mut c_void;
        fn CreateDirectoryW(
            lpPathName: *const u16,
            lpSecurityAttributes: *const SecurityAttributes,
        ) -> i32;
        fn GetVolumeInformationByHandleW(
            hFile: *mut c_void,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(
            ProcessHandle: *mut c_void,
            DesiredAccess: u32,
            TokenHandle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            TokenHandle: *mut c_void,
            TokenInformationClass: i32,
            TokenInformation: *mut c_void,
            TokenInformationLength: u32,
            ReturnLength: *mut u32,
        ) -> i32;
        fn IsValidSid(pSid: *mut c_void) -> i32;
        fn GetLengthSid(pSid: *mut c_void) -> u32;
        fn EqualSid(pSid1: *mut c_void, pSid2: *mut c_void) -> i32;
        fn CreateWellKnownSid(
            WellKnownSidType: i32,
            DomainSid: *mut c_void,
            pSid: *mut c_void,
            cbSid: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(Sid: *mut c_void, StringSid: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            StringSecurityDescriptor: *const u16,
            StringSDRevision: u32,
            SecurityDescriptor: *mut *mut c_void,
            SecurityDescriptorSize: *mut u32,
        ) -> i32;
        fn InitializeAcl(pAcl: *mut ACL, nAclLength: u32, dwAclRevision: u32) -> i32;
        fn AddAccessAllowedAceEx(
            pAcl: *mut ACL,
            dwAceRevision: u32,
            AceFlags: u32,
            AccessMask: u32,
            pSid: *mut c_void,
        ) -> i32;
        fn GetAce(pAcl: *const ACL, dwAceIndex: u32, pAce: *mut *mut c_void) -> i32;
        fn InitializeSecurityDescriptor(
            pSecurityDescriptor: *mut SecurityDescriptor,
            dwRevision: u32,
        ) -> i32;
        fn SetSecurityDescriptorDacl(
            pSecurityDescriptor: *mut SecurityDescriptor,
            bDaclPresent: i32,
            pDacl: *const ACL,
            bDaclDefaulted: i32,
        ) -> i32;
        fn SetSecurityDescriptorControl(
            pSecurityDescriptor: *mut SecurityDescriptor,
            ControlBitsOfInterest: u16,
            ControlBitsToSet: u16,
        ) -> i32;
        fn GetSecurityDescriptorControl(
            pSecurityDescriptor: *mut c_void,
            pControl: *mut u16,
            lpdwRevision: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorOwner(
            pSecurityDescriptor: *mut c_void,
            pOwner: *mut *mut c_void,
            lpbOwnerDefaulted: *mut i32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            pSecurityDescriptor: *mut c_void,
            lpbDaclPresent: *mut i32,
            pDacl: *mut *mut ACL,
            lpbDaclDefaulted: *mut i32,
        ) -> i32;
        fn GetKernelObjectSecurity(
            Handle: *mut c_void,
            RequestedInformation: u32,
            pSecurityDescriptor: *mut c_void,
            nLength: u32,
            lpnLengthNeeded: *mut u32,
        ) -> i32;
        fn SetKernelObjectSecurity(
            Handle: *mut c_void,
            SecurityInformation: u32,
            SecurityDescriptor: *mut c_void,
        ) -> i32;
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn denied(msg: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, msg)
    }

    fn wide_raw(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(iter::once(0)).collect()
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        // Normalize `/` -> `\` before `\\?\` verbatim promotion so Win32 never treats `/` literally.
        let mut units: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .map(|unit| if unit == b'/' as u16 { b'\\' as u16 } else { unit })
            .collect();
        let starts_verbatim = units.len() >= 4
            && units[0] == b'\\' as u16
            && units[1] == b'\\' as u16
            && (units[2] == b'?' as u16 || units[2] == b'.' as u16)
            && units[3] == b'\\' as u16;
        if !starts_verbatim && units.len() >= 240 && units.get(1) == Some(&(b':' as u16)) {
            let mut prefixed = Vec::with_capacity(units.len() + 5);
            prefixed.extend_from_slice(&[
                b'\\' as u16,
                b'\\' as u16,
                b'?' as u16,
                b'\\' as u16,
            ]);
            prefixed.extend_from_slice(&units);
            prefixed.push(0);
            return prefixed;
        }
        units.push(0);
        units
    }

    struct LocalAllocGuard(*mut c_void);

    impl Drop for LocalAllocGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = LocalFree(self.0);
                }
            }
        }
    }

    struct SddlDescriptor {
        memory: LocalAllocGuard,
    }

    impl SddlDescriptor {
        fn new(user_sid: &str, directory: bool) -> io::Result<Self> {
            let flags = if directory { "OICI" } else { "" };
            let mut sddl = format!("O:{user_sid}D:P(A;{flags};FA;;;{user_sid})");
            if user_sid != SYSTEM_SID_STR {
                sddl.push_str(&format!("(A;{flags};FA;;;SY)"));
            }
            let wide_sddl = wide_raw(OsStr::new(&sddl));
            let mut raw = ptr::null_mut();
            check(unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide_sddl.as_ptr(),
                    SDDL_REVISION_1_CONST,
                    &mut raw,
                    ptr::null_mut(),
                )
            })?;
            Ok(Self {
                memory: LocalAllocGuard(raw),
            })
        }

        fn attributes(&self) -> SecurityAttributes {
            SecurityAttributes {
                length: size_of::<SecurityAttributes>() as u32,
                security_descriptor: self.memory.0,
                inherit_handle: 0,
            }
        }
    }

    struct CurrentProcessIdentity {
        token_buf: Vec<usize>,
        system_sid_buf: Vec<u8>,
        user_sid_string: String,
    }

    impl CurrentProcessIdentity {
        fn query() -> io::Result<Self> {
            let mut token = ptr::null_mut();
            check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY_ACCESS, &mut token) })?;
            let token_file = unsafe { File::from_raw_handle(token) };
            let mut needed = 0u32;
            unsafe {
                let _ = GetTokenInformation(
                    token_file.as_raw_handle(),
                    TOKEN_USER_CLASS,
                    ptr::null_mut(),
                    0,
                    &mut needed,
                );
            }
            if !(size_of::<TokenUser>() as u32..=65_536).contains(&needed) {
                return Err(denied("unable to query current process token user"));
            }
            let mut token_buf = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
            check(unsafe {
                GetTokenInformation(
                    token_file.as_raw_handle(),
                    TOKEN_USER_CLASS,
                    token_buf.as_mut_ptr().cast(),
                    needed,
                    &mut needed,
                )
            })?;
            let user_sid_raw = unsafe { (*token_buf.as_ptr().cast::<TokenUser>()).user.sid };
            let user_sid_string = sid_to_string(user_sid_raw)?;

            let mut sys_size = 68u32;
            let mut system_sid_buf = vec![0u8; sys_size as usize];
            check(unsafe {
                CreateWellKnownSid(
                    WIN_LOCAL_SYSTEM_SID,
                    ptr::null_mut(),
                    system_sid_buf.as_mut_ptr().cast(),
                    &mut sys_size,
                )
            })?;
            system_sid_buf.truncate(sys_size as usize);

            Ok(Self {
                token_buf,
                system_sid_buf,
                user_sid_string,
            })
        }

        fn user_psid(&self) -> PSID {
            let raw = unsafe { (*self.token_buf.as_ptr().cast::<TokenUser>()).user.sid };
            PSID(raw)
        }

        fn system_psid(&mut self) -> PSID {
            PSID(self.system_sid_buf.as_mut_ptr().cast())
        }
    }

    fn sid_to_string(sid: *mut c_void) -> io::Result<String> {
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return Err(denied("invalid SID encountered"));
        }
        let mut chars: *mut u16 = ptr::null_mut();
        check(unsafe { ConvertSidToStringSidW(sid, &mut chars) })?;
        let _guard = LocalAllocGuard(chars.cast());
        let mut len = 0usize;
        unsafe {
            while *chars.add(len) != 0 {
                len += 1;
            }
            String::from_utf16(slice::from_raw_parts(chars, len))
                .map_err(|_| denied("non-UTF16 SID string"))
        }
    }

    /// Builds an explicit `ACL` buffer granting `FILE_ALL_ACCESS` ONLY to `current_user_sid`
    /// and `system_sid` (`S-1-5-18`), with zero ACEs for `Everyone`, `BUILTIN\Users`, or
    /// `Authenticated Users`.
    ///
    /// # Safety
    /// `current_user_sid` and `system_sid` must point to valid Windows SID structures.
    pub unsafe fn build_strict_dacl(
        current_user_sid: PSID,
        system_sid: PSID,
        is_directory: bool,
    ) -> io::Result<Vec<u8>> {
        let user_ptr = current_user_sid.0;
        let sys_ptr = system_sid.0;
        if user_ptr.is_null()
            || sys_ptr.is_null()
            || unsafe { IsValidSid(user_ptr) } == 0
            || unsafe { IsValidSid(sys_ptr) } == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SID passed to build_strict_dacl",
            ));
        }

        let inherit_flags = if is_directory {
            OBJECT_INHERIT_ACE_FLAG | CONTAINER_INHERIT_ACE_FLAG
        } else {
            0
        };
        let user_len = unsafe { GetLengthSid(user_ptr) } as usize;
        let sys_len = unsafe { GetLengthSid(sys_ptr) } as usize;
        let is_system = unsafe { EqualSid(user_ptr, sys_ptr) } != 0;

        let ace_overhead = size_of::<AccessAllowedAce>() - size_of::<u32>();
        let mut acl_size = size_of::<ACL>() + ace_overhead + user_len;
        if !is_system {
            acl_size += ace_overhead + sys_len;
        }
        acl_size = (acl_size + 3) & !3;

        let mut acl_buf = vec![0u8; acl_size];
        let acl_ptr = acl_buf.as_mut_ptr().cast::<ACL>();
        check(unsafe { InitializeAcl(acl_ptr, acl_size as u32, ACL_REVISION_CONST) })?;

        check(unsafe {
            AddAccessAllowedAceEx(
                acl_ptr,
                ACL_REVISION_CONST,
                inherit_flags,
                FILE_ALL_ACCESS_MASK,
                user_ptr,
            )
        })?;

        if !is_system {
            check(unsafe {
                AddAccessAllowedAceEx(
                    acl_ptr,
                    ACL_REVISION_CONST,
                    inherit_flags,
                    FILE_ALL_ACCESS_MASK,
                    sys_ptr,
                )
            })?;
        }

        Ok(acl_buf)
    }

    fn open_no_reparse(
        path: &Path,
        access: u32,
        creation: u32,
        attrs: Option<&SecurityAttributes>,
        share: u32,
    ) -> io::Result<File> {
        let wide = wide_path(path);
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                share,
                attrs.map_or(ptr::null(), ptr::from_ref),
                creation,
                FILE_FLAG_BACKUP_SEMANTICS_CONST | FILE_FLAG_OPEN_REPARSE_POINT_CONST,
                ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE_RAW {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_handle(raw) })
        }
    }

    fn inspect_handle_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| io::Error::last_os_error())?;
        Ok(info)
    }

    fn validate_handle_kind(file: &File, expect_dir: Option<bool>) -> io::Result<bool> {
        let info = inspect_handle_info(file)?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT_FLAG) != 0 {
            return Err(denied("reparse points and junctions are forbidden"));
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY_FLAG) != 0;
        if let Some(expected) = expect_dir {
            if is_dir != expected {
                return Err(denied("unexpected filesystem object kind"));
            }
        }
        if !is_dir && info.nNumberOfLinks != 1 {
            return Err(denied("multiply-linked files (hardlinks) are forbidden"));
        }
        Ok(is_dir)
    }

    fn query_volume_flags(file: &File) -> io::Result<u32> {
        let mut flags = 0u32;
        check(unsafe {
            GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
                ptr::null_mut(),
                0,
            )
        })?;
        Ok(flags)
    }

    fn read_kernel_security(file: &File, requested: u32) -> io::Result<Vec<usize>> {
        let mut needed = 0u32;
        unsafe {
            let _ = GetKernelObjectSecurity(
                file.as_raw_handle(),
                requested,
                ptr::null_mut(),
                0,
                &mut needed,
            );
        }
        if needed == 0 || needed > 1024 * 1024 {
            return Err(denied("unable to read kernel object security descriptor"));
        }
        let mut words = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        check(unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                requested,
                words.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        })?;
        Ok(words)
    }

    fn extract_sorted_aces(dacl: *const ACL) -> io::Result<Vec<Vec<u8>>> {
        if dacl.is_null() {
            return Err(denied("missing DACL in security descriptor"));
        }
        let count = unsafe { (*dacl).AceCount };
        let mut aces = Vec::with_capacity(usize::from(count));
        for idx in 0..count {
            let mut ace_ptr: *mut c_void = ptr::null_mut();
            check(unsafe { GetAce(dacl, u32::from(idx), &mut ace_ptr) })?;
            if ace_ptr.is_null() {
                return Err(denied("null ACE pointer in DACL"));
            }
            let len = usize::from(unsafe { (*ace_ptr.cast::<AceHeader>()).ace_size });
            if len < size_of::<AceHeader>() {
                return Err(denied("malformed ACE header length"));
            }
            let bytes = unsafe { slice::from_raw_parts(ace_ptr.cast::<u8>(), len) }.to_vec();
            aces.push(bytes);
        }
        aces.sort();
        Ok(aces)
    }

    fn verify_owner_trusted(file: &File, current_user_sid: &str) -> io::Result<String> {
        let mut sd_words = read_kernel_security(file, OWNER_SECURITY_INFO)?;
        let mut owner_sid: *mut c_void = ptr::null_mut();
        let mut defaulted = 0i32;
        check(unsafe {
            GetSecurityDescriptorOwner(
                sd_words.as_mut_ptr().cast(),
                &mut owner_sid,
                &mut defaulted,
            )
        })?;
        let owner = sid_to_string(owner_sid)?;
        if owner != current_user_sid && owner != SYSTEM_SID_STR {
            return Err(denied("object is owned by an untrusted principal"));
        }
        Ok(owner)
    }

    fn verify_readback_dacl(file: &File, expected_dacl: *const ACL) -> io::Result<()> {
        let mut sd_words = read_kernel_security(file, OWNER_SECURITY_INFO | DACL_SECURITY_INFO)?;
        let sd_ptr = sd_words.as_mut_ptr().cast::<c_void>();
        let mut control = 0u16;
        let mut revision = 0u32;
        check(unsafe { GetSecurityDescriptorControl(sd_ptr, &mut control, &mut revision) })?;
        if (control & SE_DACL_PROTECTED_BIT) == 0 {
            return Err(denied("read-back verification failed: SE_DACL_PROTECTED not set"));
        }

        let mut present = 0i32;
        let mut defaulted = 0i32;
        let mut actual_dacl: *mut ACL = ptr::null_mut();
        check(unsafe {
            GetSecurityDescriptorDacl(sd_ptr, &mut present, &mut actual_dacl, &mut defaulted)
        })?;
        if present == 0 || actual_dacl.is_null() {
            return Err(denied("read-back verification failed: DACL missing"));
        }

        let actual_aces = extract_sorted_aces(actual_dacl)?;
        let expected_aces = extract_sorted_aces(expected_dacl)?;
        if actual_aces != expected_aces {
            return Err(denied(
                "read-back verification failed: kernel ACEs do not match strict DACL",
            ));
        }
        Ok(())
    }

    fn apply_dacl_to_handle(
        file: &File,
        current_user_sid: &str,
        dacl: *const ACL,
    ) -> io::Result<()> {
        verify_owner_trusted(file, current_user_sid)?;
        let mut sd = SecurityDescriptor {
            revision: SECURITY_DESCRIPTOR_REVISION_CONST as u8,
            sbz1: 0,
            control: 0,
            owner: ptr::null_mut(),
            group: ptr::null_mut(),
            sacl: ptr::null_mut(),
            dacl: ptr::null_mut(),
        };
        check(unsafe {
            InitializeSecurityDescriptor(&mut sd, SECURITY_DESCRIPTOR_REVISION_CONST)
        })?;
        check(unsafe { SetSecurityDescriptorDacl(&mut sd, 1, dacl, 0) })?;
        check(unsafe {
            SetSecurityDescriptorControl(&mut sd, SE_DACL_PROTECTED_BIT, SE_DACL_PROTECTED_BIT)
        })?;
        check(unsafe {
            SetKernelObjectSecurity(
                file.as_raw_handle(),
                DACL_SECURITY_INFO | PROTECTED_DACL_SECURITY_INFO,
                (&mut sd as *mut SecurityDescriptor).cast(),
            )
        })?;
        verify_readback_dacl(file, dacl)
    }

    /// Applies `dacl` with `PROTECTED_DACL_SECURITY_INFORMATION` on a pinned kernel handle
    /// (`FILE_FLAG_OPEN_REPARSE_POINT`, no delete sharing) after pre-validating reparse points,
    /// hardlinks, trusted ownership, and `FILE_PERSISTENT_ACLS`, followed by `GetKernelObjectSecurity`
    /// read-back verification (eliminating path re-resolution TOCTOU).
    ///
    /// # Safety
    /// `dacl` must point to a valid `ACL` structure compatible with the target object type.
    pub unsafe fn apply_protected_dacl_by_name(path: &Path, dacl: *mut ACL) -> io::Result<()> {
        if dacl.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "null DACL pointer passed to apply_protected_dacl_by_name",
            ));
        }
        let abs = validate_explicit_local_path(path)?;
        let _ancestor_guards = pin_strict_ancestors(&abs)?;
        check_component_name(&abs)?;
        let identity = CurrentProcessIdentity::query()?;
        let file = open_no_reparse(
            &abs,
            FILE_READ_ATTRIBUTES_ACCESS | READ_CONTROL_ACCESS | WRITE_DAC_ACCESS,
            OPEN_EXISTING_DISP,
            None,
            FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
        )?;
        let is_dir = validate_handle_kind(&file, None)?;
        let policy = AclPolicy {
            allow_insecure_dev_fs: false,
            is_directory: is_dir,
        };
        let vol_flags = query_volume_flags(&file)?;
        if !verify_volume_persistent_acls(vol_flags, policy)? {
            return Ok(());
        }
        apply_dacl_to_handle(&file, &identity.user_sid_string, dacl)
    }

    fn validate_explicit_local_path(path: &Path) -> io::Result<PathBuf> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(denied("path must be absolute without `.` or `..` segments"));
        }
        if !matches!(
            path.components().next(),
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) || path.file_name().is_none()
        {
            return Err(denied("target must be a named entry on a local disk volume"));
        }
        Ok(path.to_path_buf())
    }

    fn pin_strict_ancestors(abs: &Path) -> io::Result<Vec<File>> {
        let mut ancestors: Vec<&Path> = abs.parent().into_iter().flat_map(Path::ancestors).collect();
        ancestors.reverse();
        let mut handles = Vec::with_capacity(ancestors.len());
        for ancestor in ancestors {
            check_component_name(ancestor)?;
            let handle = open_no_reparse(
                ancestor,
                FILE_READ_ATTRIBUTES_ACCESS,
                OPEN_EXISTING_DISP,
                None,
                FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
            )?;
            validate_handle_kind(&handle, Some(true))?;
            handles.push(handle);
        }
        Ok(handles)
    }

    fn validate_clean_path(path: &Path) -> io::Result<PathBuf> {
        validate_explicit_local_path(path)
    }

    fn check_component_name(component: &Path) -> io::Result<()> {
        if let Some(name) = component.file_name() {
            let units: Vec<u16> = name.encode_wide().collect();
            if units.contains(&(b':' as u16))
                || units.contains(&0)
                || matches!(units.last(), Some(32 | 46))
            {
                return Err(denied("invalid NTFS path component or alternate data stream"));
            }
        }
        Ok(())
    }

    pub(super) fn prepare_private_directory(
        path: &Path,
        policy: AclPolicy,
    ) -> io::Result<HeldDirectory> {
        if !policy.is_directory {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "prepare_private_directory requires AclPolicy { is_directory: true, .. }",
            ));
        }
        let abs = validate_clean_path(path)?;
        let mut identity = CurrentProcessIdentity::query()?;
        let user_psid = identity.user_psid();
        let sys_psid = identity.system_psid();
        let dir_dacl_buf = unsafe { build_strict_dacl(user_psid, sys_psid, policy.is_directory)? };
        let dir_dacl_ptr = dir_dacl_buf.as_ptr().cast::<ACL>();
        let sddl = SddlDescriptor::new(&identity.user_sid_string, policy.is_directory)?;

        let mut ancestors: Vec<&Path> = abs.ancestors().collect();
        ancestors.reverse();
        let mut handles = Vec::with_capacity(ancestors.len());
        let mut persistent_acls = false;

        for component in ancestors {
            check_component_name(component)?;
            let is_target = component == abs.as_path();
            let access = FILE_READ_ATTRIBUTES_ACCESS
                | if is_target {
                    READ_CONTROL_ACCESS | WRITE_DAC_ACCESS
                } else {
                    0
                };
            let open = || {
                open_no_reparse(
                    component,
                    access,
                    OPEN_EXISTING_DISP,
                    None,
                    FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
                )
            };
            let handle = match open() {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    let wide = wide_path(component);
                    let attrs = sddl.attributes();
                    let created = unsafe { CreateDirectoryW(wide.as_ptr(), &attrs) };
                    if created == 0 {
                        let create_err = io::Error::last_os_error();
                        if create_err.kind() != io::ErrorKind::AlreadyExists {
                            return Err(create_err);
                        }
                    }
                    open()?
                }
                other => other?,
            };
            validate_handle_kind(&handle, Some(true))?;
            if handles.is_empty() {
                let vol_flags = query_volume_flags(&handle)?;
                persistent_acls = verify_volume_persistent_acls(vol_flags, policy)?;
            }
            if is_target && persistent_acls {
                apply_dacl_to_handle(&handle, &identity.user_sid_string, dir_dacl_ptr)?;
            }
            handles.push(handle);
        }

        Ok(HeldDirectory {
            path: abs,
            owner_sid: identity.user_sid_string,
            policy,
            _handles: handles,
        })
    }

    pub(super) fn open_private_file_in_dir(
        held: &HeldDirectory,
        file_name: &str,
        create_always: bool,
    ) -> io::Result<File> {
        if file_name.is_empty()
            || file_name.contains(['/', '\\', ':', '\0'])
            || file_name.ends_with([' ', '.'])
            || matches!(file_name, "." | "..")
        {
            return Err(denied("invalid private file name"));
        }
        let target = held.path.join(file_name);
        let file_policy = AclPolicy {
            allow_insecure_dev_fs: held.policy.allow_insecure_dev_fs,
            is_directory: false,
        };
        let mut identity = CurrentProcessIdentity::query()?;
        let user_psid = identity.user_psid();
        let sys_psid = identity.system_psid();
        let file_dacl_buf =
            unsafe { build_strict_dacl(user_psid, sys_psid, file_policy.is_directory)? };
        let file_dacl_ptr = file_dacl_buf.as_ptr().cast::<ACL>();
        let sddl = SddlDescriptor::new(&held.owner_sid, file_policy.is_directory)?;
        let attrs = sddl.attributes();
        let desired_access =
            GENERIC_READ_ACCESS | GENERIC_WRITE_ACCESS | READ_CONTROL_ACCESS | WRITE_DAC_ACCESS;

        // Never use `CREATE_ALWAYS` before verifying link count & ownership, otherwise a
        // pre-planted hardlink target would be truncated to 0 bytes before rejection!
        let (file, truncate_existing) = if create_always {
            match open_no_reparse(&target, desired_access, OPEN_EXISTING_DISP, None, 0) {
                Ok(existing) => (existing, true),
                Err(err) if err.kind() == io::ErrorKind::NotFound => (
                    open_no_reparse(&target, desired_access, CREATE_NEW_DISP, Some(&attrs), 0)?,
                    false,
                ),
                Err(err) => return Err(err),
            }
        } else {
            (
                open_no_reparse(&target, desired_access, CREATE_NEW_DISP, Some(&attrs), 0)?,
                false,
            )
        };

        validate_handle_kind(&file, Some(false))?;
        let vol_flags = query_volume_flags(&file)?;
        if verify_volume_persistent_acls(vol_flags, file_policy)? {
            apply_dacl_to_handle(&file, &held.owner_sid, file_dacl_ptr)?;
        }
        if truncate_existing {
            file.set_len(0)?;
        }
        Ok(file)
    }

    pub(super) fn harden_existing_tree(root: &Path, policy: AclPolicy) -> io::Result<AclAuditReport> {
        let abs = validate_clean_path(root)?;
        let mut identity = CurrentProcessIdentity::query()?;
        let user_psid = identity.user_psid();
        let sys_psid = identity.system_psid();
        let dir_dacl = unsafe { build_strict_dacl(user_psid, sys_psid, true)? };
        let file_dacl = unsafe { build_strict_dacl(user_psid, sys_psid, false)? };

        // Hold every ancestor handle open (without FILE_SHARE_DELETE) across the entire
        // tree migration so no parent directory can be swapped for a junction mid-walk.
        let mut ancestors: Vec<&Path> = abs.ancestors().collect();
        ancestors.reverse();
        let mut ancestor_handles = Vec::with_capacity(ancestors.len());
        let mut persistent_acls = false;
        for (idx, ancestor) in ancestors.into_iter().enumerate() {
            check_component_name(ancestor)?;
            let handle = open_no_reparse(
                ancestor,
                FILE_READ_ATTRIBUTES_ACCESS,
                OPEN_EXISTING_DISP,
                None,
                FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
            )?;
            validate_handle_kind(&handle, Some(true))?;
            if idx == 0 {
                let vol_flags = query_volume_flags(&handle)?;
                persistent_acls = verify_volume_persistent_acls(vol_flags, policy)?;
            }
            ancestor_handles.push(handle);
        }

        if !persistent_acls {
            let report = audit_path(&abs)?;
            drop(ancestor_handles);
            return Ok(report);
        }

        harden_node_recursive(
            &abs,
            0,
            &identity.user_sid_string,
            dir_dacl.as_ptr().cast::<ACL>(),
            file_dacl.as_ptr().cast::<ACL>(),
        )?;
        let report = audit_path(&abs)?;
        drop(ancestor_handles);
        Ok(report)
    }

    fn harden_node_recursive(
        current: &Path,
        depth: usize,
        current_user_sid: &str,
        dir_dacl: *const ACL,
        file_dacl: *const ACL,
    ) -> io::Result<()> {
        if depth > MAX_HARDEN_TREE_DEPTH {
            return Err(denied("directory tree exceeds maximum security traversal depth"));
        }
        check_component_name(current)?;
        // Keep `handle` alive (without FILE_SHARE_DELETE) and apply DACL via
        // `SetKernelObjectSecurity` directly on the validated handle — zero path TOCTOU!
        let handle = open_no_reparse(
            current,
            FILE_READ_ATTRIBUTES_ACCESS | READ_CONTROL_ACCESS | WRITE_DAC_ACCESS,
            OPEN_EXISTING_DISP,
            None,
            FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
        )?;
        let is_dir = validate_handle_kind(&handle, None)?;

        if is_dir {
            apply_dacl_to_handle(&handle, current_user_sid, dir_dacl)?;
            for entry in fs::read_dir(current)? {
                let entry = entry?;
                let child_path = entry.path();
                harden_node_recursive(
                    &child_path,
                    depth + 1,
                    current_user_sid,
                    dir_dacl,
                    file_dacl,
                )?;
            }
            drop(handle);
        } else {
            apply_dacl_to_handle(&handle, current_user_sid, file_dacl)?;
            drop(handle);
        }
        Ok(())
    }

    pub(super) fn audit_path(path: &Path) -> io::Result<AclAuditReport> {
        let abs = validate_explicit_local_path(path)?;
        let _ancestor_guards = pin_strict_ancestors(&abs)?;
        check_component_name(&abs)?;
        let identity = CurrentProcessIdentity::query()?;
        let file = open_no_reparse(
            &abs,
            FILE_READ_ATTRIBUTES_ACCESS | READ_CONTROL_ACCESS,
            OPEN_EXISTING_DISP,
            None,
            FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
        )?;
        let info = inspect_handle_info(&file)?;
        let is_reparse_point = (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT_FLAG) != 0;
        let hardlink_count = info.nNumberOfLinks;
        let vol_flags = query_volume_flags(&file)?;
        let volume_persistent_acls = (vol_flags & 0x0000_0008) != 0;

        if !volume_persistent_acls {
            return Ok(AclAuditReport {
                volume_persistent_acls: false,
                dacl_protected: false,
                owner_sid: String::new(),
                allowed_sids: Vec::new(),
                unexpected_aces: 0,
                is_reparse_point,
                hardlink_count,
            });
        }

        let mut sd_words = read_kernel_security(&file, OWNER_SECURITY_INFO | DACL_SECURITY_INFO)?;
        let sd_ptr = sd_words.as_mut_ptr().cast::<c_void>();

        let mut owner_raw: *mut c_void = ptr::null_mut();
        let mut owner_defaulted = 0i32;
        check(unsafe {
            GetSecurityDescriptorOwner(sd_ptr, &mut owner_raw, &mut owner_defaulted)
        })?;
        let owner_sid = sid_to_string(owner_raw)?;

        let mut control = 0u16;
        let mut revision = 0u32;
        check(unsafe { GetSecurityDescriptorControl(sd_ptr, &mut control, &mut revision) })?;
        let dacl_protected = (control & SE_DACL_PROTECTED_BIT) != 0;

        let mut present = 0i32;
        let mut defaulted = 0i32;
        let mut dacl: *mut ACL = ptr::null_mut();
        check(unsafe { GetSecurityDescriptorDacl(sd_ptr, &mut present, &mut dacl, &mut defaulted) })?;

        let mut allowed_sids = Vec::new();
        let mut unexpected_aces = 0usize;
        if present == 0 || dacl.is_null() {
            unexpected_aces = 1;
        } else {
            let ace_count = unsafe { (*dacl).AceCount };
            for idx in 0..ace_count {
                let mut ace_ptr: *mut c_void = ptr::null_mut();
                check(unsafe { GetAce(dacl, u32::from(idx), &mut ace_ptr) })?;
                if ace_ptr.is_null() {
                    unexpected_aces += 1;
                    continue;
                }
                let header = unsafe { &*ace_ptr.cast::<AceHeader>() };
                if header.ace_type != ACCESS_ALLOWED_ACE_TYPE_CONST
                    || usize::from(header.ace_size) < size_of::<AccessAllowedAce>()
                {
                    unexpected_aces += 1;
                    continue;
                }
                let allowed_ace = unsafe { &*ace_ptr.cast::<AccessAllowedAce>() };
                let sid_ptr = (&allowed_ace.sid_start as *const u32)
                    .cast_mut()
                    .cast::<c_void>();
                let sid_str = sid_to_string(sid_ptr)?;
                let is_trusted_principal =
                    sid_str == identity.user_sid_string || sid_str == SYSTEM_SID_STR;
                let is_inherited = (header.ace_flags & INHERITED_ACE_FLAG) != 0;
                if is_trusted_principal && !is_inherited && allowed_ace.mask == FILE_ALL_ACCESS_MASK
                {
                    if !allowed_sids.contains(&sid_str) {
                        allowed_sids.push(sid_str);
                    }
                } else {
                    unexpected_aces += 1;
                }
            }
        }

        Ok(AclAuditReport {
            volume_persistent_acls,
            dacl_protected,
            owner_sid,
            allowed_sids,
            unexpected_aces,
            is_reparse_point,
            hardlink_count,
        })
    }

    #[cfg(test)]
    pub(super) fn set_fixture_owner_to_current_user(path: &Path) -> io::Result<()> {
        const WRITE_OWNER_ACCESS: u32 = 0x0008_0000;
        let identity = CurrentProcessIdentity::query()?;
        let sd = SddlDescriptor::new(&identity.user_sid_string, false)?;
        let handle = open_no_reparse(
            path,
            FILE_READ_ATTRIBUTES_ACCESS | WRITE_OWNER_ACCESS,
            OPEN_EXISTING_DISP,
            None,
            FILE_SHARE_READ_MODE | FILE_SHARE_WRITE_MODE,
        )?;
        check(unsafe {
            SetKernelObjectSecurity(handle.as_raw_handle(), OWNER_SECURITY_INFO, sd.memory.0)
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::fs;
    use std::io::Write;
    use std::process::Command;

    #[test]
    fn ntfs_prepare_private_directory_sets_protected_dacl_with_zero_unexpected_aces() {
        let root = TestDir::new();
        let target = root.path().join("나루 보안 프로필 공백 테스트").join("naru");
        let held = WindowsNtfsBoundary::prepare_private_directory(&target, AclPolicy::default())
            .expect("prepare private directory on NTFS");

        let report = held.audit().expect("audit protected directory");
        assert!(report.volume_persistent_acls);
        assert!(report.dacl_protected);
        assert!(!report.is_reparse_point);
        assert_eq!(report.unexpected_aces, 0);
        assert!(report.allowed_sids.contains(&held.owner_sid().to_owned()));
        assert!(report.allowed_sids.contains(&SYSTEM_SID_STR.to_owned()));
        assert!(!report.allowed_sids.contains(&"S-1-1-0".to_owned()));
        assert!(!report.allowed_sids.contains(&"S-1-5-32-545".to_owned()));
        assert!(!report.allowed_sids.contains(&"S-1-5-11".to_owned()));

        let mut file = held
            .open_private_file("vault.dpapi", false)
            .expect("create private file inside held directory");
        file.write_all(b"sealed-payload").expect("write payload");
        drop(file);

        let file_report =
            WindowsNtfsBoundary::audit_path(&target.join("vault.dpapi")).expect("audit file");
        assert!(file_report.dacl_protected);
        assert_eq!(file_report.unexpected_aces, 0);
        assert_eq!(file_report.hardlink_count, 1);
    }

    #[test]
    fn harden_existing_tree_strips_inherited_aces_and_preserves_contents() {
        let root = TestDir::new();
        let legacy = root.path().join("legacy-profile");
        let nested = legacy.join("claude");
        fs::create_dir_all(&nested).unwrap();
        let cred_file = nested.join("credentials.dpapi");
        fs::write(&cred_file, b"legacy-ciphertext-bytes").unwrap();
        for p in [&legacy, &nested, &cred_file] {
            imp::set_fixture_owner_to_current_user(p).unwrap();
        }

        // Standard fs::create_dir_all inherits parent ACEs (`dacl_protected == false`).
        let before = WindowsNtfsBoundary::audit_path(&legacy).unwrap();
        assert!(!before.dacl_protected || before.unexpected_aces > 0);

        let after = WindowsNtfsBoundary::harden_existing_tree(&legacy, AclPolicy::default())
            .expect("harden legacy tree");
        assert!(after.dacl_protected);
        assert_eq!(after.unexpected_aces, 0);

        let child_report = WindowsNtfsBoundary::audit_path(&cred_file).unwrap();
        assert!(child_report.dacl_protected);
        assert_eq!(child_report.unexpected_aces, 0);
        assert_eq!(fs::read(&cred_file).unwrap(), b"legacy-ciphertext-bytes");
    }

    #[test]
    fn volume_without_persistent_acls_fails_closed_unless_dev_flag_enabled() {
        let strict = AclPolicy {
            allow_insecure_dev_fs: false,
            is_directory: true,
        };
        let err = verify_volume_persistent_acls(0, strict).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let dev_override = AclPolicy {
            allow_insecure_dev_fs: true,
            is_directory: true,
        };
        assert!(!verify_volume_persistent_acls(0, dev_override).unwrap());
        assert!(verify_volume_persistent_acls(0x0000_0008, strict).unwrap());
    }

    #[test]
    fn rejects_hardlinks_and_directory_junction_reparse_points() {
        let root = TestDir::new();
        let data_dir = root.path().join("data");
        let outside = root.path().join("outside");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        imp::set_fixture_owner_to_current_user(&data_dir).unwrap();

        // 1. Multiply-linked file (`nNumberOfLinks == 2`) must be rejected.
        let original = data_dir.join("state.sqlite");
        let hardlink = root.path().join("state-link.sqlite");
        fs::write(&original, b"sqlite-bytes").unwrap();
        imp::set_fixture_owner_to_current_user(&original).unwrap();
        fs::hard_link(&original, &hardlink).unwrap();
        let hl_audit = WindowsNtfsBoundary::audit_path(&original).unwrap();
        assert_eq!(hl_audit.hardlink_count, 2);

        let hl_err =
            WindowsNtfsBoundary::harden_existing_tree(&data_dir, AclPolicy::default()).unwrap_err();
        assert_eq!(hl_err.kind(), io::ErrorKind::PermissionDenied);
        fs::remove_file(&hardlink).unwrap();

        // Once hardlink is removed (`nNumberOfLinks == 1`), hardening succeeds.
        assert!(WindowsNtfsBoundary::harden_existing_tree(&data_dir, AclPolicy::default()).is_ok());

        // 2. Directory junction (`FILE_ATTRIBUTE_REPARSE_POINT`) must be flagged and rejected.
        let junction = data_dir.join("ai-junction");
        let status = Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .output()
            .expect("invoke cmd mklink /J");
        assert!(status.status.success(), "mklink /J failed: {status:?}");

        let j_audit = WindowsNtfsBoundary::audit_path(&junction).unwrap();
        assert!(j_audit.is_reparse_point);

        let prep_err =
            WindowsNtfsBoundary::prepare_private_directory(&junction.join("sub"), AclPolicy::default())
                .unwrap_err();
        assert_eq!(prep_err.kind(), io::ErrorKind::PermissionDenied);

        let tree_err =
            WindowsNtfsBoundary::harden_existing_tree(&data_dir, AclPolicy::default()).unwrap_err();
        assert_eq!(tree_err.kind(), io::ErrorKind::PermissionDenied);

        // Clean up the junction itself without touching `outside`.
        fs::remove_dir(&junction).unwrap();
    }

    #[test]
    fn open_private_file_create_always_never_truncates_hardlink_target_and_normalizes_slashes() {
        let root = TestDir::new();
        let priv_dir = root.path().join("private-store");
        let held = WindowsNtfsBoundary::prepare_private_directory(&priv_dir, AclPolicy::default())
            .expect("prepare dir");

        // Plant an external file and hardlink it inside `priv_dir`.
        let external = root.path().join("precious-external.bin");
        fs::write(&external, b"DO-NOT-TRUNCATE-ME").unwrap();
        let planted = priv_dir.join("planted.bin");
        fs::hard_link(&external, &planted).unwrap();

        // `open_private_file(..., create_always = true)` MUST reject the hardlink BEFORE truncating!
        let err = held.open_private_file("planted.bin", true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&external).unwrap(), b"DO-NOT-TRUNCATE-ME");
        fs::remove_file(&planted).unwrap();

        // Ordinary overwrite (`nNumberOfLinks == 1`) truncates cleanly after validation.
        {
            let mut f1 = held.open_private_file("plain.bin", false).unwrap();
            f1.write_all(b"old-long-content").unwrap();
        }
        {
            let mut f2 = held.open_private_file("plain.bin", true).unwrap();
            f2.write_all(b"new").unwrap();
        }
        assert_eq!(fs::read(priv_dir.join("plain.bin")).unwrap(), b"new");

        // Forward-slash long paths are normalized before `\\?\` promotion.
        let slashy = PathBuf::from(priv_dir.to_string_lossy().replace('\\', "/"));
        let slash_audit = WindowsNtfsBoundary::audit_path(&slashy).unwrap();
        assert!(slash_audit.dacl_protected);

        // `audit_path` rejects relative paths, UNC paths, and files under a parent junction (`A-L4`).
        assert!(WindowsNtfsBoundary::audit_path(Path::new("relative\\vault.dpapi")).is_err());
        assert!(WindowsNtfsBoundary::audit_path(Path::new(r"\\server\share\vault.dpapi")).is_err());

        let junc_parent = root.path().join("junc-parent");
        let status = Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc_parent.to_string_lossy(),
                &priv_dir.to_string_lossy(),
            ])
            .output()
            .expect("create parent junction");
        assert!(status.status.success());
        assert_eq!(
            WindowsNtfsBoundary::audit_path(&junc_parent.join("plain.bin")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::remove_dir(&junc_parent).unwrap();
    }

    /// Invoked by `scripts/qa/Test-CrossAccountAcl.ps1` (`NARU_QA_PROFILE_FIXTURE_DIR`) to
    /// materialize real Rust `WindowsNtfsBoundary` protected directories and files on disk.
    #[test]
    #[ignore]
    fn qa_materialize_protected_profile_fixture() {
        let target_root = PathBuf::from(
            std::env::var_os("NARU_QA_PROFILE_FIXTURE_DIR")
                .expect("NARU_QA_PROFILE_FIXTURE_DIR must be set"),
        );
        let naru_dir = target_root.join("naru");
        let ai_dir = naru_dir.join("ai");
        let claude_dir = naru_dir.join("claude");

        let held_naru =
            WindowsNtfsBoundary::prepare_private_directory(&naru_dir, AclPolicy::default())
                .expect("prepare naru dir");
        let held_ai =
            WindowsNtfsBoundary::prepare_private_directory(&ai_dir, AclPolicy::default())
                .expect("prepare ai dir");
        let held_claude =
            WindowsNtfsBoundary::prepare_private_directory(&claude_dir, AclPolicy::default())
                .expect("prepare claude dir");

        let mut f_vault = held_naru.open_private_file("vault.dpapi", true).unwrap();
        f_vault.write_all(b"naru-rust-protected-vault").unwrap();
        f_vault.sync_all().unwrap();

        let mut f_ws = held_ai.open_private_file("workspace.json", true).unwrap();
        f_ws.write_all(br#"{"version":1}"#).unwrap();
        f_ws.sync_all().unwrap();

        let mut f_claude = held_claude.open_private_file("credentials.dpapi", true).unwrap();
        f_claude.write_all(b"naru-rust-protected-claude").unwrap();
        f_claude.sync_all().unwrap();
    }
}
