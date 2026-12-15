//! Opens a local interactive console at a saved project's working directory.
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::Core;
use crate::agent_rt::session::{cwd_for, valid_id, PROJECTS_DIR};

const FOLDER_ERROR: &str = "프로젝트 작업 폴더를 열 수 없습니다.";

impl Core {
    pub(super) fn open_project_terminal(&self, project_id: &str) -> Result<(), String> {
        if !valid_id(project_id)
            || !self.workspace.projects.iter().any(|item| item.id == project_id)
        {
            return Err("프로젝트를 찾을 수 없습니다.".into());
        }
        let folder = project_directory(self.rt_runtime()?.account_root(), project_id)?;
        open_console(&folder)
    }
}

fn project_directory(account_root: &Path, project_id: &str) -> Result<PathBuf, String> {
    let failed = |_| String::from(FOLDER_ERROR);
    let root = account_root.canonicalize().map_err(failed)?;
    let projects = root.join(PROJECTS_DIR);
    // Reject a redirected projects folder before the shared helper can create a child in it.
    match projects.canonicalize() {
        Ok(actual) if actual == projects => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        _ => return Err(FOLDER_ERROR.into()),
    }
    let folder = cwd_for(&root, Some(project_id)).map_err(failed)?;
    let resolved = fs::canonicalize(&folder).map_err(failed)?;
    if resolved != folder || !resolved.is_dir() {
        return Err(FOLDER_ERROR.into());
    }
    // Keep the normal DOS form of the profile path for the shell prompt.
    Ok(account_root.join(PROJECTS_DIR).join(project_id))
}

#[cfg(all(windows, not(test)))]
fn open_console(folder: &Path) -> Result<(), String> {
    use std::ffi::OsString;
    use std::os::windows::{ffi::OsStringExt, process::CommandExt};
    use std::process::Command;
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;

    const LAUNCH_ERROR: &str = "Windows PowerShell 창을 열 수 없습니다.";
    let mut buffer = [0u16; 260];
    // SAFETY: the binding passes the length of the writable UTF-16 slice to Windows.
    let written = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if written == 0 || written >= buffer.len() {
        return Err(LAUNCH_ERROR.into());
    }
    let executable = PathBuf::from(OsString::from_wide(&buffer[..written]))
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    Command::new(executable)
        .args(["-NoLogo", "-NoProfile"])
        .current_dir(folder)
        .creation_flags(CREATE_NEW_CONSOLE.0)
        .spawn()
        .map(drop)
        .map_err(|_| LAUNCH_ERROR.into())
}

#[cfg(any(test, not(windows)))]
fn open_console(_: &Path) -> Result<(), String> {
    Err("이 환경에서는 Windows PowerShell 창을 열 수 없습니다.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    #[test]
    fn terminal_reuses_the_project_working_directory() {
        let root = TestDir::new();
        let path = project_directory(root.path(), "project-1").unwrap();
        assert_eq!(path, cwd_for(root.path(), Some("project-1")).unwrap());
        assert!(path.is_dir());
        assert!(project_directory(root.path(), "../outside").is_err());
    }
}
