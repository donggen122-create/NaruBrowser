//! Profile-local download folder settings.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use uuid::Uuid;

const SETTINGS_FILE: &str = "download-settings.json";
const VERSION: u32 = 1;
const MAX_SETTINGS_BYTES: usize = 4 * 1024;
// Leave one separator and at least 16 filename units within the native 240-unit limit.
pub(crate) const MAX_FOLDER_UNITS: usize = 223;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DownloadSettings {
    pub version: u32,
    pub default_folder: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ask_where_to_save: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Return the configured folder. Only a missing file returns None, allowing
/// the caller to use the profile's default folder. Errors leave the file intact.
pub fn load(profile: &Path) -> Result<Option<PathBuf>, String> {
    load_settings(profile).map(|opt| opt.map(|s| PathBuf::from(s.default_folder)))
}

/// Return the full configured download settings. Only a missing file returns None.
pub fn load_settings(profile: &Path) -> Result<Option<DownloadSettings>, String> {
    let path = profile.join(SETTINGS_FILE);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("다운로드 설정을 확인하지 못했습니다: {error}")),
    };
    if !metadata.is_file() {
        return Err("다운로드 설정이 일반 파일이 아닙니다. 원본을 보존합니다.".into());
    }
    if metadata.len() > MAX_SETTINGS_BYTES as u64 {
        return Err(settings_too_large());
    }

    let file =
        File::open(&path).map_err(|error| format!("다운로드 설정을 열지 못했습니다: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("다운로드 설정을 읽지 못했습니다: {error}"))?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(settings_too_large());
    }

    read_settings(&bytes).map(Some)
}

/// Atomically commit a normalized absolute Windows folder selected and checked
/// by the caller. Apply the setting in memory only after this returns Ok.
pub fn save(profile: &Path, default_folder: &Path) -> Result<(), String> {
    save_settings(profile, default_folder, false)
}

/// Atomically commit normalized download settings (folder and ask_where_to_save flag).
pub fn save_settings(
    profile: &Path,
    default_folder: &Path,
    ask_where_to_save: bool,
) -> Result<(), String> {
    let value = default_folder
        .to_str()
        .ok_or_else(|| "다운로드 설정의 폴더 경로를 문자열로 저장할 수 없습니다.".to_string())?;
    if value.len() > MAX_SETTINGS_BYTES {
        return Err(settings_too_large());
    }
    if !is_normalized_folder(value) {
        return Err(invalid_folder());
    }

    let settings = DownloadSettings {
        version: VERSION,
        default_folder: value.to_owned(),
        ask_where_to_save,
    };
    let bytes = serde_json::to_vec(&settings)
        .map_err(|_| "다운로드 설정을 직렬화하지 못했습니다.".to_string())?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(settings_too_large());
    }

    let target = profile.join(SETTINGS_FILE);
    let temporary = profile.join(format!("{SETTINGS_FILE}.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("임시 다운로드 설정을 만들지 못했습니다: {error}"))?;
    let written = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|_| replace_file(&temporary, &target)) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "다운로드 설정을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}"
        ));
    }

    Ok(())
}

fn read_settings(bytes: &[u8]) -> Result<DownloadSettings, String> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    // The derived visitor detects duplicate and unknown fields. Enter through
    // deserialize_map so serde cannot also accept the positional array form.
    let settings = deserializer
        .deserialize_map(SettingsObject)
        .map_err(parse_error)?;
    deserializer.end().map_err(parse_error)?;
    if settings.version != VERSION {
        return Err("지원하지 않는 다운로드 설정 버전입니다. 원본을 보존합니다.".into());
    }
    if !is_normalized_folder(&settings.default_folder) {
        return Err(invalid_folder());
    }
    Ok(settings)
}

struct SettingsObject;

impl<'de> Visitor<'de> for SettingsObject {
    type Value = DownloadSettings;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a download settings object")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        DownloadSettings::deserialize(MapAccessDeserializer::new(map))
    }
}

fn parse_error(error: serde_json::Error) -> String {
    // serde errors can include invalid values. Keep the folder out of logs.
    format!(
        "다운로드 설정 형식이 손상되었습니다 ({}:{}). 원본을 보존합니다.",
        error.line(),
        error.column()
    )
}

fn settings_too_large() -> String {
    "다운로드 설정 파일이 4 KiB 상한을 넘습니다. 원본을 보존합니다.".into()
}

fn invalid_folder() -> String {
    "다운로드 설정의 폴더 경로가 올바른 Windows 절대 경로가 아닙니다. 원본을 보존합니다.".into()
}

pub(crate) fn is_normalized_folder(value: &str) -> bool {
    // Check the spelling only, so unavailable drives or shares can remain set.
    if value.encode_utf16().count() > MAX_FOLDER_UNITS {
        return false;
    }
    let (components, minimum) = match value.as_bytes() {
        [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic() => {
            let rest = &value[3..];
            if rest.is_empty() {
                return true;
            }
            (rest, 1)
        }
        [b'\\', b'\\', ..] => (&value[2..], 2),
        _ => return false,
    };
    let components = components.strip_suffix('\\').unwrap_or(components);
    let mut count = 0;
    for part in components.split('\\') {
        if part.is_empty()
            || part.ends_with([' ', '.'])
            || is_reserved_filename(part)
            || part.chars().any(|character| {
                character.is_control()
                    || matches!(character, '<' | '>' | ':' | '"' | '/' | '|' | '?' | '*')
            })
        {
            return false;
        }
        count += 1;
    }
    count >= minimum
}

pub(crate) fn is_reserved_filename(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || numbered_device
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source[..source.len() - 1].contains(&0) || target[..target.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "download settings path contains NUL",
        ));
    }
    // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestProfile(PathBuf);

    impl TestProfile {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("naru-download-settings-test-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_a_missing_file_uses_the_default() {
        let profile = TestProfile::new();
        assert_eq!(load(&profile.0).unwrap(), None);
        let path = profile.0.join(SETTINGS_FILE);
        fs::create_dir(&path).unwrap();
        assert!(load(&profile.0).is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn commits_and_replaces_folder_without_probing_it() {
        let profile = TestProfile::new();
        let first = Path::new(r"Q:\없는 폴더\받은 파일");
        save(&profile.0, first).unwrap();
        assert_eq!(load(&profile.0).unwrap().as_deref(), Some(first));

        let second = Path::new(r"\\example\share\다운로드");
        save(&profile.0, second).unwrap();
        assert_eq!(load(&profile.0).unwrap().as_deref(), Some(second));
        let path = profile.0.join(SETTINGS_FILE);
        let bytes = fs::read(path).unwrap();
        let settings: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            settings,
            serde_json::json!({"version": 1, "default_folder": r"\\example\share\다운로드"})
        );
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn malformed_and_oversized_settings_stay_intact() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        let oversized = vec![b' '; MAX_SETTINGS_BYTES + 1];
        for original in [
            br#"[1,"C:\\Downloads"]"#.as_slice(),
            br#"{"version":1,"version":1,"default_folder":"C:\\Downloads"}"#,
            br#"{"version":1,"default_folder":"C:\\Downloads","default_folder":"C:\\Other"}"#,
            br#"{"version":1,"default_folder":"C:\\Downloads","extra":true}"#,
            br#"{"version":1}"#,
            br#"{"version":"1","default_folder":"C:\\Downloads"}"#,
            br#"{"version":1,"default_folder":null}"#,
            br#"{"version":2,"default_folder":"C:\\Downloads"}"#,
            br#"{"version":1,"default_folder":"C:\\..\\Downloads"}"#,
            br#"{"version":1,"default_folder":"C:\\Downloads"} {}"#,
            &[0xff],
            oversized.as_slice(),
        ] {
            fs::write(&path, original).unwrap();
            assert!(load(&profile.0).is_err());
            assert_eq!(fs::read(&path).unwrap(), original);
        }
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn invalid_or_oversized_paths_cannot_replace_the_previous_setting() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        save(&profile.0, Path::new(r"C:\")).unwrap();
        let original = fs::read(&path).unwrap();
        for invalid in [
            "",
            r"Downloads",
            r"C:Downloads",
            r"C:\.\Downloads",
            r"C:\Somewhere\..\Downloads",
            "C:/Downloads",
            r"C:\\Downloads",
            r"C:\Downloads:stream",
            r"\\server",
            r"\\?\C:\Downloads",
            r"\\.\C:\Downloads",
        ] {
            assert!(save(&profile.0, Path::new(invalid)).is_err(), "{invalid}");
        }
        let too_large = format!(r"C:\{}", "가".repeat(MAX_SETTINGS_BYTES / 2));
        assert!(save(&profile.0, Path::new(&too_large)).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn device_components_are_rejected_without_changing_settings() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        for device in [
            "CON", "con.txt", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$", "COM1",
            "com9.log", "LPT1", "lpt9.txt", "COM¹", "LPT²", "COM³", "CON .txt",
        ] {
            for folder in [
                format!(r"C:\Downloads\{device}"),
                format!(r"C:\{device}\Downloads"),
                format!(r"\\server\share\{device}"),
            ] {
                let original = serde_json::to_vec(&serde_json::json!({
                    "version": 1, "default_folder": folder,
                }))
                .unwrap();
                fs::write(&path, &original).unwrap();
                assert!(load(&profile.0).is_err(), "{folder}");
                assert!(save(&profile.0, Path::new(&folder)).is_err(), "{folder}");
                assert_eq!(fs::read(&path).unwrap(), original);
            }
        }
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn folder_length_limit_counts_utf16_units_and_preserves_invalid_input() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        for folder in [
            format!(r"C:\{}", "a".repeat(220)),
            format!(r"C:\{}", "가".repeat(220)),
            format!(r"C:\{}", "😀".repeat(110)),
            format!(r"\\server\share\{}", "a".repeat(208)),
        ] {
            assert_eq!(folder.encode_utf16().count(), 223);
            save(&profile.0, Path::new(&folder)).unwrap();
            assert_eq!(load(&profile.0).unwrap(), Some(PathBuf::from(&folder)));
            for suffix in ["a", "😀"] {
                let invalid = format!("{folder}{suffix}");
                let original = serde_json::to_vec(&serde_json::json!({
                    "version": 1, "default_folder": invalid,
                }))
                .unwrap();
                fs::write(&path, &original).unwrap();
                assert!(load(&profile.0).is_err());
                assert!(save(&profile.0, Path::new(&invalid)).is_err());
                assert_eq!(fs::read(&path).unwrap(), original);
            }
        }
    }

    #[test]
    fn ordinary_device_like_names_and_unc_roots_remain_valid() {
        for folder in [
            r"C:\",
            r"\\server\share",
            r"\\server\share\",
            r"Q:\Offline\CONSOLE",
            r"Q:\COM0\COM10\LPT0\LPT10",
            r"C:\Downloads\",
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "version": 1, "default_folder": folder,
            }))
            .unwrap();
            assert_eq!(read_folder(&bytes).unwrap(), PathBuf::from(folder));
        }
    }

    #[test]
    fn failed_replacement_preserves_the_destination_and_removes_the_temp() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        fs::create_dir(&path).unwrap();
        let marker = path.join("marker");
        fs::write(&marker, b"original").unwrap();
        assert!(save(&profile.0, Path::new(r"C:\Downloads")).is_err());
        assert_eq!(fs::read(marker).unwrap(), b"original");
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn read_only_setting_survives_replacement_failure() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        save(&profile.0, Path::new(r"C:\Downloads")).unwrap();
        let original = fs::read(&path).unwrap();
        let permissions = fs::metadata(&path).unwrap().permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&path, read_only).unwrap();

        let result = save(&profile.0, Path::new(r"D:\Downloads"));

        fs::set_permissions(&path, permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[cfg(test)]
    fn read_folder(bytes: &[u8]) -> Result<PathBuf, String> {
        read_settings(bytes).map(|s| PathBuf::from(s.default_folder))
    }

    /// Tests v1 JSON backward compatibility where ask_where_to_save was not present.
    #[test]
    fn v1_json_backward_compatibility() {
        let v1_json = br#"{"version":1,"default_folder":"C:\\Downloads"}"#;
        let settings = read_settings(v1_json).unwrap();
        assert_eq!(settings.version, 1);
        assert_eq!(settings.default_folder, r"C:\Downloads");
        assert!(!settings.ask_where_to_save, "default must be false for v1 JSON");
    }

    /// Round-trip test for save_settings and load_settings with ask_where_to_save = true.
    #[test]
    fn save_and_load_settings_roundtrip() {
        let profile = TestProfile::new();
        assert!(save_settings(&profile.0, Path::new(r"C:\CustomDownloads"), true).is_ok());

        let loaded = load_settings(&profile.0).unwrap().unwrap();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.default_folder, r"C:\CustomDownloads");
        assert!(loaded.ask_where_to_save);

        // Standard load() also returns the folder PathBuf
        let folder = load(&profile.0).unwrap().unwrap();
        assert_eq!(folder, PathBuf::from(r"C:\CustomDownloads"));
    }

    /// BC-S3-03: Boundary condition for UTF-16 units limit (223 vs 224).
    #[test]
    fn bc_s3_03_folder_unit_limit_boundary() {
        let profile = TestProfile::new();

        // "C:\" has 3 UTF-16 code units.
        // Adding 220 chars makes exactly 223 units (MAX_FOLDER_UNITS).
        let name_220 = "a".repeat(220);
        let folder_223 = format!(r"C:\{name_220}");
        assert_eq!(folder_223.encode_utf16().count(), 223);
        assert!(is_normalized_folder(&folder_223));
        assert!(save_settings(&profile.0, Path::new(&folder_223), true).is_ok());

        // Adding 221 chars makes 224 units, which exceeds MAX_FOLDER_UNITS.
        let name_221 = "a".repeat(221);
        let folder_224 = format!(r"C:\{name_221}");
        assert_eq!(folder_224.encode_utf16().count(), 224);
        assert!(!is_normalized_folder(&folder_224));
        assert!(save_settings(&profile.0, Path::new(&folder_224), false).is_err());
    }
}
