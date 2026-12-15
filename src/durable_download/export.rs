//! 사용자가 시작한 다운로드를 "폴더에 저장"으로 내보낸다.
//!
//! 원본(BITS 스테이징 파일)은 그대로 두고, 선택 폴더 안의 고유한 임시 하위
//! 디렉터리에 최종 파일명으로 스트림 복사한 뒤 OS 첨부 파일 검사(MOTW)를
//! 거쳐 같은 볼륨에서 덮어쓰기 없이 이름을 바꾼다. 파일은 실행하지 않는다.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, Prefix};

use windows::core::PCWSTR;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{AttachmentServices, IAttachmentExecute};

const REPARSE_POINT: u32 = 0x400;

/// 스테이징 파일을 `folder` 아래 `name`으로 저장한다. `owner`는 호출 창 핸들이며
/// 현재는 UI 없는 `Save`만 쓰므로 사용하지 않는다.
pub fn save_to_folder(
    source: &Path,
    folder: &Path,
    name: &str,
    original_origin: &str,
    _owner: isize,
) -> Result<(), String> {
    check_name(name)?;
    check_plain_dir(folder, "저장 폴더")?;
    let src_meta =
        fs::symlink_metadata(source).map_err(|_| "원본 파일을 열 수 없습니다.".to_string())?;
    if !src_meta.is_file() || src_meta.file_attributes() & REPARSE_POINT != 0 {
        return Err("원본 파일이 올바르지 않습니다.".into());
    }
    let pinned = folder
        .canonicalize()
        .map_err(|_| "저장 폴더를 확인하지 못했습니다.")?;
    let _parent = crate::agent_rt::browser::hold_session_directories(&pinned, &pinned)
        .map_err(|_| "저장 폴더가 바뀌었습니다.")?;
    let target = folder.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err("같은 이름의 파일이 이미 있습니다.".into());
    }

    // 정확히 이 호출이 만든 디렉터리와 파일만 정리한다. 재귀 삭제는 하지 않는다.
    let dir = folder.join(format!(".naru-export-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&dir).map_err(|_| "저장 폴더에 임시 폴더를 만들 수 없습니다.".to_string())?;
    let staged = dir.join(name);
    let result = (|| {
        let pinned_dir = pinned.join(dir.file_name().ok_or("임시 폴더 이름이 없습니다.")?);
        let _held = crate::agent_rt::browser::hold_session_directories(&pinned, &pinned_dir)
            .map_err(|_| "임시 폴더가 바뀌었습니다.")?;
        stage_and_publish(source, &staged, &target, name, original_origin)
    })();
    let _ = fs::remove_dir(&dir);
    result
}

fn stage_and_publish(
    source: &Path,
    staged: &Path,
    target: &Path,
    name: &str,
    origin: &str,
) -> Result<(), String> {
    let mut input = crate::agent_rt::browser::open_session_file(source)
        .map_err(|_| "원본 파일을 열 수 없습니다.".to_string())?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)
        .map_err(|_| "저장 폴더에 파일을 만들 수 없습니다.".to_string())?;
    let result = (|| {
        io::copy(&mut input, &mut output).map_err(|_| "파일을 복사하지 못했습니다.".to_string())?;
        output
            .sync_all()
            .map_err(|_| "파일을 디스크에 기록하지 못했습니다.".to_string())?;
        drop(output);
        attachment_check(staged, name, origin)?;
        move_no_replace(staged, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(staged);
    }
    result
}

/// Windows 첨부 파일 서비스: Mark of the Web 기록과 정책 검사. 차단되면 오류.
fn attachment_check(path: &Path, name: &str, origin: &str) -> Result<(), String> {
    let blocked = || "Windows 보안 검사에서 이 파일의 저장을 허용하지 않았습니다.".to_string();
    // S_OK/S_FALSE일 때만 짝을 맞춰 해제한다(이미 다른 모드면 그대로 사용).
    let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let outcome = (|| unsafe {
        let exec: IAttachmentExecute =
            CoCreateInstance(&AttachmentServices, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| blocked())?;
        let (path, name) = (wide(path.as_os_str()), wide(OsStr::new(name)));
        exec.SetLocalPath(PCWSTR(path.as_ptr()))
            .map_err(|_| blocked())?;
        exec.SetFileName(PCWSTR(name.as_ptr()))
            .map_err(|_| blocked())?;
        if !origin.is_empty() {
            let origin = wide(OsStr::new(origin));
            exec.SetSource(PCWSTR(origin.as_ptr()))
                .map_err(|_| blocked())?;
        }
        exec.Save().map_err(|_| blocked())
    })();
    if inited {
        unsafe { CoUninitialize() };
    }
    outcome
}

/// 같은 볼륨 이름 바꾸기. `fs::rename`은 대상을 덮어쓰므로 플래그 0의 MoveFileExW를 쓴다.
fn move_no_replace(from: &Path, to: &Path) -> Result<(), String> {
    crate::ai_workspace::move_new(from, to).map_err(|_| {
        "파일을 최종 위치로 옮기지 못했습니다. 같은 이름의 파일이 있는지 확인하세요.".to_string()
    })
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// 드라이브 문자 경로의 실제 디렉터리만 허용한다(UNC, 장치 경로, 링크 제외).
fn check_plain_dir(path: &Path, label: &str) -> Result<(), String> {
    let mut parts = path.components();
    let disk = matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && matches!(parts.next(), Some(Component::RootDir));
    let plain = !path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    match fs::symlink_metadata(path) {
        Ok(m) if disk && plain && m.is_dir() && m.file_attributes() & REPARSE_POINT == 0 => Ok(()),
        _ => Err(format!("{label}가 올바른 로컬 폴더가 아닙니다.")),
    }
}

/// 단순한 Windows 파일 이름만 허용한다(경로 구분자, ADS, 예약 장치 이름 거부).
fn check_name(name: &str) -> Result<(), String> {
    let bad = name.is_empty()
        || name.encode_utf16().count() > 200
        || name.ends_with(['.', ' '])
        || name.starts_with(' ')
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c));
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit() && c != '0'));
    if bad || device {
        return Err("사용할 수 없는 파일 이름입니다.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_names() {
        for n in [
            "",
            "a/b",
            "a\\b",
            "a:b",
            "x.txt:zone",
            "con",
            "NUL.txt",
            "com1",
            "a.",
            "a ",
            "a?b",
            "..",
            ".",
        ] {
            assert!(check_name(n).is_err(), "{n}");
        }
        for n in ["보고서.pdf", "a b.tar.gz", "console.txt", "com0"] {
            assert!(check_name(n).is_ok(), "{n}");
        }
    }

    #[test]
    fn move_never_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!(
            "naru-export-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, b"new").unwrap();
        fs::write(&b, b"old").unwrap();
        assert!(move_no_replace(&a, &b).is_err());
        assert_eq!(fs::read(&b).unwrap(), b"old");
        fs::remove_file(&a).unwrap();
        fs::remove_file(&b).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}
