//! Media codec capability diagnostics, opt-in Widevine CDM discovery, and Auto-PiP preferences (`Phase 2 P2-2`).
//!
//! Security & licensing invariants:
//! - NEVER bundles or downloads proprietary Widevine CDM binaries or proprietary decoders.
//! - Discovers/validates ONLY opt-in user-supplied local CDM packages using anti-reparse regular-file
//!   checks and bounded manifest JSON parsing.
//! - OS decoder files alone cannot establish codec or hardware support in a running browser.

use crate::channels::is_bidi_or_format_char;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MEDIA_PREFS_FILE: &str = "media-prefs.json";
pub const WIDEVINE_DIR_NAME: &str = "widevine";
pub const SCHEMA_VERSION: u8 = 1;
pub const MAX_MEDIA_PREFS_BYTES: usize = 32 * 1024;
pub const MAX_CDM_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_REQUEST_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaPreferences {
    #[serde(default = "default_schema_version")]
    pub version: u8,
    #[serde(default = "default_true")]
    pub auto_pip_enabled: bool,
    #[serde(default = "default_true")]
    pub hardware_video_decode: bool,
    #[serde(default)]
    pub widevine_opt_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widevine_custom_dir: Option<String>,
}

const fn default_schema_version() -> u8 {
    SCHEMA_VERSION
}
const fn default_true() -> bool {
    true
}

impl Default for MediaPreferences {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            auto_pip_enabled: true,
            hardware_video_decode: true,
            widevine_opt_in: false,
            widevine_custom_dir: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecStatus {
    PlaybackTestRequired,
    SoftwareBuiltin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodecProbeItem {
    pub codec: &'static str,
    pub container_hint: &'static str,
    pub status: CodecStatus,
    /// None when only the user preference is known, not the actual decoder.
    pub hardware_accelerated: Option<bool>,
    pub detail: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WidevineStatus {
    DisabledOptInRequired {
        expected_folder_hint: String,
    },
    NotInstalled {
        expected_folder_hint: String,
    },
    InvalidPackage {
        reason: String,
    },
    Ready {
        version: String,
        interface_version: String,
        source: &'static str,
    },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum MediaPrefsRequest {
    #[serde(alias = "status")]
    Get {},
    Update {
        #[serde(default)]
        auto_pip_enabled: Option<bool>,
        #[serde(default)]
        hardware_video_decode: Option<bool>,
        #[serde(default)]
        widevine_opt_in: Option<bool>,
        #[serde(default)]
        widevine_custom_dir: Option<String>,
    },
}

fn profile_lock(profile_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = fs::canonicalize(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf());
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && !is_bidi_or_format_char(c))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn has_reparse_flag(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT_FLAG: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_FLAG) != 0 {
            return true;
        }
    }
    false
}

fn read_regular_bounded(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("파일 메타 확인 실패: {e}")),
    };
    if !meta.is_file() || has_reparse_flag(&meta) || meta.len() > max_bytes as u64 {
        return Err("심볼릭 링크·크기 초과 또는 비정상 파일입니다.".to_string());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(path).map_err(|e| format!("파일 열기 실패: {e}"))?;
    let fmeta = file.metadata().map_err(|e| format!("열린 파일 확인 실패: {e}"))?;
    if !fmeta.is_file() || has_reparse_flag(&fmeta) || fmeta.len() > max_bytes as u64 {
        return Err("열린 파일 보안 검증에 실패했습니다.".to_string());
    }
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("파일 읽기 실패: {e}"))?;
    if buf.len() > max_bytes {
        return Err("파일 바이트 수가 상한을 초과했습니다.".to_string());
    }
    Ok(Some(buf))
}

fn validate_local_widevine_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 260 || trimmed.chars().any(char::is_control) {
        return Err("Widevine CDM 경로 형식이 올바르지 않습니다.".to_string());
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("네트워크(UNC) 또는 디바이스 경로는 허용되지 않습니다.".to_string());
    }
    let path = Path::new(trimmed);
    let mut comps = path.components();
    let has_disk_prefix = matches!(
        comps.next(),
        Some(std::path::Component::Prefix(p))
            if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    );
    let has_root_dir = matches!(comps.next(), Some(std::path::Component::RootDir));
    if !has_disk_prefix || !has_root_dir {
        return Err("로컬 드라이브 절대 경로만 Widevine CDM 경로로 지정할 수 있습니다.".to_string());
    }
    if let Some((_, rest)) = trimmed.split_once(':') {
        if rest.contains(':') {
            return Err("NTFS 대체 데이터 스트림(:) 경로는 허용되지 않습니다.".to_string());
        }
    }
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err("상위 경로(..) 이동은 허용되지 않습니다.".to_string());
        }
    }
    Ok(path.to_path_buf())
}

/// A build-level hint, never a claim that a particular stream decoded.
/// In particular the presence of Media Foundation does not add H.264 to CEF.
pub fn probe_media_codecs(hw_decode_enabled: bool) -> Vec<CodecProbeItem> {
    let video_acceleration = (!hw_decode_enabled).then_some(false);
    let mut items = Vec::with_capacity(4);
    for (codec, container_hint, is_video) in [
        ("H.264 / AVC", "MP4 / HLS / WebRTC", true),
        ("HEVC / H.265", "MP4 / 4K", true),
        ("AAC", "MP4 / M4A / HLS", false),
    ] {
        items.push(CodecProbeItem {
            codec,
            container_hint,
            status: CodecStatus::PlaybackTestRequired,
            hardware_accelerated: if is_video { video_acceleration } else { Some(false) },
            detail: if cfg!(windows) {
                "재생되지 않으면 도구 더보기에서 탭 영상 모드를 켜세요."
            } else {
                "현재 브라우저와 운영체제에서 실제 재생 확인이 필요합니다."
            },
        });
    }
    items.push(CodecProbeItem {
        codec: "VP9 / AV1",
        container_hint: "WebM / YouTube",
        status: CodecStatus::SoftwareBuiltin,
        hardware_accelerated: video_acceleration,
        detail: "Chromium 기본 디코더입니다. 하드웨어 가속 여부는 기기와 영상에 따라 다릅니다.",
    });
    items
}

/// Discovers and validates an opt-in local Widevine CDM directory (`widevinecdm.dll` + `manifest.json`)
/// without bundling or downloading any external binary.
pub fn probe_widevine_cdm(profile_dir: &Path, prefs: &MediaPreferences) -> WidevineStatus {
    let default_dir = profile_dir.join("naru").join(WIDEVINE_DIR_NAME);
    let hint = format!("<profile>/naru/{WIDEVINE_DIR_NAME}/widevinecdm.dll");
    if !prefs.widevine_opt_in {
        return WidevineStatus::DisabledOptInRequired {
            expected_folder_hint: hint,
        };
    }
    let (candidate_dir, source_label) = match prefs.widevine_custom_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => match validate_local_widevine_dir(raw) {
            Ok(dir) => (dir, "custom_local_dir"),
            Err(reason) => return WidevineStatus::InvalidPackage { reason },
        },
        _ => (default_dir, "profile_naru_widevine"),
    };
    let Ok(dir_meta) = fs::symlink_metadata(&candidate_dir) else {
        return WidevineStatus::NotInstalled {
            expected_folder_hint: hint,
        };
    };
    if !dir_meta.is_dir() || has_reparse_flag(&dir_meta) {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine 폴더가 일반 디렉터리가 아니거나 심볼릭 링크입니다.".to_string(),
        };
    }

    let cdm_bin = candidate_dir.join("widevinecdm.dll");
    let Ok(bin_meta) = fs::symlink_metadata(&cdm_bin) else {
        return WidevineStatus::NotInstalled {
            expected_folder_hint: hint,
        };
    };
    if !bin_meta.is_file() || has_reparse_flag(&bin_meta) || bin_meta.len() < 64 {
        return WidevineStatus::InvalidPackage {
            reason: "widevinecdm.dll이 일반 실행 라이브러리가 아니거나 손상되었습니다.".to_string(),
        };
    }

    let manifest_path = candidate_dir.join("manifest.json");
    let raw_manifest = match read_regular_bounded(&manifest_path, MAX_CDM_MANIFEST_BYTES) {
        Ok(Some(b)) => b,
        Ok(None) => {
            return WidevineStatus::InvalidPackage {
                reason: "Widevine manifest.json 파일이 없습니다.".to_string(),
            }
        }
        Err(e) => return WidevineStatus::InvalidPackage { reason: e },
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&raw_manifest) else {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine manifest.json JSON 파싱에 실패했습니다.".to_string(),
        };
    };
    let Some(obj) = parsed.as_object() else {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine manifest.json 루트가 객체가 아닙니다.".to_string(),
        };
    };
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 32))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.'));
    let Some(version) = version else {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine manifest.json version 필드가 올바르지 않습니다.".to_string(),
        };
    };
    let iface = obj
        .get("x-cdm-interface-versions")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 16))
        .unwrap_or_else(|| "unknown".to_string());

    WidevineStatus::Ready {
        version,
        interface_version: iface,
        source: source_label,
    }
}

/// Stages (on opt-in) or cleans up (on opt-out) the local Widevine CDM files into Chromium's
/// `<profile_dir>/WidevineCdm/<version>/_platform_specific/win_x64/` component layout.
///
/// Note: CEF 156 Alloy does not expose `CefRegisterWidevineCdm`; actual EME playback still depends
/// on Chromium's component installer accepting the signed CDM package in a Widevine-enabled build.
pub fn prepare_widevine_runtime_dir(
    profile_dir: &Path,
    prefs: &MediaPreferences,
) -> WidevineStatus {
    let stage_root = profile_dir.join("WidevineCdm");
    let marker = stage_root.join(".naru-staged");
    if !prefs.widevine_opt_in {
        if let (Ok(root_meta), Ok(marker_meta)) =
            (fs::symlink_metadata(&stage_root), fs::symlink_metadata(&marker))
        {
            if root_meta.is_dir() && !has_reparse_flag(&root_meta) && !has_reparse_flag(&marker_meta)
            {
                let _ = fs::remove_dir_all(&stage_root);
            }
        }
        return probe_widevine_cdm(profile_dir, prefs);
    }

    let status = probe_widevine_cdm(profile_dir, prefs);
    let WidevineStatus::Ready { ref version, .. } = status else {
        return status;
    };
    if !version
        .split('.')
        .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
    {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine 버전 형식이 올바르지 않습니다.".to_string(),
        };
    }

    let src_dir = match prefs.widevine_custom_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => match validate_local_widevine_dir(raw) {
            Ok(d) => d,
            Err(reason) => return WidevineStatus::InvalidPackage { reason },
        },
        _ => profile_dir.join("naru").join(WIDEVINE_DIR_NAME),
    };
    if let Ok(meta) = fs::symlink_metadata(&stage_root) {
        if !meta.is_dir() || has_reparse_flag(&meta) {
            return WidevineStatus::InvalidPackage {
                reason: "프로필 WidevineCdm 폴더가 안전하지 않습니다.".to_string(),
            };
        }
    }
    let version_dir = stage_root.join(version);
    let platform_dir = version_dir.join("_platform_specific").join("win_x64");
    if let Err(err) = fs::create_dir_all(&platform_dir) {
        return WidevineStatus::InvalidPackage {
            reason: format!("Widevine 런타임 스테이징 폴더 생성 실패: {err}"),
        };
    }
    let src_manifest = src_dir.join("manifest.json");
    let src_dll = src_dir.join("widevinecdm.dll");
    let Ok(m_meta) = fs::symlink_metadata(&src_manifest) else {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine manifest.json을 찾을 수 없습니다.".to_string(),
        };
    };
    let Ok(d_meta) = fs::symlink_metadata(&src_dll) else {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine widevinecdm.dll을 찾을 수 없습니다.".to_string(),
        };
    };
    if !m_meta.is_file() || has_reparse_flag(&m_meta) || !d_meta.is_file() || has_reparse_flag(&d_meta)
    {
        return WidevineStatus::InvalidPackage {
            reason: "Widevine 파일에 심볼릭 링크/리파스 포인트가 포함되었습니다.".to_string(),
        };
    }
    if let Err(err) = fs::copy(&src_manifest, version_dir.join("manifest.json")) {
        return WidevineStatus::InvalidPackage {
            reason: format!("Widevine manifest.json 스테이징 실패: {err}"),
        };
    }
    if let Err(err) = fs::copy(&src_dll, platform_dir.join("widevinecdm.dll")) {
        return WidevineStatus::InvalidPackage {
            reason: format!("widevinecdm.dll 스테이징 실패: {err}"),
        };
    }
    let src_sig = src_dir.join("widevinecdm.dll.sig");
    if let Ok(sig_meta) = fs::symlink_metadata(&src_sig) {
        if sig_meta.is_file() && !has_reparse_flag(&sig_meta) {
            let _ = fs::copy(&src_sig, platform_dir.join("widevinecdm.dll.sig"));
        }
    }
    let _ = fs::write(&marker, version.as_bytes());
    status
}

pub fn load_prefs(profile_dir: &Path) -> Result<MediaPreferences, String> {
    let lock = profile_lock(profile_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    load_prefs_unlocked(profile_dir)
}

fn load_prefs_unlocked(profile_dir: &Path) -> Result<MediaPreferences, String> {
    let path = profile_dir.join("naru").join(MEDIA_PREFS_FILE);
    let Some(bytes) = read_regular_bounded(&path, MAX_MEDIA_PREFS_BYTES)? else {
        return Ok(MediaPreferences::default());
    };
    let prefs: MediaPreferences = serde_json::from_slice(&bytes)
        .map_err(|err| format!("미디어 설정 파싱 실패: {err}"))?;
    if prefs.version != SCHEMA_VERSION {
        return Err("지원되지 않는 미디어 설정 버전입니다.".to_string());
    }
    Ok(prefs)
}

fn save_prefs_unlocked(profile_dir: &Path, prefs: &MediaPreferences) -> Result<(), String> {
    let serialized =
        serde_json::to_vec_pretty(prefs).map_err(|e| format!("미디어 설정 직렬화 실패: {e}"))?;
    if serialized.len() > MAX_MEDIA_PREFS_BYTES {
        return Err("미디어 설정 크기가 상한을 초과했습니다.".to_string());
    }
    let naru_dir = profile_dir.join("naru");
    #[cfg(windows)]
    {
        let held = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("미디어 저장소 보안 초기화 실패: {e}"))?;
        let tmp_name = format!("{MEDIA_PREFS_FILE}.tmp-{}", unix_ms());
        let mut tmp = held
            .open_private_file(&tmp_name, true)
            .map_err(|e| format!("임시 미디어 설정 생성 실패: {e}"))?;
        tmp.write_all(&serialized)
            .and_then(|_| tmp.sync_all())
            .map_err(|e| format!("임시 미디어 설정 기록 실패: {e}"))?;
        drop(tmp);
        let from = held.path().join(&tmp_name);
        let to = held.path().join(MEDIA_PREFS_FILE);
        fs::rename(&from, &to).map_err(|e| {
            let _ = fs::remove_file(&from);
            format!("미디어 설정 교체 실패: {e}")
        })?;
        drop(held);
    }
    #[cfg(not(windows))]
    {
        fs::create_dir_all(&naru_dir).map_err(|e| format!("미디어 저장소 생성 실패: {e}"))?;
        let tmp_path = naru_dir.join(format!("{MEDIA_PREFS_FILE}.tmp-{}", unix_ms()));
        let mut f = fs::File::create(&tmp_path).map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        f.write_all(&serialized)
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("임시 파일 쓰기 실패: {e}"))?;
        fs::rename(&tmp_path, naru_dir.join(MEDIA_PREFS_FILE))
            .map_err(|e| format!("파일 교체 실패: {e}"))?;
    }
    Ok(())
}

pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err("미디어 설정 요청이 너무 큽니다.".to_string());
    }
    let req: MediaPrefsRequest =
        serde_json::from_slice(body).map_err(|e| format!("미디어 설정 요청 오류: {e}"))?;
    let lock = profile_lock(profile_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut prefs = load_prefs_unlocked(profile_dir)?;

    if let MediaPrefsRequest::Update {
        auto_pip_enabled,
        hardware_video_decode,
        widevine_opt_in,
        widevine_custom_dir,
    } = req
    {
        if let Some(v) = auto_pip_enabled {
            prefs.auto_pip_enabled = v;
        }
        if let Some(v) = hardware_video_decode {
            prefs.hardware_video_decode = v;
        }
        if let Some(v) = widevine_opt_in {
            prefs.widevine_opt_in = v;
        }
        if let Some(raw_dir) = widevine_custom_dir {
            let clean = sanitize_text(&raw_dir, 260);
            if clean.is_empty() {
                prefs.widevine_custom_dir = None;
            } else {
                let p = validate_local_widevine_dir(&clean)?;
                let meta = fs::symlink_metadata(&p)
                    .map_err(|_| "지정한 Widevine CDM 폴더를 찾을 수 없습니다.".to_string())?;
                if !meta.is_dir() || has_reparse_flag(&meta) {
                    return Err("지정한 Widevine CDM 경로가 일반 폴더가 아닙니다.".to_string());
                }
                prefs.widevine_custom_dir = Some(p.to_string_lossy().into_owned());
            }
        }
        save_prefs_unlocked(profile_dir, &prefs)?;
    }

    let codecs = probe_media_codecs(prefs.hardware_video_decode);
    let widevine = probe_widevine_cdm(profile_dir, &prefs);
    Ok(json!({
        "ok": true,
        "prefs": prefs,
        "codecs": codecs,
        "widevine": widevine,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("Temp"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("naru-media-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn widevine_discovery_validates_opt_in_and_local_package() {
        let root = temp_dir("widevine");
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();

        let default_prefs = MediaPreferences::default();
        assert!(matches!(
            probe_widevine_cdm(&profile, &default_prefs),
            WidevineStatus::DisabledOptInRequired { .. }
        ));

        let enabled_prefs = MediaPreferences {
            widevine_opt_in: true,
            ..default_prefs
        };
        assert!(matches!(
            probe_widevine_cdm(&profile, &enabled_prefs),
            WidevineStatus::NotInstalled { .. }
        ));

        let cdm_dir = profile.join("naru").join(WIDEVINE_DIR_NAME);
        fs::create_dir_all(&cdm_dir).unwrap();
        fs::write(cdm_dir.join("widevinecdm.dll"), vec![0x4Du8; 128]).unwrap();
        fs::write(
            cdm_dir.join("manifest.json"),
            r#"{"name":"WidevineCdm","version":"4.10.2891.0","x-cdm-interface-versions":"11"}"#,
        )
        .unwrap();
        match probe_widevine_cdm(&profile, &enabled_prefs) {
            WidevineStatus::Ready { version, interface_version, .. } => {
                assert_eq!(version, "4.10.2891.0");
                assert_eq!(interface_version, "11");
            }
            other => panic!("unexpected status: {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn media_prefs_and_codec_probe_roundtrip() {
        let root = temp_dir("prefs");
        let codecs = probe_media_codecs(true);
        assert_eq!(codecs.len(), 4);
        for c in &codecs[..3] {
            assert_eq!(c.status, CodecStatus::PlaybackTestRequired);
            assert_ne!(c.hardware_accelerated, Some(true));
        }
        assert!(probe_media_codecs(false).iter().all(|c| c.hardware_accelerated == Some(false)));

        let res = handle_request(
            &root,
            br#"{"action":"update","auto_pip_enabled":false,"hardware_video_decode":true,"widevine_opt_in":false}"#,
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["prefs"]["auto_pip_enabled"], false);
        assert!(!load_prefs(&root).unwrap().auto_pip_enabled);

        // "status" alias matches "get"
        let status_res = handle_request(&root, br#"{"action":"status"}"#).unwrap();
        assert_eq!(status_res["ok"], true);
        assert_eq!(status_res["prefs"]["auto_pip_enabled"], false);

        // UNC, device namespace, relative path, and ADS paths are rejected before symlink_metadata
        for bad in [
            r#"\\attacker-smb\share\widevine"#,
            r#"\\?\C:\widevine"#,
            r#"relative\widevine"#,
            r#"C:widevine"#,
            r#"C:\widevine:ads"#,
        ] {
            let body = serde_json::to_vec(&serde_json::json!({
                "action": "update",
                "widevine_custom_dir": bad,
            }))
            .unwrap();
            assert!(handle_request(&root, &body).is_err(), "expected UNC/ADS rejection for {bad}");
        }

        // prepare_widevine_runtime_dir stages on opt-in and cleans up on opt-out
        let cdm_dir = root.join("naru").join(WIDEVINE_DIR_NAME);
        fs::create_dir_all(&cdm_dir).unwrap();
        fs::write(cdm_dir.join("widevinecdm.dll"), vec![0x4Du8; 64]).unwrap();
        fs::write(
            cdm_dir.join("manifest.json"),
            r#"{"name":"WidevineCdm","version":"4.10.2891.0","x-cdm-interface-versions":"11"}"#,
        )
        .unwrap();
        let on_prefs = MediaPreferences {
            widevine_opt_in: true,
            ..MediaPreferences::default()
        };
        assert!(matches!(
            prepare_widevine_runtime_dir(&root, &on_prefs),
            WidevineStatus::Ready { .. }
        ));
        assert!(root
            .join("WidevineCdm")
            .join("4.10.2891.0")
            .join("_platform_specific")
            .join("win_x64")
            .join("widevinecdm.dll")
            .is_file());
        let off_prefs = MediaPreferences {
            widevine_opt_in: false,
            ..on_prefs
        };
        assert!(matches!(
            prepare_widevine_runtime_dir(&root, &off_prefs),
            WidevineStatus::DisabledOptInRequired { .. }
        ));
        assert!(!root.join("WidevineCdm").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
