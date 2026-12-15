//! Hold each component open without delete sharing while the SQLite VFS uses path names.
//! Reject reparse points, multiply-linked files, untrusted owners and ACL-less volumes.
use std::{
    ffi::{c_void, OsStr},
    fs::File,
    io, iter,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, Prefix},
    ptr, slice,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{SystemServices::FILE_PERSISTENT_ACLS, Threading::*},
};

#[allow(dead_code)]
pub fn allow_insecure_dev_fs() -> bool {
    crate::tls::allow_insecure_dev_fs()
}

#[allow(dead_code)]
pub fn set_allow_insecure_dev_fs(allow: bool) {
    crate::tls::set_allow_insecure_dev_fs(allow);
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "server data requires privately owned, unlinked files on a persistent-ACL volume",
    )
}
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(iter::once(0)).collect()
}
struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
struct Descriptor {
    memory: Local,
}
impl Descriptor {
    fn new(sid: &str, directory: bool) -> io::Result<Self> {
        let flags = if directory { "OICI" } else { "" };
        let mut sddl = format!("O:{sid}D:P(A;{flags};FA;;;{sid})");
        if sid != "S-1-5-18" {
            sddl.push_str(&format!("(A;{flags};FA;;;SY)"));
        }
        let mut raw = ptr::null_mut();
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl.as_ref()).as_ptr(),
                1,
                &mut raw,
                ptr::null_mut(),
            )
        })?;
        Ok(Self { memory: Local(raw) })
    }
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.memory.0,
            bInheritHandle: 0,
        }
    }
}
fn sid_string(sid: PSID) -> io::Result<String> {
    let mut chars = ptr::null_mut();
    check(unsafe { ConvertSidToStringSidW(sid, &mut chars) })?;
    let _memory = Local(chars.cast());
    let mut length = 0;
    unsafe {
        while *chars.add(length) != 0 {
            length += 1;
        }
        String::from_utf16(slice::from_raw_parts(chars, length)).map_err(|_| denied())
    }
}
fn current_sid() -> io::Result<String> {
    let mut token = ptr::null_mut();
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    let token = unsafe { File::from_raw_handle(token) };
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut size,
        );
    }
    if !(size_of::<TOKEN_USER>() as u32..=65536).contains(&size) {
        return Err(denied());
    }
    let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    })?;
    sid_string(unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

fn opened(
    path: &Path,
    access: u32,
    creation: u32,
    attributes: Option<&SECURITY_ATTRIBUTES>,
    share: u32,
) -> io::Result<File> {
    let raw = unsafe {
        CreateFileW(
            wide(path.as_os_str()).as_ptr(),
            access,
            share,
            attributes.map_or(ptr::null(), ptr::from_ref),
            creation,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_handle(raw) })
    }
}
fn validate_kind(file: &File, dir: bool) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != dir
        || (!dir && info.nNumberOfLinks != 1)
    {
        return Err(denied());
    }
    Ok(())
}
fn persistent_acl(file: &File) -> io::Result<()> {
    let mut flags = 0;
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
    if flags & FILE_PERSISTENT_ACLS == 0 {
        if crate::tls::allow_insecure_dev_fs() {
            eprintln!("WARNING: Volume does not support persistent ACLs, but allowed by --allow-insecure-filesystem-for-dev");
            return Ok(());
        }
        return Err(denied());
    }
    Ok(())
}

fn security(file: &File) -> io::Result<Vec<usize>> {
    let flags = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut size = 0;
    unsafe {
        GetKernelObjectSecurity(file.as_raw_handle(), flags, ptr::null_mut(), 0, &mut size);
    }
    if size == 0 || size > 1024 * 1024 {
        return Err(denied());
    }
    let mut words = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    check(unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle(),
            flags,
            words.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    })?;
    Ok(words)
}
fn acl(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<Vec<Vec<u8>>> {
    let mut list = ptr::null_mut();
    let (mut present, mut defaulted) = (0, 0);
    check(unsafe {
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut defaulted)
    })?;
    if present == 0 || list.is_null() {
        return Err(denied());
    }
    let mut aces = Vec::new();
    for i in 0..unsafe { (*list).AceCount } {
        let mut ace = ptr::null_mut();
        check(unsafe { GetAce(list, i as u32, &mut ace) })?;
        let length = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize } as usize;
        aces.push(unsafe { slice::from_raw_parts(ace.cast(), length) }.to_vec());
    }
    aces.sort();
    Ok(aces)
}
fn volume_lacks_persistent_acls(file: &File) -> bool {
    let mut flags = 0;
    let ok = unsafe {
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
    };
    ok != 0 && (flags & FILE_PERSISTENT_ACLS == 0)
}

fn protect(file: &File, sid: &str, descriptor: &Descriptor) -> io::Result<()> {
    let allow_dev = crate::tls::allow_insecure_dev_fs() && volume_lacks_persistent_acls(file);
    let mut existing = match security(file) {
        Ok(sec) => sec,
        Err(_) if allow_dev => return Ok(()),
        Err(e) => return Err(e),
    };
    let (mut owner, mut defaulted) = (ptr::null_mut(), 0);
    if let Err(e) = check(unsafe {
        GetSecurityDescriptorOwner(existing.as_mut_ptr().cast(), &mut owner, &mut defaulted)
    }) {
        if allow_dev {
            return Ok(());
        }
        return Err(e);
    }
    let owner = match sid_string(owner) {
        Ok(s) => s,
        Err(_) if allow_dev => return Ok(()),
        Err(e) => return Err(e),
    };
    if owner != sid && owner != "S-1-5-18" && !allow_dev {
        return Err(denied());
    }
    // Object-handle API deliberately updates this object only, without propagating a tree ACL
    // into unvalidated pre-existing children.
    if let Err(e) = check(unsafe {
        SetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.memory.0,
        )
    }) {
        if allow_dev {
            return Ok(());
        }
        return Err(e);
    }
    let mut actual = match security(file) {
        Ok(sec) => sec,
        Err(_) if allow_dev => return Ok(()),
        Err(e) => return Err(e),
    };
    let sd = actual.as_mut_ptr().cast();
    let (mut control, mut revision) = (0, 0);
    if let Err(e) = check(unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) }) {
        if allow_dev {
            return Ok(());
        }
        return Err(e);
    }
    if control & SE_DACL_PROTECTED == 0 || acl(sd)? != acl(descriptor.memory.0)? {
        if allow_dev {
            return Ok(());
        }
        return Err(denied());
    }
    Ok(())
}

pub struct Directory {
    _handles: Vec<File>,
    sid: String,
}
impl Directory {
    pub fn prepare(path: &Path) -> io::Result<Self> {
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(denied());
        }
        let path = std::path::absolute(path)?;
        if !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || path.file_name().is_none()
        {
            return Err(denied());
        }
        let sid = current_sid()?;
        let descriptor = Descriptor::new(&sid, true)?;
        let mut handles = Vec::new();
        let mut ancestors = path.ancestors().collect::<Vec<_>>();
        ancestors.reverse();
        for component in ancestors {
            if component.file_name().is_some_and(|name| {
                name.encode_wide().any(|c| c == b':' as u16 || c == 0)
                    || matches!(name.encode_wide().last(), Some(32 | 46))
            }) {
                return Err(denied());
            }
            let direct = component == path;
            let access = FILE_READ_ATTRIBUTES | if direct { READ_CONTROL | WRITE_DAC } else { 0 };
            let open = || {
                opened(
                    component,
                    access,
                    OPEN_EXISTING,
                    None,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                )
            };
            let file = match open() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let created = unsafe {
                        CreateDirectoryW(
                            wide(component.as_os_str()).as_ptr(),
                            &descriptor.attributes(),
                        )
                    };
                    if created == 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::AlreadyExists {
                            return Err(error);
                        }
                    }
                    open()?
                }
                result => result?,
            };
            validate_kind(&file, true)?;
            if handles.is_empty() {
                persistent_acl(&file)?;
            }
            if direct {
                protect(&file, &sid, &descriptor)?;
            }
            handles.push(file);
        }
        Ok(Self {
            _handles: handles,
            sid,
        })
    }
    pub fn file(&self, path: &Path, creation: u32) -> io::Result<File> {
        let descriptor = Descriptor::new(&self.sid, false)?;
        let file = opened(
            path,
            GENERIC_READ | GENERIC_WRITE | READ_CONTROL | WRITE_DAC,
            creation,
            Some(&descriptor.attributes()),
            // The lock must be opened by contenders to report lock contention. Other
            // preflight handles exclude outstanding readers/writers on legacy files.
            if creation == OPEN_ALWAYS {
                FILE_SHARE_READ | FILE_SHARE_WRITE
            } else {
                0
            },
        )?;
        validate_kind(&file, false)?;
        protect(&file, &self.sid, &descriptor)?;
        Ok(file)
    }
}

pub fn publish(source: &Path, target: &Path) -> io::Result<()> {
    check(unsafe {
        MoveFileExW(
            wide(source.as_os_str()).as_ptr(),
            wide(target.as_os_str()).as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    })
}

#[cfg(test)]
pub fn verify_strict_owner_and_protected_dacl(path: &Path) -> io::Result<()> {
    let sid = current_sid()?;
    let expected = Descriptor::new(&sid, false)?;
    let handle = opened(
        path,
        FILE_READ_ATTRIBUTES | READ_CONTROL,
        OPEN_EXISTING,
        None,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
    )?;
    validate_kind(&handle, false)?;
    let mut actual = security(&handle)?;
    let sd = actual.as_mut_ptr().cast();
    let (mut owner, mut defaulted) = (ptr::null_mut(), 0);
    check(unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) })?;
    if sid_string(owner)? != sid {
        return Err(denied());
    }
    let (mut control, mut revision) = (0, 0);
    check(unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) })?;
    if control & SE_DACL_PROTECTED == 0 || acl(sd)? != acl(expected.memory.0)? {
        return Err(denied());
    }
    Ok(())
}
