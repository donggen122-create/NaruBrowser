//! The Windows Open with dialog, on a dedicated STA thread.

use std::{path::Path, sync::Arc};

#[derive(Clone, Copy)]
pub(super) enum Picked {
    Opened,
    Cancelled,
}

pub(super) type Picker = Arc<dyn Fn(&Path) -> Result<Picked, ()> + Send + Sync>;

pub(super) fn supported(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "csv"
            | "json"
            | "pdf"
            | "docx"
            | "hwpx"
            | "pptx"
            | "xlsx"
            | "hwp"
            | "doc"
            | "ppt"
            | "xls"
            | "rtf"
            | "odt"
            | "ods"
            | "odp"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "avif"
            | "mp3"
            | "wav"
            | "m4a"
            | "ogg"
            | "flac"
            | "mp4"
            | "webm"
            | "mov"
    )
}

#[cfg(any(test, not(windows)))]
pub(super) fn pick(_: &Path) -> Result<Picked, ()> {
    Err(())
}

#[cfg(all(windows, not(test)))]
pub(super) fn pick(file: &Path) -> Result<Picked, ()> {
    use windows::{
        core::{HRESULT, PCWSTR},
        Win32::{
            Foundation::{ERROR_CANCELLED, E_ABORT},
            System::Com::{
                CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            },
            UI::Shell::{SHOpenWithDialog, OAIF_EXEC, OAIF_HIDE_REGISTRATION, OPENASINFO},
        },
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: the call that initialized COM succeeded on this thread.
            unsafe { CoUninitialize() };
        }
    }

    let shell_path = crate::folder_picker::shell_form(file.to_str().ok_or(())?);
    let wide: Vec<u16> = shell_path.encode_utf16().chain(Some(0)).collect();
    let info = OPENASINFO {
        pcszFile: PCWSTR(wide.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC | OAIF_HIDE_REGISTRATION,
    };
    // SAFETY: the NUL-terminated file name and info live through the call.
    // This thread enters COM before opening the dialog and leaves it on return.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|_| ())?;
        let _apartment = Apartment;
        match SHOpenWithDialog(crate::folder_picker::owner(), &info) {
            Ok(()) => Ok(Picked::Opened),
            Err(error)
                if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
                    || error.code() == E_ABORT =>
            {
                Ok(Picked::Cancelled)
            }
            Err(_) => Err(()),
        }
    }
}
