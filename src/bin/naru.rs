//! Launch the checkout's CEF bundle with the same defaults as Start-Naru.cmd.

use std::process::ExitCode;

#[cfg(any(windows, test))]
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(any(windows, test))]
const PROTECTED_PROFILE_MARKER: &[u8] = b"programdata-v1";

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum ProfileStorage {
    Checkout,
    LocalAppData,
    ProgramData,
}

#[cfg(any(windows, test))]
fn read_profile_storage(path: &Path) -> io::Result<ProfileStorage> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ProfileStorage::Checkout)
        }
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    if !metadata.is_file() || metadata.len() > PROTECTED_PROFILE_MARKER.len() as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut contents = Vec::new();
    File::open(path)?
        .take(PROTECTED_PROFILE_MARKER.len() as u64 + 1)
        .read_to_end(&mut contents)?;
    match contents.as_slice() {
        [] => Ok(ProfileStorage::LocalAppData),
        PROTECTED_PROFILE_MARKER => Ok(ProfileStorage::ProgramData),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[cfg(windows)]
fn development_data_root(root: &Path, storage: ProfileStorage) -> Result<PathBuf, String> {
    use std::{
        os::windows::{ffi::OsStringExt, process::CommandExt},
        process::Stdio,
    };
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    if storage == ProfileStorage::LocalAppData {
        let local = naru_browser::profile_family::local_app_data()
            .ok_or("사용자 데이터 폴더를 확인할 수 없습니다.")?;
        return Ok(local.join("NaruBrowserDevelopment").join("workspace-data"));
    }
    debug_assert_eq!(storage, ProfileStorage::ProgramData);
    const FAILED: &str = "보호된 개발 프로필 경로를 확인할 수 없습니다.";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut buffer = [0u16; 260];
    let written = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if written == 0 || written >= buffer.len() {
        return Err(FAILED.into());
    }
    let shell = PathBuf::from(OsString::from_wide(&buffer[..written]))
        .join("WindowsPowerShell/v1.0/powershell.exe");
    let output = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "RemoteSigned",
            "-File",
        ])
        .arg(root.join("scripts/DevelopmentProfile.ps1"))
        .arg("-ResolveProtectedRoot")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{FAILED} {error}"))?;
    if !output.status.success() {
        return Err(FAILED.into());
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| FAILED)?;
    let path = text.trim_end_matches(['\r', '\n']);
    let data = PathBuf::from(path);
    if path.contains(['\r', '\n']) || !data.is_absolute() {
        return Err(FAILED.into());
    }
    Ok(data)
}

#[cfg(any(windows, test))]
fn shared_profile_gate(folder: &Path) -> io::Result<File> {
    let path = folder.join("ntfs-profiles.lock");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
        options.share_mode(FILE_SHARE_READ.0);
    }
    match options.open(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => drop(file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            options.open(path)
        }
        result => result,
    }
}

#[cfg(any(windows, test))]
fn cef_command(
    root: &Path,
    args: &[OsString],
    data_root: impl FnOnce(ProfileStorage) -> Result<PathBuf, String>,
) -> Result<(Command, Vec<File>), String> {
    let bundle = root.join("app").join("naru");
    let bootstrap = bundle.join("naru-cef.exe");
    if !bootstrap.is_file() {
        return Err(format!(
            "CEF 번들의 실행 파일을 찾지 못했습니다: {}\n\
             저장소에서 cef-host\\tools\\build.ps1 -Release를 실행한 뒤 \
             cef-host\\bundle.ps1 -Profile release -Output app\\naru로 번들을 준비하세요.",
            bootstrap.display()
        ));
    }

    let temp = root.join(".tools").join("temp");
    let mut command = Command::new(bootstrap);
    command
        .current_dir(bundle)
        .env("TEMP", &temp)
        .env("TMP", temp);

    let custom_profile = args
        .iter()
        .any(|arg| arg == "--profile" || arg.as_encoded_bytes().starts_with(b"--profile="));
    let mut gates = Vec::new();
    if !custom_profile {
        let tools = root.join(".tools");
        fs::create_dir_all(&tools)
            .map_err(|error| format!("개발 프로필을 열 수 없습니다. {error}"))?;
        let lock_error = |error| format!("개발 프로필을 잠글 수 없습니다. {error}");
        gates.push(shared_profile_gate(&tools).map_err(lock_error)?);
        if tools.join("ntfs-profiles-switching").exists() {
            return Err("개발 프로필 이전이 진행 중입니다.".into());
        }
        let storage = read_profile_storage(&tools.join("ntfs-profiles-v1"))
            .map_err(|error| format!("개발 프로필 선택을 읽을 수 없습니다. {error}"))?;
        let data = if storage != ProfileStorage::Checkout {
            let dir = data_root(storage)?;
            gates.push(shared_profile_gate(&dir).map_err(lock_error)?);
            if ["profile", "profile-cef", "profile-preview"]
                .iter()
                .any(|name| !dir.join(name).is_dir())
            {
                return Err("이전한 개발 프로필을 찾지 못했습니다.".into());
            }
            dir
        } else {
            root.to_owned()
        };
        let mut profile = OsString::from("--profile=");
        profile.push(data.join("profile-cef"));
        command.arg(profile);

        let classic_profile = data.join("profile");
        let custom_import = args
            .iter()
            .any(|arg| arg.as_encoded_bytes().starts_with(b"--naru-import-from="));
        if !custom_import && classic_profile.join("session.json").exists() {
            let mut import = OsString::from("--naru-import-from=");
            import.push(classic_profile);
            command.arg(import);
        }
    }

    command.args(args);
    Ok((command, gates))
}

#[cfg(windows)]
fn launch() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (mut command, _gates) =
        cef_command(root, &args, |storage| development_data_root(root, storage))?;
    let temp = root.join(".tools").join("temp");
    std::fs::create_dir_all(&temp).map_err(|error| format!("{}: {error}", temp.display()))?;
    command
        .spawn()
        .map(drop)
        .map_err(|error| format!("CEF 번들을 시작하지 못했습니다: {error}"))
}

#[cfg(not(windows))]
fn launch() -> Result<(), String> {
    Err("나루 브라우저의 CEF 번들은 Windows에서 실행할 수 있습니다.".into())
}

fn main() -> ExitCode {
    match launch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    fn no_migration(_: ProfileStorage) -> Result<PathBuf, String> {
        panic!("the checkout profile should stay selected")
    }

    struct Checkout(PathBuf);

    impl Checkout {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("naru launcher {}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn stage_bundle(&self) -> PathBuf {
            let bundle = self.0.join("app").join("naru");
            fs::create_dir_all(&bundle).unwrap();
            fs::write(bundle.join("naru-cef.exe"), []).unwrap();
            bundle
        }

        fn stage_classic_profile(&self) -> PathBuf {
            let classic = self.0.join("profile");
            fs::create_dir(&classic).unwrap();
            fs::write(classic.join("session.json"), []).unwrap();
            classic
        }
    }

    impl Drop for Checkout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn checkout_defaults_and_literal_arguments_reach_the_cef_bootstrap() {
        let checkout = Checkout::new();
        let bundle = checkout.stage_bundle();
        let url = OsString::from("--url=https://example.test/한?foo=%PATH%&bar=\"x\"^!");
        let profile = format!("--profile={}", checkout.0.join("profile-cef").display());
        let (command, _gates) =
            cef_command(&checkout.0, std::slice::from_ref(&url), no_migration).unwrap();
        assert_eq!(
            command.get_program(),
            bundle.join("naru-cef.exe").as_os_str()
        );
        assert_eq!(command.get_current_dir(), Some(bundle.as_path()));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, [profile.as_str(), url.to_str().unwrap()]);

        let classic = checkout.stage_classic_profile();
        let import = format!("--naru-import-from={}", classic.display());
        let (command, _gates) =
            cef_command(&checkout.0, std::slice::from_ref(&url), no_migration).unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [profile.as_str(), import.as_str(), url.to_str().unwrap()]
        );
    }

    #[test]
    fn explicit_launch_flags_do_not_add_duplicate_profiles_or_copy_classic_data() {
        let checkout = Checkout::new();
        checkout.stage_bundle();
        checkout.stage_classic_profile();
        for flags in [vec!["--profile=sandbox"], vec!["--profile", "sandbox"]] {
            let input = flags
                .iter()
                .copied()
                .map(OsString::from)
                .collect::<Vec<_>>();
            let (command, _gates) = cef_command(&checkout.0, &input, no_migration).unwrap();
            assert_eq!(command.get_args().collect::<Vec<_>>(), flags);
        }

        let import = "--naru-import-from=explicit source";
        let (command, _gates) = cef_command(&checkout.0, &[import.into()], no_migration).unwrap();
        let profile = format!("--profile={}", checkout.0.join("profile-cef").display());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [profile.as_str(), import]
        );
    }

    #[test]
    fn missing_bundle_has_a_message_and_creates_no_checkout_files() {
        let checkout = Checkout::new();
        let error = cef_command(&checkout.0, &[], no_migration).unwrap_err();
        assert!(error.contains("naru-cef.exe"));
        assert!(error.contains("bundle.ps1"));
        assert_eq!(fs::read_dir(&checkout.0).unwrap().count(), 0);
    }

    #[test]
    #[cfg(windows)]
    fn migrated_defaults_use_one_root_while_holding_both_launch_gates() {
        use std::os::windows::fs::OpenOptionsExt;

        let checkout = Checkout::new();
        checkout.stage_bundle();
        checkout.stage_classic_profile();
        let tools = checkout.0.join(".tools");
        fs::create_dir(&tools).unwrap();
        let flag = tools.join("ntfs-profiles-v1");
        fs::write(&flag, []).unwrap();
        let local = Checkout::new();
        let data = local
            .0
            .join("NaruBrowserDevelopment")
            .join("workspace-data");
        for name in ["profile", "profile-cef", "profile-preview"] {
            fs::create_dir_all(data.join(name)).unwrap();
        }
        fs::write(data.join("profile/session.json"), []).unwrap();
        let local_data = |storage| {
            assert_eq!(storage, ProfileStorage::LocalAppData);
            Ok(data.clone())
        };
        let (command, gates) = cef_command(&checkout.0, &[], local_data).unwrap();
        let profile = format!("--profile={}", data.join("profile-cef").display());
        let import = format!("--naru-import-from={}", data.join("profile").display());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [profile.as_str(), import.as_str()]
        );

        let exclusive = |folder: &Path| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(folder.join("ntfs-profiles.lock"))
        };
        assert!(exclusive(&tools).is_err());
        assert!(exclusive(&data).is_err());
        assert!(cef_command(&checkout.0, &[], local_data).is_ok());
        drop(gates);
        let switching = exclusive(&data).unwrap();
        assert!(cef_command(&checkout.0, &[], local_data).is_err());
        drop(switching);
        fs::write(&flag, PROTECTED_PROFILE_MARKER).unwrap();
        let protected_data = |storage| {
            assert_eq!(storage, ProfileStorage::ProgramData);
            Ok(data.clone())
        };
        assert!(cef_command(&checkout.0, &[], protected_data).is_ok());
        fs::remove_dir(data.join("profile-preview")).unwrap();
        assert!(cef_command(&checkout.0, &[], protected_data).is_err());
        fs::write(&flag, b"unknown").unwrap();
        assert!(cef_command(&checkout.0, &[], no_migration).is_err());
    }
}
