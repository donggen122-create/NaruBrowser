//! Discover an installed Claude CLI and pin the signed file through launch.

use crate::agent_rt::browser::{hold_session_directories, HeldSessionDirectories};
use std::{
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{HANDLE, HWND},
        Security::{
            Cryptography::{szOID_ORGANIZATION_NAME, CertGetNameStringW, CERT_NAME_ATTR_TYPE},
            WinTrust::{
                WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
                WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2,
                WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL,
                WTD_CHOICE_FILE, WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
                WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
            },
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        },
    },
};

const NOT_FOUND: &str = "공식 Claude Code CLI를 찾지 못했습니다. 설치 후 다시 연결하세요.";
const UNVERIFIED: &str =
    "Claude Code CLI의 Anthropic 서명을 확인하지 못했습니다. 공식 CLI를 다시 설치하세요.";

pub(super) struct PinnedCli {
    path: PathBuf,
    _file: File,
    _directories: HeldSessionDirectories,
}

impl PinnedCli {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn verify(candidate: &Path) -> Result<Self, ()> {
        let path = candidate.canonicalize().map_err(|_| ())?;
        if !local_absolute(&path)
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(());
        }
        let volume = path.ancestors().last().ok_or(())?;
        let parent = path.parent().ok_or(())?;
        let directories = hold_session_directories(volume, parent).map_err(|_| ())?;
        // Neither this path nor the verified bytes can be changed by replacing,
        // deleting, or opening the file for writing while this handle is held.
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&path)
            .map_err(|_| ())?;
        let metadata = file.metadata().map_err(|_| ())?;
        if !metadata.is_file()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || !is_anthropic_signed(&path, &file)
        {
            return Err(());
        }
        Ok(Self {
            path,
            _file: file,
            _directories: directories,
        })
    }
}

pub(super) fn discover() -> Result<PinnedCli, &'static str> {
    let mut unverified = false;
    for candidate in candidates().filter(|path| local_absolute(path) && path.is_file()) {
        match PinnedCli::verify(&candidate) {
            Ok(cli) => return Ok(cli),
            Err(()) => unverified = true,
        }
    }
    Err(if unverified { UNVERIFIED } else { NOT_FOUND })
}

fn candidates() -> impl Iterator<Item = PathBuf> {
    let user_install = std::env::var_os("USERPROFILE")
        .map(|profile| PathBuf::from(profile).join(".local/bin/claude.exe"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path_installs: Vec<_> = std::env::split_paths(&path)
        .map(|path| path.join("claude.exe"))
        .collect();
    user_install.into_iter().chain(path_installs)
}

fn local_absolute(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

fn is_anthropic_signed(path: &Path, file: &File) -> bool {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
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
        // Use Windows trust policy without fetching certificates or revocation
        // lists over the network during a chat or account-status refresh.
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL
            | WTD_DISABLE_MD2_MD4
            | WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // The file/path and trust data remain alive until the returned state is
    // closed. The signer is read only after Windows verified this file.
    unsafe {
        let verified = WinVerifyTrust(
            HWND::default(),
            &mut action,
            (&mut trust as *mut WINTRUST_DATA).cast(),
        ) == 0
            && signed_by_anthropic(trust.hWVTStateData);
        trust.dwStateAction = WTD_STATEACTION_CLOSE;
        let _ = WinVerifyTrust(
            HWND::default(),
            &mut action,
            (&mut trust as *mut WINTRUST_DATA).cast(),
        );
        verified
    }
}

/// `state` is owned by a successful WinVerifyTrust call and remains open.
unsafe fn signed_by_anthropic(state: HANDLE) -> bool {
    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    if provider.is_null() {
        return false;
    }
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, false, 0).as_ref() };
    let Some(signer) = signer.filter(|signer| signer.dwError == 0) else {
        return false;
    };
    let signer = std::ptr::from_ref(signer).cast_mut();
    let leaf = unsafe { WTHelperGetProvCertFromChain(signer, 0).as_ref() };
    let Some(leaf) = leaf.filter(|leaf| leaf.dwError == 0 && !leaf.pCert.is_null()) else {
        return false;
    };
    let mut organization = [0; 64];
    let length = unsafe {
        CertGetNameStringW(
            leaf.pCert,
            CERT_NAME_ATTR_TYPE,
            0,
            Some(szOID_ORGANIZATION_NAME.0.cast()),
            Some(&mut organization),
        )
    } as usize;
    length > 1
        && length <= organization.len()
        && organization[..length - 1]
            .iter()
            .copied()
            .eq("Anthropic, PBC".encode_utf16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_search_accepts_local_absolute_paths_only() {
        for path in [r"C:\bin\claude.exe", r"\\?\C:\bin\claude.exe"] {
            assert!(local_absolute(Path::new(path)));
        }
        for path in [
            r"C:claude.exe",
            r"bin\claude.exe",
            r"\\server\share\claude.exe",
            r"\\?\UNC\server\share\claude.exe",
        ] {
            assert!(!local_absolute(Path::new(path)));
        }
    }

    #[test]
    fn rejects_unsigned_test_executable() {
        let test_exe = std::env::current_exe().unwrap();
        assert!(PinnedCli::verify(&test_exe).is_err());
    }

    #[test]
    #[ignore = "requires an installed official Claude CLI; no account is read or used"]
    fn installed_claude_signature_preflight() {
        assert!(
            discover().is_ok(),
            "could not verify the installed Claude CLI signature"
        );
    }
}
