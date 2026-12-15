use super::{
    backup, health, importers, listing, lock::VaultDek, native, persist_restored_backup,
    read_entries, save, secrets_equal, BackupRequest,
};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows::{
    core::{w, HRESULT, PCWSTR},
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        },
        UI::{
            Shell::{
                Common::COMDLG_FILTERSPEC, FileOpenDialog, FileSaveDialog, IFileDialog,
                FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR,
                FOS_NOTESTFILECREATE, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO},
        },
    },
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn choose(owner: HWND, exporting: bool) -> Result<Option<PathBuf>, String> {
    let failed = |_| "Windows 백업 파일 선택창을 열지 못했습니다.".to_owned();
    // All COM objects are created and released on this worker's STA. Only the
    // selected filesystem path leaves the dialog, and it stays in the native host.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(failed)?;
        let _apartment = Apartment;
        let class = if exporting {
            &FileSaveDialog
        } else {
            &FileOpenDialog
        };
        let dialog: IFileDialog =
            CoCreateInstance(class, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
        let mut options = dialog.GetOptions().map_err(failed)?
            | FOS_DONTADDTORECENT
            | FOS_FORCEFILESYSTEM
            | FOS_NOCHANGEDIR
            | FOS_PATHMUSTEXIST;
        if exporting {
            options = (options & !FOS_OVERWRITEPROMPT) | FOS_NOTESTFILECREATE;
        } else {
            options |= FOS_FILEMUSTEXIST;
        }
        dialog.SetOptions(options).map_err(failed)?;
        let types = [
            COMDLG_FILTERSPEC {
                pszName: w!("나루 Vault 암호화 백업"),
                pszSpec: w!("*.naruvault"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("모든 파일"),
                pszSpec: w!("*.*"),
            },
        ];
        dialog.SetFileTypes(&types).map_err(failed)?;
        dialog
            .SetDefaultExtension(w!("naruvault"))
            .map_err(failed)?;
        if exporting {
            dialog
                .SetTitle(w!("나루 Vault 백업 저장"))
                .map_err(failed)?;
            dialog
                .SetFileName(w!("나루 Vault 백업.naruvault"))
                .map_err(failed)?;
            dialog
                .SetOkButtonLabel(w!("새 백업 파일 선택"))
                .map_err(failed)?;
        } else {
            dialog
                .SetTitle(w!("나루 Vault 백업 열기"))
                .map_err(failed)?;
        }
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                return Ok(None)
            }
            Err(error) => return Err(failed(error)),
        }
        let item = dialog.GetResult().map_err(failed)?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(failed)?;
        if name.is_null() {
            return Err("백업 파일 경로를 읽지 못했습니다.".into());
        }
        let path = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.as_ptr().cast()));
        Ok(Some(path))
    }
}

pub(super) fn choose_import_file(
    owner_hwnd: isize,
    format: importers::ImportFormat,
) -> Result<Option<PathBuf>, String> {
    let owner = native::owner(owner_hwnd)?;
    let failed = |_| "Windows 가져오기 파일 선택창을 열지 못했습니다.".to_owned();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(failed)?;
        let _apartment = Apartment;
        let dialog: IFileDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
        let options = dialog.GetOptions().map_err(failed)?
            | FOS_DONTADDTORECENT
            | FOS_FILEMUSTEXIST
            | FOS_FORCEFILESYSTEM
            | FOS_NOCHANGEDIR
            | FOS_PATHMUSTEXIST;
        dialog.SetOptions(options).map_err(failed)?;
        let types = match format {
            importers::ImportFormat::BitwardenJson => [
                COMDLG_FILTERSPEC {
                    pszName: w!("Bitwarden JSON 파일"),
                    pszSpec: w!("*.json"),
                },
                COMDLG_FILTERSPEC {
                    pszName: w!("모든 파일"),
                    pszSpec: w!("*.*"),
                },
            ],
            importers::ImportFormat::BitwardenCsv
            | importers::ImportFormat::OnePasswordCsv
            | importers::ImportFormat::BrowserCsv => [
                COMDLG_FILTERSPEC {
                    pszName: w!("비밀번호 내보내기 CSV"),
                    pszSpec: w!("*.csv"),
                },
                COMDLG_FILTERSPEC {
                    pszName: w!("모든 파일"),
                    pszSpec: w!("*.*"),
                },
            ],
        };
        dialog.SetFileTypes(&types).map_err(failed)?;
        dialog
            .SetTitle(w!("나루 Vault 가져오기 파일 선택"))
            .map_err(failed)?;
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                return Ok(None);
            }
            Err(error) => return Err(failed(error)),
        }
        let item = dialog.GetResult().map_err(failed)?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(failed)?;
        if name.is_null() {
            return Err("가져오기 파일 경로를 읽지 못했습니다.".into());
        }
        let path = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.as_ptr().cast()));
        Ok(Some(path))
    }
}

fn confirm_restore(
    owner_hwnd: isize,
    imported: usize,
    skipped: usize,
    origins_repaired: usize,
) -> Result<bool, String> {
    let owner = native::owner(owner_hwnd)?;
    let msg = if origins_repaired > 0 {
        format!(
            "백업에서 새 항목 {imported}개를 추가하고 누락된 오리진 연결 {origins_repaired}개를 복구할까요?\n같은 이름 {skipped}개는 기존 값을 유지합니다."
        )
    } else {
        format!(
            "백업에서 새 항목 {imported}개를 이 프로필에 추가할까요?\n같은 이름 {skipped}개는 기존 값을 유지합니다."
        )
    };
    let text: Vec<_> = msg.encode_utf16().chain(Some(0)).collect();
    Ok(unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(text.as_ptr()),
            w!("나루 Vault 복원 확인"),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        )
    } == IDYES)
}

pub(super) fn run(
    profile_dir: &Path,
    path: &Path,
    owner: isize,
    operation: BackupRequest,
    reacquire_dek: impl Fn() -> Result<Option<VaultDek>, String>,
) -> Result<Value, String> {
    if matches!(operation, BackupRequest::InspectBackupHeader {}) {
        let Some(file) = choose(native::owner(owner)?, false)? else {
            return Ok(json!({ "ok": true, "cancelled": true }));
        };
        let header = backup::inspect_backup_header(&file)?;
        return Ok(json!({
            "ok": true,
            "cancelled": false,
            "header": header,
        }));
    }

    let mut entries = read_entries(path)?;
    let original_entries = entries.clone();
    let cancelled = listing(&original_entries, true);
    let exporting = matches!(operation, BackupRequest::ExportBackup {});
    if exporting && entries.is_empty() {
        return Err("백업할 Vault 항목이 없습니다.".into());
    }
    let Some(file) = choose(native::owner(owner)?, exporting)? else {
        return Ok(cancelled);
    };
    if exporting
        && file
            .try_exists()
            .map_err(|_| "백업 파일 경로를 확인할 수 없습니다.")?
    {
        return Err("이미 있는 파일입니다. 새 백업 파일 이름을 선택하세요.".into());
    }
    let (title, label) = if exporting {
        (
            "나루 Vault 백업 암호",
            "백업 파일을 보호할 12자 이상의 새 암호를 입력하세요.",
        )
    } else {
        (
            "나루 Vault 복원 암호",
            "이 백업 파일을 만들 때 사용한 암호를 입력하세요.",
        )
    };
    let Some(pass) = native::prompt(owner, title, label, "확인")? else {
        return Ok(cancelled);
    };
    match operation {
        BackupRequest::ExportBackup {} => {
            let units = pass
                .0
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes([p[0], p[1]]));
            if char::decode_utf16(units).count() < 12 {
                return Err("백업 암호는 12자 이상 입력하세요.".into());
            }
            let Some(again) = native::prompt(
                owner,
                "나루 Vault 백업 암호 확인",
                "같은 백업 암호를 한 번 더 입력하세요.",
                "백업 저장",
            )?
            else {
                return Ok(cancelled);
            };
            if !secrets_equal(&pass, &again) {
                return Err("두 번 입력한 백업 암호가 일치하지 않습니다.".into());
            }
            drop(again);
            let origins = health::load_origins(profile_dir)?;
            let includes_origins = origins.bindings.keys().any(|k| entries.contains_key(k));
            let dek = reacquire_dek()?;
            let exported = backup::export_with_origins_and_dek(
                &entries,
                Some(&origins),
                &pass,
                &file,
                dek.as_ref(),
            )?;
            let mut response = listing(&entries, false);
            response["exported"] = exported.into();
            response["includesOrigins"] = includes_origins.into();
            Ok(response)
        }
        BackupRequest::RestoreBackup {} => {
            let mut origins = health::load_origins(profile_dir)?;
            let original_origins = origins.clone();
            let dek = reacquire_dek()?;
            let outcome = backup::restore_with_origins_and_dek(
                &mut entries,
                &mut origins,
                &pass,
                &file,
                dek.as_ref(),
            )?;
            drop(dek);
            if outcome.imported > 0 || outcome.origins_repaired > 0 {
                if !confirm_restore(
                    owner,
                    outcome.imported,
                    outcome.skipped,
                    outcome.origins_repaired,
                )? {
                    return Ok(cancelled);
                }
                // Re-verify unlock state after the confirmation modal before committing to disk.
                let _ = reacquire_dek()?;
                let now_unix = super::unix_now_secs()?;
                for entry_name in entries.keys() {
                    let newly_added = !original_entries.contains_key(entry_name);
                    let binding_repaired = !original_origins.bindings.contains_key(entry_name)
                        && origins.bindings.contains_key(entry_name);
                    if newly_added || binding_repaired {
                        health::touch_entry_timestamp(&mut origins, entry_name, now_unix)?;
                    }
                }
                persist_restored_backup(
                    path,
                    profile_dir,
                    &original_entries,
                    &entries,
                    &original_origins,
                    &origins,
                    save,
                    health::save_origins,
                )?;
            }
            let mut response = listing(&entries, false);
            response["imported"] = outcome.imported.into();
            response["skipped"] = outcome.skipped.into();
            response["originsImported"] = outcome.origins_imported.into();
            response["originsRepaired"] = outcome.origins_repaired.into();
            response["formatVersion"] = outcome.format_version.into();
            Ok(response)
        }
        BackupRequest::InspectBackupHeader {} => {
            Err("백업 헤더 검사 요청을 처리하지 못했습니다.".into())
        }
    }
}
