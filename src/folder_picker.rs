//! The folder picker of Windows (docs/CEF_R5_CONTEXT.md, 3 and 9.1): the
//! one way a screen gets the absolute path of a folder of the user.
//!
//! [`pick_folder`] blocks until the user closes the window, so it belongs
//! on a thread of its own: the shell core starts one for `ai_pick_folder`
//! and goes on with everything else. The thread owns nothing of the host:
//! it makes its own COM apartment, shows the window, and hands back a path.
//!
//! A unit test never opens the window: in a test build the function only
//! answers that there is no picker. A debug build answers from
//! `NARU_TEST_PICK_FOLDER` without a window when that variable is set; a
//! release build never reads it.

use std::path::PathBuf;

/// What a pick ends with: the folder, or `None` when the user closed the
/// window without choosing. An `Err` is a text for the user.
pub type Picked = Result<Option<PathBuf>, String>;

pub const PICKER_FAILED: &str = "폴더 고르기 창을 열지 못했습니다.";
pub const PICKED_NOT_A_FOLDER: &str = "고른 폴더를 찾을 수 없습니다. 다시 골라 주세요.";

/// The answers of `NARU_TEST_PICK_FOLDER`: paths separated by `|`, one for
/// each pick, the last one for every pick after it. An empty one is a pick
/// the user cancelled.
#[cfg(any(test, debug_assertions))]
pub fn scripted_pick(script: &str, pick: usize) -> Option<PathBuf> {
    let answers: Vec<&str> = script.split('|').collect();
    let answer = answers[pick.min(answers.len() - 1)].trim();
    (!answer.is_empty()).then(|| PathBuf::from(answer))
}

/// Opens a folder in the file explorer of Windows. It does not wait for the
/// window. A test build never opens one: it only answers that it could not.
pub fn open_folder(folder: &std::path::Path) -> Result<(), String> {
    #[cfg(any(test, not(windows)))]
    {
        let _ = folder;
        Err("no file explorer".into())
    }
    #[cfg(all(windows, not(test)))]
    {
        let windows = std::env::var_os("SystemRoot").map(PathBuf::from)
            .filter(|path| path.is_absolute()).ok_or("Windows 폴더를 찾지 못했습니다.")?;
        std::process::Command::new(windows.join("explorer.exe"))
            .arg(folder)
            .spawn()
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

/// The form of an absolute path the shell parses: `\\?\C:\x` becomes
/// `C:\x` and `\\?\UNC\host\share\x` becomes `\\host\share\x`. Any other
/// path is returned as it is.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn shell_form(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        if matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
            rest.to_owned()
        } else {
            path.to_owned()
        }
    } else {
        path.to_owned()
    }
}

/// Shows a file in the file explorer of Windows with the file selected in
/// its folder. The path is only data for the shell: the file is never run.
/// It does not wait for the window. A test build never opens one.
pub fn reveal_file(file: &std::path::Path) -> Result<(), String> {
    #[cfg(any(test, not(windows)))]
    {
        let _ = file;
        Err("no file explorer".into())
    }
    #[cfg(all(windows, not(test)))]
    {
        system::reveal(file)
    }
}

/// Shows the folder picker and waits for the user. Blocks.
pub fn pick_folder() -> Picked {
    #[cfg(test)]
    {
        Err(PICKER_FAILED.into())
    }
    #[cfg(not(test))]
    {
        #[cfg(debug_assertions)]
        if let Ok(script) = std::env::var("NARU_TEST_PICK_FOLDER") {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static PICKS: AtomicUsize = AtomicUsize::new(0);
            return Ok(scripted_pick(&script, PICKS.fetch_add(1, Ordering::AcqRel)));
        }
        system::pick()
    }
}

#[cfg(all(windows, not(test)))]
pub(crate) use system::owner;

#[cfg(all(windows, not(test)))]
mod system {
    use super::{Picked, PICKER_FAILED};
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows::core::HRESULT;
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST,
        FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetForegroundWindow, GetWindowThreadProcessId, GA_ROOTOWNER,
    };

    /// The COM apartment of the thread; left when the pick is over.
    struct Apartment;

    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: made only after `CoInitializeEx` succeeded on this
            // thread, and dropped on it.
            unsafe { CoUninitialize() };
        }
    }

    /// The window the user is at, when it is one of this application: the
    /// picker belongs to it, as the file window of a page does, and is
    /// closed with it. A bubble or a menu in front of the browser window
    /// stands for the browser window it belongs to. Without such a window
    /// the picker is a window of its own.
    pub(crate) fn owner() -> Option<HWND> {
        // SAFETY: the calls take any window handle, a stale one included.
        unsafe {
            let front = GetForegroundWindow();
            if front.0.is_null() {
                return None;
            }
            let root = GetAncestor(front, GA_ROOTOWNER);
            let window = if root.0.is_null() { front } else { root };
            let mut process = 0u32;
            GetWindowThreadProcessId(window, Some(&mut process));
            (process == GetCurrentProcessId()).then_some(window)
        }
    }

    pub(super) fn reveal(file: &std::path::Path) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

        let text = super::shell_form(file.to_str().ok_or("invalid file name for the shell")?);
        let wide: Vec<u16> = std::ffi::OsStr::new(&text)
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated string that outlives the calls.
        // The shell needs COM on this thread; it is entered here and left
        // only when this call entered it (a thread already in another mode
        // keeps its own apartment). The item list is freed once.
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let _apartment = if initialized.is_ok() {
                Some(Apartment)
            } else if initialized == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
                None
            } else {
                return Err(windows::core::Error::from_hresult(initialized).to_string());
            };
            let item = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            if item.is_null() {
                return Err("file not found for the shell".into());
            }
            // No child list: the item itself is the one selected.
            let result = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
            result.map_err(|error| error.to_string())
        }
    }

    pub(super) fn pick() -> Picked {
        let failed = |_| String::from(PICKER_FAILED);
        // SAFETY: plain COM calls on this thread. The apartment is entered
        // first and left last: `_apartment` is declared before the dialog
        // and its result, so they are released while COM is still up. The
        // string of the result is freed by the allocator COM gave it from.
        unsafe {
            // A single-threaded apartment: the window runs its own message
            // loop on this thread until it is closed.
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .ok()
                .map_err(failed)?;
            let _apartment = Apartment;
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
            // Folders of the file system only, and the working directory of
            // the process stays where it is.
            dialog
                .SetOptions(
                    dialog.GetOptions().map_err(failed)?
                        | FOS_PICKFOLDERS
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_NOCHANGEDIR,
                )
                .map_err(failed)?;
            match dialog.Show(owner()) {
                Ok(()) => {}
                Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                    return Ok(None)
                }
                Err(_) => return Err(PICKER_FAILED.into()),
            }
            let item = dialog.GetResult().map_err(failed)?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(failed)?;
            if name.is_null() {
                return Err(PICKER_FAILED.into());
            }
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.as_ptr().cast()));
            Ok(Some(path))
        }
    }
}

#[cfg(all(not(windows), not(test)))]
mod system {
    pub(super) fn pick() -> super::Picked {
        Err(super::PICKER_FAILED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_build_never_opens_the_window() {
        assert_eq!(pick_folder(), Err(PICKER_FAILED.into()));
    }

    #[test]
    fn the_shell_form_drops_only_the_extended_prefix() {
        assert_eq!(shell_form(r"\\?\D:\자료\a #1, b.txt"), r"D:\자료\a #1, b.txt");
        assert_eq!(shell_form(r"\\?\UNC\srv\share\a.txt"), r"\\srv\share\a.txt");
        assert_eq!(shell_form(r"D:\a, b#.txt"), r"D:\a, b#.txt");
        let volume = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\a.txt";
        assert_eq!(shell_form(volume), volume);
    }

    #[test]
    fn a_test_build_never_reveals_a_file() {
        assert!(reveal_file(std::path::Path::new(r"D:\a.txt")).is_err());
    }

    #[test]
    fn the_scripted_picks_answer_in_their_order_and_the_last_one_repeats() {
        let script = r"D:\자료| C:\둘째 ||D:\끝";
        assert_eq!(scripted_pick(script, 0), Some(PathBuf::from(r"D:\자료")));
        assert_eq!(scripted_pick(script, 1), Some(PathBuf::from(r"C:\둘째")));
        // An empty answer: the user closed the window.
        assert_eq!(scripted_pick(script, 2), None);
        assert_eq!(scripted_pick(script, 3), Some(PathBuf::from(r"D:\끝")));
        assert_eq!(scripted_pick(script, 99), Some(PathBuf::from(r"D:\끝")));
        assert_eq!(
            scripted_pick(r"D:\하나", 5),
            Some(PathBuf::from(r"D:\하나"))
        );
        assert_eq!(scripted_pick("", 0), None);
    }
}
