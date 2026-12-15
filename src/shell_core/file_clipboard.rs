//! "파일 복사" of a file card (docs/CEF_R5B_OUTPUTS.md, 2): one plain file of
//! `artifacts/` of the conversation open on the screen goes onto the Windows
//! clipboard as a file object, so that a paste in the file explorer copies it.
//!
//! What the clipboard gets is `CF_HDROP` with exactly one wide path and the
//! registered format "Preferred DropEffect" = `DROPEFFECT_COPY`. The file is
//! never opened, read or run here; nothing goes to the network or the model.
//!
//! Which file may be copied ([`crate::session_artifacts::live_file`]) follows the rules of the
//! "대화 파일" panel (`session_artifacts`): a path `artifacts/.../name`
//! written with `/`, walked from the real session folder without following
//! anything. A link, a junction or any other reparse point, a folder,
//! `artifacts/tab-previews`, a staging file, `tmp`, `attachments`, the
//! private `.internal` folder (the trash) and the files of the session state
//! are all out of reach.
//!
//! [`payload`] is pure: it only builds bytes. The one function that touches
//! the clipboard of the system is behind [`system_sink`], which a test build
//! never reaches: there it only answers that there is no clipboard.

use std::{path::Path, sync::Arc};

/// What puts a built payload on the clipboard: Windows, or what a unit test
/// hands in instead of it.
pub type Sink = Arc<dyn Fn(&Payload) -> Result<(), String> + Send + Sync>;

/// The longest path (UTF-16 units, without the NUL) Windows has.
pub const MAX_PATH_UNITS: usize = 32_767;
/// `sizeof(DROPFILES)`: `pFiles`, `pt.x`, `pt.y`, `fNC`, `fWide`.
const DROPFILES_SIZE: u32 = 20;
/// `DROPEFFECT_COPY`.
const DROPEFFECT_COPY: u32 = 1;

/// The two clipboard formats of one copied file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payload {
    /// `CF_HDROP`: a `DROPFILES` header, then the path in UTF-16, its NUL and
    /// the NUL that ends the list.
    pub hdrop: Vec<u8>,
    /// "Preferred DropEffect": `DROPEFFECT_COPY`, so a paste copies.
    pub drop_effect: [u8; 4],
}

/// The form of an absolute path the file explorer takes: `\\?\C:\x` becomes
/// `C:\x` and `\\?\UNC\host\share\x` becomes `\\host\share\x`. A plain drive
/// or UNC path stays as it is; anything else (a relative path, a volume or
/// device path) is `None`.
fn shell_path(path: &str) -> Option<String> {
    let text = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        path.to_owned()
    };
    let bytes = text.as_bytes();
    let drive = matches!(bytes, [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic());
    let unc = text.starts_with(r"\\")
        && !text.starts_with(r"\\?\")
        && !text.starts_with(r"\\.\")
        && text[2..].split('\\').filter(|part| !part.is_empty()).count() >= 3;
    (drive || unc).then_some(text)
}

/// The clipboard formats that hold exactly the file `file` (an absolute
/// path), or `None` when it cannot be one Windows path.
pub fn payload(file: &Path) -> Option<Payload> {
    let text = shell_path(file.to_str()?)?;
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() || wide.len() > MAX_PATH_UNITS || wide.contains(&0) {
        return None;
    }
    let mut hdrop = Vec::with_capacity(DROPFILES_SIZE as usize + (wide.len() + 2) * 2);
    hdrop.extend(DROPFILES_SIZE.to_le_bytes()); // pFiles: the list follows the header
    hdrop.extend(0i32.to_le_bytes()); // pt.x
    hdrop.extend(0i32.to_le_bytes()); // pt.y
    hdrop.extend(0u32.to_le_bytes()); // fNC
    hdrop.extend(1u32.to_le_bytes()); // fWide: UTF-16
    for unit in wide.iter().chain(&[0, 0]) {
        hdrop.extend(unit.to_le_bytes());
    }
    Some(Payload {
        hdrop,
        drop_effect: DROPEFFECT_COPY.to_le_bytes(),
    })
}

/// Puts `payload` on the clipboard of Windows. A test build never touches
/// it: it only answers that there is no clipboard.
pub fn system_sink(payload: &Payload) -> Result<(), String> {
    #[cfg(any(test, not(windows)))]
    {
        let _ = payload;
        Err("no clipboard".into())
    }
    #[cfg(all(windows, not(test)))]
    {
        system::put(payload)
    }
}

#[cfg(all(windows, not(test)))]
mod system {
    use super::Payload;
    use std::{ffi::c_void, ptr};
    use windows::Win32::{
        Foundation::{GlobalFree, HGLOBAL},
        System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
    };

    const CF_HDROP: u32 = 15;
    const HWND_MESSAGE: isize = -3;
    const FAILED: &str = "clipboard";

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
        fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
        fn CreateWindowExW(
            ex_style: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// Global memory that is freed unless the clipboard took it.
    struct Global(Option<HGLOBAL>);

    impl Global {
        fn filled(bytes: &[u8]) -> Result<Self, String> {
            // SAFETY: a fresh block of `bytes.len()` bytes is locked, filled
            // and unlocked; it is freed by `Drop` on every way out.
            let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.map_err(|_| FAILED)?;
            let global = Self(Some(memory));
            let buffer = unsafe { GlobalLock(memory) }.cast::<u8>();
            if buffer.is_null() {
                return Err(FAILED.into());
            }
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
                let _ = GlobalUnlock(memory);
            }
            Ok(global)
        }

        /// Hands the block to the open clipboard. On success the system owns it.
        fn give(mut self, format: u32) -> bool {
            let Some(memory) = self.0 else { return false };
            // SAFETY: the clipboard is open and emptied by this thread.
            if unsafe { SetClipboardData(format, memory.0) }.is_null() {
                return false;
            }
            self.0 = None;
            true
        }
    }

    impl Drop for Global {
        fn drop(&mut self) {
            if let Some(memory) = self.0.take() {
                // SAFETY: a block this code allocated and still owns.
                let _ = unsafe { GlobalFree(Some(memory)) };
            }
        }
    }

    /// The hidden message-only window that owns the clipboard while it is
    /// written; destroyed afterwards (the data stays on the clipboard).
    struct Window(*mut c_void);

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: a window this thread created.
            unsafe { DestroyWindow(self.0) };
        }
    }

    struct Open;

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: opened by this thread.
            unsafe { CloseClipboard() };
        }
    }

    pub(super) fn put(payload: &Payload) -> Result<(), String> {
        // Everything that can fail without the clipboard comes first, so a
        // failure here leaves what the user had on it.
        let effect_format = unsafe { RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr()) };
        if effect_format == 0 {
            return Err(FAILED.into());
        }
        let hdrop = Global::filled(&payload.hdrop)?;
        let effect = Global::filled(&payload.drop_effect)?;
        let (class, name) = (wide("Static"), wide("naru-file-clipboard"));
        // SAFETY: valid NUL-terminated strings; the system class "Static" always exists.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE as *mut c_void,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if window.is_null() {
            return Err(FAILED.into());
        }
        let window = Window(window);
        // Another program may hold the clipboard for a moment.
        let mut opened = false;
        for attempt in 0..5 {
            // SAFETY: a window of this thread owns the clipboard.
            if unsafe { OpenClipboard(window.0) } != 0 {
                opened = true;
                break;
            }
            if attempt < 4 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if !opened {
            return Err(FAILED.into());
        }
        let _open = Open;
        // SAFETY: the clipboard is open by this thread.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(FAILED.into());
        }
        if !effect.give(effect_format) || !hdrop.give(CF_HDROP) {
            // The lock is still ours. Discard any partial transfer.
            unsafe { EmptyClipboard() };
            return Err(FAILED.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path a `CF_HDROP` payload holds, read back as the shell reads it.
    fn listed(payload: &Payload) -> Vec<String> {
        let bytes = &payload.hdrop;
        let start = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
        assert_eq!(start, 20, "pFiles");
        assert_eq!(&bytes[4..16], &[0; 12], "pt and fNC");
        assert_eq!(&bytes[16..20], &1u32.to_le_bytes(), "fWide");
        let units: Vec<u16> = bytes[start..]
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(&units[units.len() - 2..], &[0, 0], "the list ends with two NULs");
        units[..units.len() - 2]
            .split(|unit| *unit == 0)
            .map(String::from_utf16_lossy)
            .collect()
    }

    #[test]
    fn a_payload_holds_one_wide_path_with_copy_semantics() {
        let path = r"D:\자료 폴더\보고서 #1, 최종.txt";
        let payload = payload(Path::new(path)).unwrap();
        assert_eq!(listed(&payload), [path]);
        assert_eq!(payload.drop_effect, 1u32.to_le_bytes());
        let units = path.encode_utf16().count();
        assert_eq!(payload.hdrop.len(), 20 + (units + 2) * 2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_reads_the_file_object_with_its_original_name() {
        use windows::Win32::{
            Foundation::GlobalFree,
            System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            UI::Shell::{DragQueryFileW, HDROP},
        };

        let path = r"D:\자료 폴더\보고서 #1, 최종.txt";
        let bytes = payload(Path::new(path)).unwrap().hdrop;
        // This private handle is handed directly to the same reader Explorer uses.
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).unwrap();
            let buffer = GlobalLock(memory).cast::<u8>();
            assert!(!buffer.is_null());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
            let _ = GlobalUnlock(memory);
            let drop = HDROP(memory.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            let mut wide = vec![0; DragQueryFileW(drop, 0, None) as usize + 1];
            let length = DragQueryFileW(drop, 0, Some(&mut wide)) as usize;
            let _ = GlobalFree(Some(memory));
            assert_eq!(count, 1);
            assert_eq!(String::from_utf16(&wide[..length]).unwrap(), path);
        }
    }

    #[test]
    fn a_payload_takes_the_shell_form_of_a_verbatim_path() {
        let drive = payload(Path::new(r"\\?\D:\자료\a #1, b.txt")).unwrap();
        assert_eq!(listed(&drive), [r"D:\자료\a #1, b.txt"]);
        let unc = payload(Path::new(r"\\?\UNC\srv\share\a b.txt")).unwrap();
        assert_eq!(listed(&unc), [r"\\srv\share\a b.txt"]);
        let plain_unc = payload(Path::new(r"\\srv\share\a.txt")).unwrap();
        assert_eq!(listed(&plain_unc), [r"\\srv\share\a.txt"]);
    }

    #[test]
    fn a_payload_is_refused_for_what_is_not_one_absolute_windows_path() {
        for path in [
            "",
            "a.txt",
            r"artifacts\a.txt",
            "artifacts/a.txt",
            r"\a.txt",
            r"D:a.txt",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\a.txt",
            r"\\.\COM1",
            r"\\?\GLOBALROOT\Device\x",
            r"\\srv",
            r"\\srv\share",
            "D:\\a\0b.txt",
        ] {
            assert_eq!(payload(Path::new(path)), None, "{path:?}");
        }
        let longest = format!(r"D:\{}", "가".repeat(MAX_PATH_UNITS - 3));
        assert!(payload(Path::new(&longest)).is_some());
        let longer = format!(r"D:\{}", "가".repeat(MAX_PATH_UNITS - 2));
        assert_eq!(payload(Path::new(&longer)), None);
    }

    #[test]
    fn a_test_build_never_touches_the_system_clipboard() {
        let payload = payload(Path::new(r"D:\a.txt")).unwrap();
        assert!(system_sink(&payload).is_err());
    }

    #[test]
    fn only_a_plain_existing_artifact_file_is_live() {
        use std::fs;
        use crate::session_artifacts::live_file;
        let base = crate::agent_rt::test_support::TestDir::new();
        let session = base.path().join("sessions").join("s1");
        fs::create_dir_all(session.join("artifacts/보고서")).unwrap();
        fs::create_dir_all(session.join("artifacts/tab-previews")).unwrap();
        fs::create_dir_all(session.join("tmp")).unwrap();
        fs::create_dir_all(session.join(".internal/trash/0123")).unwrap();
        let name = "결과 #1, 최종.md";
        fs::write(session.join("artifacts/보고서").join(name), "a").unwrap();
        fs::write(session.join("artifacts/tab-previews/t.png"), "t").unwrap();
        fs::write(session.join("tmp/a.png"), "t").unwrap();
        fs::write(session.join(".internal/trash/0123/content"), "t").unwrap();
        fs::write(session.join("session.json"), "{}").unwrap();
        let path = format!("artifacts/보고서/{name}");
        let live = live_file(&session, &path).unwrap();
        assert_eq!(
            live,
            fs::canonicalize(session.join("artifacts/보고서").join(name)).unwrap()
        );
        for path in [
            "artifacts/보고서",
            "artifacts/보고서/missing.md",
            "artifacts/tab-previews/t.png",
            "tmp/a.png",
            ".internal/trash/0123/content",
            "session.json",
            "artifacts/../session.json",
        ] {
            assert_eq!(live_file(&session, path), None, "{path}");
        }
        // A session without `artifacts` has nothing to copy.
        let empty = base.path().join("sessions").join("s2");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(live_file(&empty, "artifacts/a.txt"), None);
    }
}
