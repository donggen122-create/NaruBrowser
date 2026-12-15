//! Offline-safe browser health and security diagnostics (`naru-cli doctor` & Settings diagnostics).
//!
//! All checks are read-only, never mutate the filesystem, never decrypt Vault entries,
//! never emit raw OS filesystem paths, and scrub every detail string against secret patterns.

use crate::integrity::{verify_pe_signature, SignatureStatus, EXPECTED_PUBLISHER_SHA256};
use crate::windows_security::{audit_path, AclAuditReport};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Component, Path, Prefix};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum accepted JSON request payload size for `handle_diagnostics_request`.
pub const MAX_REQUEST_BYTES: usize = 256;

/// Maximum Unicode scalar value length of any emitted `DiagnosticCheck.detail`.
pub const MAX_DETAIL_CHARS: usize = 256;

/// Upper bound of entries scanned under `profile_dir/cef-errors/`.
const MAX_CEF_ERROR_SCAN: usize = 256;

/// Minimum free disk space before `storage_health` fails (64 MiB).
const DISK_FAIL_MIN_BYTES: u64 = 64 * 1024 * 1024;

/// Recommended free disk space threshold before `storage_health` warns (512 MiB).
const DISK_WARN_MIN_BYTES: u64 = 512 * 1024 * 1024;

/// Required 7 bundled binaries checked in `exe_dir`.
pub const REQUIRED_HELPER_BINARIES: [&str; 7] = [
    "naru-cef.exe",
    "naru-cef.dll",
    "libcef.dll",
    "naru-browser-mcp.exe",
    "naru-pdf-text.exe",
    "naru-open.exe",
    "naru-cli.exe",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxPosture {
    HostEnabled,
    HostDisabled,
    CliUnverified,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticCheck {
    pub id: &'static str,
    pub label: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticsReport {
    pub ok: bool,
    pub overall: CheckStatus,
    pub version: String,
    pub checked_at_ms: u64,
    pub checks: Vec<DiagnosticCheck>,
}

#[derive(Debug, Clone, Copy)]
pub struct DiagnosticsContext<'a> {
    pub profile_dir: &'a Path,
    pub exe_dir: Option<&'a Path>,
    pub current_version: &'a str,
    pub sandbox_posture: SandboxPosture,
    pub is_debug_build: bool,
    pub require_signed_binaries: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum DiagnosticsApiRequest {
    Run {},
}

/// Validates a strict SemVer 2.0.0 string (`MAJOR.MINOR.PATCH[-pre][+build]`).
/// Self-contained so `diagnostics` compiles independently of other tracks.
pub fn is_valid_semver(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 128 || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let (core_and_pre, build) = match raw.split_once('+') {
        Some((head, b)) => (head, Some(b)),
        None => (raw, None),
    };
    if let Some(b) = build {
        if b.is_empty()
            || b.split('.').any(|seg| {
                seg.is_empty()
                    || !seg
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
        {
            return false;
        }
    }
    let (core, pre) = match core_and_pre.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (core_and_pre, None),
    };
    if let Some(p) = pre {
        if p.is_empty()
            || p.split('.').any(|seg| {
                if seg.is_empty()
                    || !seg
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                {
                    return true;
                }
                if seg.bytes().all(|c| c.is_ascii_digit()) {
                    (seg.len() > 1 && seg.starts_with('0')) || seg.parse::<u64>().is_err()
                } else {
                    false
                }
            })
        {
            return false;
        }
    }
    let mut parts = core.split('.');
    let Some(maj) = parts.next() else { return false };
    let Some(min) = parts.next() else { return false };
    let Some(pat) = parts.next() else { return false };
    if parts.next().is_some() {
        return false;
    }
    [maj, min, pat].into_iter().all(|seg| {
        !seg.is_empty()
            && seg.bytes().all(|c| c.is_ascii_digit())
            && !(seg.len() > 1 && seg.starts_with('0'))
            && seg.parse::<u64>().is_ok()
    })
}

/// Runs all 6 offline-safe diagnostic checks and returns a scrubbed `DiagnosticsReport`.
pub fn run_diagnostics(ctx: &DiagnosticsContext<'_>) -> DiagnosticsReport {
    let checks = vec![
        check_version_identity(ctx),
        check_sandbox_posture(ctx),
        check_profile_dir_security(ctx),
        check_vault_health(ctx),
        check_helper_binaries(ctx),
        check_storage_health(ctx),
        check_media_codecs(ctx),
        check_widevine_cdm(ctx),
    ];

    let checks: Vec<DiagnosticCheck> = checks
        .into_iter()
        .map(|mut item| {
            item.detail = scrub_detail(&item.detail);
            item
        })
        .collect();

    let overall = aggregate_overall(&checks);
    let checked_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    DiagnosticsReport {
        ok: overall != CheckStatus::Fail,
        overall,
        version: scrub_detail(ctx.current_version),
        checked_at_ms,
        checks,
    }
}

/// Handles a JSON diagnostics request (`{"action":"run"}` only, `<= MAX_REQUEST_BYTES`).
pub fn handle_diagnostics_request(
    body: &[u8],
    ctx: &DiagnosticsContext<'_>,
) -> Result<Value, String> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err("진단 요청이 너무 큽니다.".to_owned());
    }
    let _req: DiagnosticsApiRequest = serde_json::from_slice(body)
        .map_err(|_| "진단 요청 형식이 올바르지 않습니다.".to_owned())?;
    let report = run_diagnostics(ctx);
    serde_json::to_value(&report).map_err(|_| "진단 결과를 직렬화하지 못했습니다.".to_owned())
}

fn check_media_codecs(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let hw = crate::media_compat::load_prefs(ctx.profile_dir)
        .unwrap_or_default()
        .hardware_video_decode;
    let acceleration = if hw { "허용" } else { "사용 안 함" };
    let help = if cfg!(windows) {
        "H.264·HEVC·AAC가 재생되지 않으면 도구 더보기에서 탭 영상 모드를 켜세요."
    } else {
        "H.264·HEVC·AAC 지원 여부는 실제 영상으로 확인해 주세요."
    };
    DiagnosticCheck {
        id: "media_codecs",
        label: "일반 탭 미디어 설정",
        status: CheckStatus::Pass,
        detail: format!("하드웨어 가속 설정은 {acceleration}입니다. {help}"),
    }
}

fn check_widevine_cdm(profile_dir_ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let prefs = crate::media_compat::load_prefs(profile_dir_ctx.profile_dir).unwrap_or_default();
    let status = crate::media_compat::probe_widevine_cdm(profile_dir_ctx.profile_dir, &prefs);
    let (chk_status, detail) = match status {
        crate::media_compat::WidevineStatus::Ready {
            version,
            interface_version,
            ..
        } => (
            CheckStatus::Pass,
            format!("로컬 패키지 감지 (v{version}, iface {interface_version}) · DRM 재생 여부는 미확인"),
        ),
        crate::media_compat::WidevineStatus::DisabledOptInRequired { .. } => (
            CheckStatus::Pass,
            if cfg!(windows) {
                "CEF에 Widevine을 동봉하지 않습니다. 넷플릭스는 같은 탭에서 WebView2 영상 모드를 자동으로 사용합니다."
            } else {
                "일반 탭에 Widevine이 포함되지 않습니다."
            }.to_owned(),
        ),
        crate::media_compat::WidevineStatus::NotInstalled { .. } => (
            CheckStatus::Warn,
            "Widevine 옵트인 활성됨 — 로컬 widevinecdm.dll 패키지 미설치".to_owned(),
        ),
        crate::media_compat::WidevineStatus::InvalidPackage { reason } => (
            CheckStatus::Warn,
            format!("Widevine 패키지 검증 실패: {reason}"),
        ),
    };
    DiagnosticCheck {
        id: "widevine_cdm",
        label: "CEF의 로컬 Widevine 패키지",
        status: chk_status,
        detail,
    }
}

fn aggregate_overall(checks: &[DiagnosticCheck]) -> CheckStatus {
    if checks.iter().any(|c| c.status == CheckStatus::Fail) {
        CheckStatus::Fail
    } else if checks.iter().any(|c| c.status == CheckStatus::Warn) {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    }
}

fn check_version_identity(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let (status, detail) = if !is_valid_semver(ctx.current_version) {
        (
            CheckStatus::Fail,
            "유효하지 않은 SemVer 버전 문자열 형식".to_owned(),
        )
    } else if ctx.is_debug_build {
        (
            CheckStatus::Warn,
            format!("v{} (debug 빌드)", ctx.current_version),
        )
    } else {
        (
            CheckStatus::Pass,
            format!("v{} (release)", ctx.current_version),
        )
    };
    DiagnosticCheck {
        id: "version_identity",
        label: "버전 및 빌드 식별",
        status,
        detail,
    }
}

fn check_sandbox_posture(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let (status, detail) = match ctx.sandbox_posture {
        SandboxPosture::HostEnabled => (
            CheckStatus::Pass,
            "브라우저 호스트 샌드박스 활성".to_owned(),
        ),
        SandboxPosture::HostDisabled => (
            CheckStatus::Fail,
            "브라우저 호스트 샌드박스 비활성 (D-2 보안 경계 위반)".to_owned(),
        ),
        SandboxPosture::CliUnverified => {
            if let Some(bin_dir) = ctx.exe_dir {
                let host_exe = bin_dir.join("naru-cef.exe");
                if !is_regular_non_reparse_file(&host_exe) {
                    (
                        CheckStatus::Fail,
                        "CLI 단독 실행: bin/naru-cef.exe 누락 또는 비정상 파일".to_owned(),
                    )
                } else {
                    (
                        CheckStatus::Warn,
                        "CLI 단독 실행: 브라우저 호스트 실행 시 샌드박스 활성 확인 필요"
                            .to_owned(),
                    )
                }
            } else {
                (
                    CheckStatus::Warn,
                    "CLI 단독 실행: 브라우저 호스트 실행 시 샌드박스 활성 확인 필요".to_owned(),
                )
            }
        }
    };
    DiagnosticCheck {
        id: "sandbox_posture",
        label: "프로세스 샌드박스",
        status,
        detail,
    }
}

fn check_profile_dir_security(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let profile_dir = ctx.profile_dir;
    let (status, detail) = if !is_clean_local_absolute_path(profile_dir) {
        (
            CheckStatus::Fail,
            "profile 경로가 유효한 로컬 절대 경로가 아님".to_owned(),
        )
    } else {
        match fs::symlink_metadata(profile_dir) {
            Ok(meta) => {
                if is_metadata_reparse_point(&meta) {
                    (
                        CheckStatus::Fail,
                        "profile 경로에서 리파스 포인트/정션 감지".to_owned(),
                    )
                } else if !meta.is_dir() {
                    (
                        CheckStatus::Fail,
                        "profile 경로가 디렉터리가 아님".to_owned(),
                    )
                } else {
                    evaluate_existing_profile_security(profile_dir)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                evaluate_uninitialized_profile_security(profile_dir)
            }
            Err(_) => (
                CheckStatus::Fail,
                "profile 메타데이터 조회 실패 또는 접근 거부".to_owned(),
            ),
        }
    };

    DiagnosticCheck {
        id: "profile_dir_security",
        label: "프로필 폴더 보안",
        status,
        detail,
    }
}

fn evaluate_existing_profile_security(profile_dir: &Path) -> (CheckStatus, String) {
    let profile_audit = match audit_path(profile_dir) {
        Ok(rep) => rep,
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            return (
                CheckStatus::Warn,
                "profile NTFS ACL 감사는 Windows에서만 지원됨".to_owned(),
            );
        }
        Err(_) => {
            return (
                CheckStatus::Fail,
                "profile 보안 감사 실패 (상위 리파스 포인트/정션 또는 접근 거부)".to_owned(),
            );
        }
    };

    let naru_dir = profile_dir.join("naru");
    let naru_audit = match fs::symlink_metadata(&naru_dir) {
        Ok(meta) => {
            if is_metadata_reparse_point(&meta) || !meta.is_dir() {
                return (
                    CheckStatus::Fail,
                    "profile/naru 리파스 포인트/정션 또는 비정상 경로 감지".to_owned(),
                );
            }
            match audit_path(&naru_dir) {
                Ok(rep) => Some(rep),
                Err(_) => {
                    return (
                        CheckStatus::Fail,
                        "profile/naru 보안 감사 실패 (리파스 포인트 또는 접근 거부)".to_owned(),
                    );
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(_) => {
            return (
                CheckStatus::Fail,
                "profile/naru 메타데이터 조회 실패".to_owned(),
            );
        }
    };

    classify_profile_audits(&profile_audit, naru_audit.as_ref())
}

fn classify_profile_audits(
    profile_rep: &AclAuditReport,
    naru_rep: Option<&AclAuditReport>,
) -> (CheckStatus, String) {
    let reports = [Some(profile_rep), naru_rep];
    for rep in reports.into_iter().flatten() {
        if rep.is_reparse_point {
            return (
                CheckStatus::Fail,
                "profile 또는 profile/naru에서 리파스 포인트/정션 감지".to_owned(),
            );
        }
        if !rep.volume_persistent_acls {
            return (
                CheckStatus::Fail,
                "profile 볼륨이 NTFS 영구 ACL(FILE_PERSISTENT_ACLS)을 지원하지 않음".to_owned(),
            );
        }
    }

    let protected_all =
        profile_rep.dacl_protected && naru_rep.is_none_or(|r| r.dacl_protected);
    let unexpected_total =
        profile_rep.unexpected_aces + naru_rep.map_or(0, |r| r.unexpected_aces);

    if !protected_all || unexpected_total > 0 {
        return (
            CheckStatus::Warn,
            format!(
                "profile NTFS 확인, 단 ACL 강화 필요 (dacl_protected={protected_all}, unexpected_aces={unexpected_total})"
            ),
        );
    }

    (
        CheckStatus::Pass,
        "profile NTFS PROTECTED_DACL 및 비리파스 경계 정상".to_owned(),
    )
}

fn evaluate_uninitialized_profile_security(profile_dir: &Path) -> (CheckStatus, String) {
    let Some(existing_ancestor) = find_existing_ancestor(profile_dir) else {
        return (
            CheckStatus::Fail,
            "profile_not_initialized: 유효한 상위 볼륨 경로를 찾을 수 없음".to_owned(),
        );
    };

    if existing_ancestor.file_name().is_some() {
        match audit_path(existing_ancestor) {
            Ok(rep) => {
                if rep.is_reparse_point {
                    return (
                        CheckStatus::Fail,
                        "profile_not_initialized: 상위 경로에서 리파스 포인트/정션 감지"
                            .to_owned(),
                    );
                }
                if !rep.volume_persistent_acls {
                    return (
                        CheckStatus::Fail,
                        "profile_not_initialized: 상위 볼륨이 NTFS 영구 ACL을 지원하지 않음"
                            .to_owned(),
                    );
                }
                if is_path_world_writable(existing_ancestor) {
                    return (
                        CheckStatus::Fail,
                        "profile_not_initialized: 상위 경로에 모든 사용자 쓰기(world-writable) 권한 감지"
                            .to_owned(),
                    );
                }
                return (
                    CheckStatus::Warn,
                    "profile_not_initialized (상위 NTFS 볼륨 정상, 프로필 최초 생성 전)"
                        .to_owned(),
                );
            }
            Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                return (
                    CheckStatus::Warn,
                    "profile_not_initialized (Windows 외 환경)".to_owned(),
                );
            }
            Err(_) => {
                return (
                    CheckStatus::Fail,
                    "profile_not_initialized: 상위 경로 보안 감사 실패 (리파스 포인트 또는 접근 거부)"
                        .to_owned(),
                );
            }
        }
    }

    // Ancestor is a volume root (e.g. `C:\`), which `audit_path` intentionally rejects
    // because it has no `file_name()`. Query volume ACL capability directly.
    match query_volume_persistent_acls_for_root(existing_ancestor) {
        Some(true) => (
            CheckStatus::Warn,
            "profile_not_initialized (상위 NTFS 볼륨 확인, 프로필 최초 생성 전)".to_owned(),
        ),
        Some(false) => (
            CheckStatus::Fail,
            "profile_not_initialized: 상위 볼륨이 NTFS 영구 ACL을 지원하지 않음".to_owned(),
        ),
        None => (
            CheckStatus::Warn,
            "profile_not_initialized (상위 볼륨 정보 확인 불가)".to_owned(),
        ),
    }
}

fn check_vault_health(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let (status, detail) = evaluate_vault_health(ctx.profile_dir);
    DiagnosticCheck {
        id: "vault_health",
        label: "Vault 잠금 상태",
        status,
        detail,
    }
}

fn evaluate_vault_health(profile_dir: &Path) -> (CheckStatus, String) {
    if !is_clean_local_absolute_path(profile_dir) {
        return (
            CheckStatus::Fail,
            "profile 경로가 유효하지 않아 Vault 상태 확인 불가".to_owned(),
        );
    }

    let profile_exists = match fs::symlink_metadata(profile_dir) {
        Ok(meta) => {
            if is_metadata_reparse_point(&meta) || !meta.is_dir() {
                return (
                    CheckStatus::Fail,
                    "profile 리파스 포인트/비정상 경로로 Vault 점검 차단".to_owned(),
                );
            }
            true
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(_) => {
            return (
                CheckStatus::Fail,
                "profile 메타데이터 조회 실패로 Vault 점검 불가".to_owned(),
            );
        }
    };

    if !profile_exists {
        return (CheckStatus::Pass, "Vault 미사용/초기화 전".to_owned());
    }

    let naru_dir = profile_dir.join("naru");
    let naru_exists = match fs::symlink_metadata(&naru_dir) {
        Ok(meta) => {
            if is_metadata_reparse_point(&meta) || !meta.is_dir() {
                return (
                    CheckStatus::Fail,
                    "profile/naru 리파스 포인트/비정상 경로 감지".to_owned(),
                );
            }
            true
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(_) => {
            return (
                CheckStatus::Fail,
                "profile/naru 메타데이터 조회 실패".to_owned(),
            );
        }
    };

    if !naru_exists {
        return (CheckStatus::Pass, "Vault 미사용/초기화 전".to_owned());
    }

    let vault_path = naru_dir.join("vault.dpapi");
    let lock_path = naru_dir.join("vault.lock.dpapi");

    let vault_exists = match audit_vault_file(&vault_path, "vault.dpapi") {
        Ok(exists) => exists,
        Err(msg) => return (CheckStatus::Fail, msg),
    };
    let lock_exists = match audit_vault_file(&lock_path, "vault.lock.dpapi") {
        Ok(exists) => exists,
        Err(msg) => return (CheckStatus::Fail, msg),
    };

    #[cfg(windows)]
    {
        let reply = match crate::shell_core::vault::handle_request(
            profile_dir,
            0,
            br#"{"action":"lock_status"}"#,
        ) {
            Ok(val) => val,
            Err(_) => {
                return (
                    CheckStatus::Fail,
                    "vault.lock.dpapi 잠금 상태 확인 실패 (파일 손상 또는 읽기 불가)".to_owned(),
                );
            }
        };
        let state = reply
            .get("lock")
            .and_then(|l| l.get("state"))
            .and_then(Value::as_str);

        classify_vault_state(vault_exists, lock_exists, state)
    }

    #[cfg(not(windows))]
    {
        match (vault_exists, lock_exists) {
            (false, false) => (CheckStatus::Pass, "Vault 미사용/초기화 전".to_owned()),
            (true, false) => (
                CheckStatus::Warn,
                "vault.dpapi 존재, 마스터 잠금(vault.lock.dpapi) 미설정".to_owned(),
            ),
            (_, true) => (
                CheckStatus::Pass,
                "vault.lock.dpapi 존재 (Windows 외 환경)".to_owned(),
            ),
        }
    }
}

fn audit_vault_file(path: &Path, label: &'static str) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(format!("{label} 메타데이터 조회 실패")),
    };
    if is_metadata_reparse_point(&meta) {
        return Err(format!("{label} 리파스 포인트/정션 감지"));
    }
    if !meta.is_file() {
        return Err(format!("{label}이(가) 일반 파일이 아님"));
    }
    match audit_path(path) {
        Ok(rep) => {
            if rep.is_reparse_point {
                return Err(format!("{label} 리파스 포인트 감지"));
            }
            if rep.hardlink_count > 1 {
                return Err(format!(
                    "{label} 하드링크 감지 (links={})",
                    rep.hardlink_count
                ));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::Unsupported => Ok(true),
        Err(_) => Err(format!("{label} 보안 감사 실패 (리파스/권한 오류)")),
    }
}

fn classify_vault_state(
    vault_exists: bool,
    lock_exists: bool,
    state: Option<&str>,
) -> (CheckStatus, String) {
    match (vault_exists, lock_exists, state) {
        (_, true, Some("locked")) => (CheckStatus::Pass, "마스터 잠금 활성 (locked)".to_owned()),
        (_, true, Some("unlocked")) => {
            (CheckStatus::Pass, "마스터 잠금 활성 (unlocked)".to_owned())
        }
        (false, false, Some("uninitialized" | "unenrolled")) => {
            (CheckStatus::Pass, "Vault 미사용/초기화 전".to_owned())
        }
        (true, false, Some("uninitialized" | "unenrolled")) => (
            CheckStatus::Warn,
            "vault.dpapi 존재, 마스터 잠금(vault.lock.dpapi) 미설정".to_owned(),
        ),
        (false, true, Some("uninitialized" | "unenrolled")) => (
            CheckStatus::Fail,
            "vault.lock.dpapi 잠금 엔벨로프 상태 불일치".to_owned(),
        ),
        _ => (
            CheckStatus::Fail,
            "Vault 잠금 상태를 판별하지 못했습니다".to_owned(),
        ),
    }
}

fn check_helper_binaries(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let Some(bin_dir) = ctx.exe_dir else {
        return DiagnosticCheck {
            id: "helper_binaries",
            label: "번들 바이너리 무결성",
            status: CheckStatus::Fail,
            detail: "bin 경로 미지정으로 필수 바이너리 7종 검증 불가".to_owned(),
        };
    };

    if !is_clean_local_absolute_path(bin_dir) {
        return DiagnosticCheck {
            id: "helper_binaries",
            label: "번들 바이너리 무결성",
            status: CheckStatus::Fail,
            detail: "bin 경로가 유효한 로컬 절대 경로가 아님".to_owned(),
        };
    }

    match fs::symlink_metadata(bin_dir) {
        Ok(meta) if meta.is_dir() && !is_metadata_reparse_point(&meta) => {}
        _ => {
            return DiagnosticCheck {
                id: "helper_binaries",
                label: "번들 바이너리 무결성",
                status: CheckStatus::Fail,
                detail: "bin 디렉터리 없음 또는 리파스 포인트 감지".to_owned(),
            };
        }
    }

    if bin_dir.file_name().is_some() {
        match audit_path(bin_dir) {
            Ok(rep) if rep.is_reparse_point => {
                return DiagnosticCheck {
                    id: "helper_binaries",
                    label: "번들 바이너리 무결성",
                    status: CheckStatus::Fail,
                    detail: "bin 상위 경로에서 리파스 포인트/정션 감지".to_owned(),
                };
            }
            Err(err) if err.kind() != io::ErrorKind::Unsupported => {
                return DiagnosticCheck {
                    id: "helper_binaries",
                    label: "번들 바이너리 무결성",
                    status: CheckStatus::Fail,
                    detail: "bin 경로 보안 감사 실패 (리파스/권한 오류)".to_owned(),
                };
            }
            _ => {}
        }
    }

    let mut missing: Vec<&'static str> = Vec::new();
    let mut tampered: Vec<&'static str> = Vec::new();
    let mut unsigned: Vec<&'static str> = Vec::new();
    let mut signed_count: usize = 0;

    for name in REQUIRED_HELPER_BINARIES {
        let candidate = bin_dir.join(name);
        match fs::symlink_metadata(&candidate) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(name);
                continue;
            }
            Err(_) => {
                tampered.push(name);
                continue;
            }
            Ok(meta) => {
                if !meta.is_file() || is_metadata_reparse_point(&meta) {
                    tampered.push(name);
                    continue;
                }
            }
        }

        match audit_path(&candidate) {
            Ok(rep) if rep.is_reparse_point || rep.hardlink_count > 1 => {
                tampered.push(name);
                continue;
            }
            Err(err) if err.kind() != io::ErrorKind::Unsupported => {
                tampered.push(name);
                continue;
            }
            _ => {}
        }

        let expected_thumbprint = if name == "libcef.dll" {
            None
        } else {
            EXPECTED_PUBLISHER_SHA256
        };

        match verify_pe_signature(&candidate, expected_thumbprint) {
            SignatureStatus::ValidTrustedPublisher { .. } => signed_count += 1,
            SignatureStatus::Unsigned => unsigned.push(name),
            SignatureStatus::UntrustedOrTampered { .. } => tampered.push(name),
        }
    }

    let enforce_signed = ctx.require_signed_binaries || EXPECTED_PUBLISHER_SHA256.is_some();
    let (status, detail) = classify_helper_binaries_outcome(
        &missing,
        &tampered,
        &unsigned,
        signed_count,
        REQUIRED_HELPER_BINARIES.len(),
        enforce_signed,
    );

    DiagnosticCheck {
        id: "helper_binaries",
        label: "번들 바이너리 무결성",
        status,
        detail,
    }
}

fn classify_helper_binaries_outcome(
    missing: &[&str],
    tampered: &[&str],
    unsigned: &[&str],
    signed_count: usize,
    total: usize,
    enforce_signed: bool,
) -> (CheckStatus, String) {
    if !missing.is_empty() || !tampered.is_empty() {
        let mut parts = Vec::new();
        if !missing.is_empty() {
            parts.push(format!("누락({}): {}", missing.len(), missing.join(", ")));
        }
        if !tampered.is_empty() {
            parts.push(format!(
                "서명 손상/비신뢰({}): {}",
                tampered.len(),
                tampered.join(", ")
            ));
        }
        return (CheckStatus::Fail, format!("bin 검증 실패 - {}", parts.join("; ")));
    }

    if !unsigned.is_empty() {
        if enforce_signed {
            return (
                CheckStatus::Fail,
                format!(
                    "bin 미서명 바이너리 거부 (서명 필수 정책, {}/{total} 미서명: {})",
                    unsigned.len(),
                    unsigned.join(", ")
                ),
            );
        }
        return (
            CheckStatus::Warn,
            format!(
                "bin {total}종 존재, unsigned_local_dev ({}/{total} 미서명)",
                unsigned.len()
            ),
        );
    }

    if signed_count == total {
        (
            CheckStatus::Pass,
            format!("bin 필수 {total}종 존재 및 Authenticode 검증 통과 (signed_valid)"),
        )
    } else {
        (
            CheckStatus::Fail,
            "bin 서명 검증 수량 불일치".to_owned(),
        )
    }
}

fn check_storage_health(ctx: &DiagnosticsContext<'_>) -> DiagnosticCheck {
    let (status, detail) = evaluate_storage_health(ctx.profile_dir);
    DiagnosticCheck {
        id: "storage_health",
        label: "저장소 및 디스크 상태",
        status,
        detail,
    }
}

fn evaluate_storage_health(profile_dir: &Path) -> (CheckStatus, String) {
    if !is_clean_local_absolute_path(profile_dir) {
        return (
            CheckStatus::Fail,
            "profile 경로가 유효하지 않아 저장소 점검 불가".to_owned(),
        );
    }

    // 1. Inspect naru/workspace.json (existence & byte size ONLY — zero content reads).
    let naru_dir = profile_dir.join("naru");
    let workspace_info = match fs::symlink_metadata(&naru_dir) {
        Ok(meta) => {
            if is_metadata_reparse_point(&meta) || !meta.is_dir() {
                return (
                    CheckStatus::Fail,
                    "profile/naru 리파스 포인트/비정상 경로 감지".to_owned(),
                );
            }
            let ws_path = naru_dir.join("workspace.json");
            match fs::symlink_metadata(&ws_path) {
                Ok(ws_meta) => {
                    if is_metadata_reparse_point(&ws_meta) || !ws_meta.is_file() {
                        return (
                            CheckStatus::Fail,
                            "workspace.json 리파스 포인트 또는 비정상 파일 감지".to_owned(),
                        );
                    }
                    match audit_path(&ws_path) {
                        Ok(rep) if rep.is_reparse_point || rep.hardlink_count > 1 => {
                            return (
                                CheckStatus::Fail,
                                "workspace.json 리파스/하드링크 감지".to_owned(),
                            );
                        }
                        Err(err) if err.kind() != io::ErrorKind::Unsupported => {
                            return (
                                CheckStatus::Fail,
                                "workspace.json 보안 감사 실패 (리파스/권한 오류)".to_owned(),
                            );
                        }
                        _ => {}
                    }
                    format!("workspace.json {}B", ws_meta.len())
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    "workspace.json 없음".to_owned()
                }
                Err(_) => {
                    return (
                        CheckStatus::Fail,
                        "workspace.json 메타데이터 조회 실패".to_owned(),
                    );
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => "workspace.json 없음".to_owned(),
        Err(_) => {
            return (
                CheckStatus::Fail,
                "profile/naru 메타데이터 조회 실패".to_owned(),
            );
        }
    };

    // 2. Count files under profile_dir/cef-errors/ (up to MAX_CEF_ERROR_SCAN, zero content reads).
    let cef_errors_dir = profile_dir.join("cef-errors");
    let (error_count, capped) = match fs::symlink_metadata(&cef_errors_dir) {
        Ok(meta) => {
            if is_metadata_reparse_point(&meta) || !meta.is_dir() {
                return (
                    CheckStatus::Fail,
                    "cef-errors 리파스 포인트 또는 비정상 경로 감지".to_owned(),
                );
            }
            let entries = match fs::read_dir(&cef_errors_dir) {
                Ok(rd) => rd,
                Err(_) => {
                    return (
                        CheckStatus::Fail,
                        "cef-errors 디렉터리 목록 조회 실패".to_owned(),
                    );
                }
            };
            let mut count = 0usize;
            let mut hit_cap = false;
            for item in entries {
                if count >= MAX_CEF_ERROR_SCAN {
                    hit_cap = true;
                    break;
                }
                match item {
                    Ok(entry) => {
                        if let Ok(ft) = entry.file_type() {
                            if ft.is_symlink() {
                                return (
                                    CheckStatus::Fail,
                                    "cef-errors 내부 심볼릭 링크/리파스 감지".to_owned(),
                                );
                            }
                        }
                        match fs::symlink_metadata(entry.path()) {
                            Ok(entry_meta) if is_metadata_reparse_point(&entry_meta) => {
                                return (
                                    CheckStatus::Fail,
                                    "cef-errors 내부 심볼릭 링크/리파스 감지".to_owned(),
                                );
                            }
                            Ok(_) => {}
                            Err(_) => {
                                return (
                                    CheckStatus::Fail,
                                    "cef-errors 항목 메타데이터 조회 실패".to_owned(),
                                );
                            }
                        }
                        count += 1;
                    }
                    Err(_) => {
                        count += 1;
                    }
                }
            }
            (count, hit_cap)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => (0usize, false),
        Err(_) => {
            return (
                CheckStatus::Fail,
                "cef-errors 메타데이터 조회 실패".to_owned(),
            );
        }
    };

    // 3. Query volume free disk space via existing ancestor (supports uninitialized profile_dir).
    let Some(space_target) = find_existing_ancestor(profile_dir) else {
        return (
            CheckStatus::Fail,
            format!("{workspace_info}, 디스크 여유 공간 조회 대상 볼륨 없음"),
        );
    };
    let Some(free_bytes) = query_disk_free_bytes(space_target) else {
        return (
            CheckStatus::Fail,
            format!("{workspace_info}, 볼륨 디스크 여유 공간 조회 실패"),
        );
    };

    let free_mib = free_bytes / (1024 * 1024);
    let err_label = if capped {
        format!("{MAX_CEF_ERROR_SCAN}+")
    } else {
        error_count.to_string()
    };

    let status = if free_bytes < DISK_FAIL_MIN_BYTES {
        CheckStatus::Fail
    } else if free_bytes < DISK_WARN_MIN_BYTES || error_count > 0 {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    let detail = format!("{workspace_info}, cef-errors {err_label}건, 여유 공간 {free_mib} MiB");
    (status, detail)
}

/// Post-check secret scrubber applied to all diagnostic detail strings.
///
/// Pure Rust linear-time scanner (zero external regex crates):
/// - Normalizes `\r`, `\n`, `\t` to single spaces and strips ASCII control & Unicode Format/BiDi chars.
/// - Masks URL userinfo (`://...@` -> `://[REDACTED]@`) and URL `?query` (`?[REDACTED]`).
/// - Masks `Bearer ` / `Authorization:` headers, case-insensitive `key=value` secret pairs, and
///   known secret token prefixes (`sk-`, `AIza`, `ghp_`, `github_pat_`, `gho_`, `ghs_`, `eyJ`).
/// - Truncates to `MAX_DETAIL_CHARS` (256) Unicode scalar values (`255 + '…'`).
pub fn scrub_detail(raw: &str) -> String {
    let cleaned = sanitize_control_and_bidi(raw);
    let urls_masked = mask_urls(&cleaned);
    let secrets_masked = mask_headers_kv_and_prefixes(&urls_masked);
    truncate_chars(&secrets_masked, MAX_DETAIL_CHARS)
}

fn is_forbidden_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

fn sanitize_control_and_bidi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            c if c.is_control() || is_forbidden_format_char(c) => {}
            c => out.push(c),
        }
    }
    out
}

fn mask_urls(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        let scheme_len = if starts_with_ascii_ci(&bytes[i..], b"https://") {
            Some(8usize)
        } else if starts_with_ascii_ci(&bytes[i..], b"http://") {
            Some(7usize)
        } else {
            None
        };

        if let Some(slen) = scheme_len {
            let url_start = i;
            let mut end = i + slen;
            while end < len && !is_url_terminator(bytes[end]) {
                end += 1;
            }
            let url_slice = &input[url_start..end];
            let scheme_part = &url_slice[..slen];
            let rest = &url_slice[slen..];

            out.push_str(scheme_part);

            // Authority runs up to first '/', '?', or '#'.
            let auth_end = rest
                .bytes()
                .position(|b| matches!(b, b'/' | b'?' | b'#'))
                .unwrap_or(rest.len());
            let authority = &rest[..auth_end];
            let after_auth = &rest[auth_end..];

            if let Some(at_pos) = authority.rfind('@') {
                out.push_str("[REDACTED]@");
                out.push_str(&authority[at_pos + 1..]);
            } else {
                out.push_str(authority);
            }

            // Mask `?query` up to `#fragment` (or end of URL).
            if let Some(q_pos) = after_auth.find('?') {
                let hash_pos = after_auth.find('#');
                if hash_pos.is_none_or(|h| q_pos < h) {
                    out.push_str(&after_auth[..q_pos]);
                    out.push_str("?[REDACTED]");
                    if let Some(h) = hash_pos {
                        out.push_str(&after_auth[h..]);
                    }
                } else {
                    out.push_str(after_auth);
                }
            } else {
                out.push_str(after_auth);
            }

            i = end;
            continue;
        }

        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn mask_headers_kv_and_prefixes(input: &str) -> String {
    const KV_KEYS: [&[u8]; 8] = [
        b"refresh_token=",
        b"access_token=",
        b"password=",
        b"api_key=",
        b"apikey=",
        b"secret=",
        b"cookie=",
        b"token=",
    ];
    const PREFIX_TOKENS: [&[u8]; 7] = [
        b"github_pat_",
        b"AIza",
        b"ghp_",
        b"gho_",
        b"ghs_",
        b"eyJ",
        b"sk-",
    ];

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        let prev_is_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');

        // 1. Case-insensitive `authorization:` header
        if !prev_is_word && starts_with_ascii_ci(&bytes[i..], b"authorization:") {
            let header_end = i + "authorization:".len();
            out.push_str(&input[i..header_end]);
            let mut j = header_end;
            while j < len && bytes[j] == b' ' {
                j += 1;
            }
            if j > header_end {
                out.push(' ');
            }
            // If followed by a scheme word (e.g. `Bearer `, `Basic `, `Token `) + credential, mask both.
            if let Some(scheme_len) = match_auth_scheme(&bytes[j..]) {
                j += scheme_len;
                while j < len && bytes[j] == b' ' {
                    j += 1;
                }
            }
            let val_end = consume_secret_value(bytes, j);
            if val_end > j {
                out.push_str("[REDACTED]");
                i = val_end;
            } else {
                i = j;
            }
            continue;
        }

        // 2. Case-insensitive `bearer ` token
        if !prev_is_word && starts_with_ascii_ci(&bytes[i..], b"bearer ") {
            let mut j = i + "bearer ".len();
            while j < len && bytes[j] == b' ' {
                j += 1;
            }
            let val_end = consume_secret_value(bytes, j);
            if val_end > j {
                out.push_str("Bearer [REDACTED]");
                i = val_end;
                continue;
            }
        }

        // 3. Case-insensitive `key=value` secret assignments
        if let Some(key_len) = KV_KEYS
            .iter()
            .copied()
            .find(|k| starts_with_ascii_ci(&bytes[i..], k))
            .map(<[u8]>::len)
        {
            out.push_str(&input[i..i + key_len]);
            let val_start = i + key_len;
            let val_end = consume_kv_value(bytes, val_start);
            out.push_str("[REDACTED]");
            i = val_end;
            continue;
        }

        // 4. Known secret token prefixes (at word boundaries to avoid false positives like `disk-0`)
        if !prev_is_word {
            if let Some(plen) = PREFIX_TOKENS
                .iter()
                .copied()
                .find(|p| bytes[i..].starts_with(p))
                .map(<[u8]>::len)
            {
                let mut end = i + plen;
                while end < len && is_token_body_byte(bytes[end]) {
                    end += 1;
                }
                if end > i + plen {
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            }
        }

        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn starts_with_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.len() >= needle_lower.len()
        && haystack[..needle_lower.len()].eq_ignore_ascii_case(needle_lower)
}

fn match_auth_scheme(slice: &[u8]) -> Option<usize> {
    for scheme in [
        b"bearer ".as_slice(),
        b"basic ".as_slice(),
        b"token ".as_slice(),
        b"digest ".as_slice(),
        b"apikey ".as_slice(),
    ] {
        if starts_with_ascii_ci(slice, scheme) {
            return Some(scheme.len());
        }
    }
    None
}

fn is_url_terminator(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}')
}

fn is_token_body_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=' | b'~')
}

fn consume_secret_value(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    if start >= len {
        return start;
    }
    if matches!(bytes[start], b'"' | b'\'') {
        let quote = bytes[start];
        let mut end = start + 1;
        while end < len && bytes[end] != quote {
            end += 1;
        }
        return if end < len { end + 1 } else { end };
    }
    let mut end = start;
    while end < len
        && !bytes[end].is_ascii_whitespace()
        && !matches!(bytes[end], b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
    {
        end += 1;
    }
    end
}

fn consume_kv_value(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    if start >= len {
        return start;
    }
    if matches!(bytes[start], b'"' | b'\'') {
        let quote = bytes[start];
        let mut end = start + 1;
        while end < len && bytes[end] != quote {
            end += 1;
        }
        return if end < len { end + 1 } else { end };
    }
    let mut end = start;
    while end < len
        && !bytes[end].is_ascii_whitespace()
        && !matches!(
            bytes[end],
            b'&' | b';' | b'"' | b'\'' | b',' | b')' | b']' | b'}' | b'#'
        )
    {
        end += 1;
    }
    end
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut iter = input.chars();
    let prefix: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_none() {
        return prefix;
    }
    let mut truncated: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn is_clean_local_absolute_path(path: &Path) -> bool {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    #[cfg(windows)]
    {
        matches!(
            path.components().next(),
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = Prefix::Disk;
        true
    }
}

fn find_existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|a| fs::symlink_metadata(a).is_ok())
}

fn is_regular_non_reparse_file(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.is_file() && !is_metadata_reparse_point(&meta),
        Err(_) => false,
    }
}

fn is_metadata_reparse_point(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
fn query_disk_free_bytes(existing_dir: &Path) -> Option<u64> {
    use std::iter;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = existing_dir
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect();
    let mut free_available = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_available)
}

#[cfg(not(windows))]
fn query_disk_free_bytes(_existing_dir: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
fn query_volume_persistent_acls_for_root(root: &Path) -> Option<bool> {
    use std::iter;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetVolumeInformationW(
            lpRootPathName: *const u16,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }

    let wide: Vec<u16> = root
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect();
    let mut flags = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
            ptr::null_mut(),
            0,
        )
    };
    (ok != 0).then_some((flags & FILE_PERSISTENT_ACLS) != 0)
}

#[cfg(not(windows))]
fn query_volume_persistent_acls_for_root(_root: &Path) -> Option<bool> {
    None
}

/// Checks whether `path` grants write/modify/full access to `Everyone` (`S-1-1-0`).
#[cfg(windows)]
fn is_path_world_writable(path: &Path) -> bool {
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::mem::size_of;
    use std::os::windows::{
        fs::OpenOptionsExt,
        io::AsRawHandle,
    };
    use std::{ptr, slice};
    use windows::Win32::Security::ACL;

    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const DACL_SECURITY_INFO: u32 = 0x0000_0004;
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    // FILE_WRITE_DATA (0x02) | FILE_APPEND_DATA (0x04) | FILE_WRITE_EA (0x10) |
    // FILE_DELETE_CHILD (0x40) | FILE_WRITE_ATTRIBUTES (0x100) |
    // DELETE (0x1_0000) | WRITE_DAC (0x4_0000) | WRITE_OWNER (0x8_0000) |
    // GENERIC_WRITE (0x4000_0000) | GENERIC_ALL (0x1000_0000)
    const WRITE_ACCESS_BITS: u32 = 0x0000_0156 | 0x000D_0000 | 0x4000_0000 | 0x1000_0000;

    #[repr(C)]
    struct AceHeader {
        ace_type: u8,
        ace_flags: u8,
        ace_size: u16,
    }

    #[repr(C)]
    struct AccessAllowedAce {
        header: AceHeader,
        mask: u32,
        sid_start: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hMem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn GetKernelObjectSecurity(
            Handle: *mut c_void,
            RequestedInformation: u32,
            pSecurityDescriptor: *mut c_void,
            nLength: u32,
            lpnLengthNeeded: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            pSecurityDescriptor: *mut c_void,
            lpbDaclPresent: *mut i32,
            pDacl: *mut *mut ACL,
            lpbDaclDefaulted: *mut i32,
        ) -> i32;
        fn GetAce(pAcl: *const ACL, dwAceIndex: u32, pAce: *mut *mut c_void) -> i32;
        fn ConvertSidToStringSidW(Sid: *mut c_void, StringSid: *mut *mut u16) -> i32;
    }

    let Ok(file) = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return false;
    };

    let mut needed = 0u32;
    unsafe {
        let _ = GetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFO,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 || needed > 1024 * 1024 {
        return false;
    }
    let mut words = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFO,
            words.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return false;
    }

    let mut present = 0i32;
    let mut defaulted = 0i32;
    let mut dacl: *mut ACL = ptr::null_mut();
    if unsafe {
        GetSecurityDescriptorDacl(
            words.as_mut_ptr().cast(),
            &mut present,
            &mut dacl,
            &mut defaulted,
        )
    } == 0
    {
        return false;
    }
    // Null DACL grants Everyone full access.
    if present == 0 || dacl.is_null() {
        return true;
    }

    let ace_count = unsafe { (*dacl).AceCount };
    for idx in 0..ace_count {
        let mut ace_ptr: *mut c_void = ptr::null_mut();
        if unsafe { GetAce(dacl, u32::from(idx), &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            continue;
        }
        let header = unsafe { &*ace_ptr.cast::<AceHeader>() };
        if header.ace_type != ACCESS_ALLOWED_ACE_TYPE
            || usize::from(header.ace_size) < size_of::<AccessAllowedAce>()
        {
            continue;
        }
        let allowed = unsafe { &*ace_ptr.cast::<AccessAllowedAce>() };
        if (allowed.mask & WRITE_ACCESS_BITS) == 0 {
            continue;
        }
        let sid_ptr = (&allowed.sid_start as *const u32)
            .cast_mut()
            .cast::<c_void>();
        let mut chars: *mut u16 = ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(sid_ptr, &mut chars) } != 0 && !chars.is_null() {
            let mut slen = 0usize;
            unsafe {
                while *chars.add(slen) != 0 {
                    slen += 1;
                }
            }
            let sid_str = String::from_utf16_lossy(unsafe { slice::from_raw_parts(chars, slen) });
            unsafe {
                let _ = LocalFree(chars.cast());
            }
            if matches!(sid_str.as_str(), "S-1-1-0" | "S-1-5-32-545" | "S-1-5-11") {
                return true;
            }
        }
    }

    false
}

#[cfg(not(windows))]
fn is_path_world_writable(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    #[cfg(windows)]
    use std::path::PathBuf;

    #[test]
    fn semver_validator_accepts_valid_and_rejects_invalid_strings() {
        for ok in [
            "0.0.0",
            "1.0.0",
            "0.13.0",
            "1.2.3-beta.1",
            "1.0.0-01a+build.42",
            "10.20.30+20261123",
        ] {
            assert!(is_valid_semver(ok), "expected valid SemVer: {ok}");
        }
        for bad in [
            "",
            "1.0",
            "1.0.0.0",
            "01.0.0",
            "1.02.0",
            "1.0.03",
            "1.0.0-01",
            "1.0.0-",
            "1.0.0+",
            "1.0.0-alpha..1",
            " 1.0.0",
            "1.0.0\n",
            "v1.0.0",
        ] {
            assert!(!is_valid_semver(bad), "expected invalid SemVer: {bad:?}");
        }
    }

    #[test]
    fn scrub_detail_redacts_urls_headers_kv_tokens_bidi_and_truncates() {
        let raw = "err https://alice:s3cr3t@api.example.com/v1?api_key=abc&x=1#access_token=tok999 \
                   Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig \
                   bearer my-bearer-tok \
                   password=hunter2 secret=topsecret api_key=k1 apikey=k2 token=t3 refresh_token=r4 cookie=sid=xyz \
                   sk-proj-secret123 AIzaSyAbCdEf123 ghp_123456 github_pat_11AA_bb gho_999 ghs_888 \
                   safe-disk-0\u{202E}\u{200B}\u{0085}\u{009B}\x07\nnext\tline";
        let scrubbed = scrub_detail(raw);

        for leaked in [
            "alice:s3cr3t",
            "s3cr3t",
            "api_key=abc",
            "tok999",
            "eyJhbGciOiJIUzI1NiJ9",
            "my-bearer-tok",
            "hunter2",
            "topsecret",
            "k1",
            "k2",
            "t3",
            "r4",
            "sid=xyz",
            "sk-proj-secret123",
            "AIzaSyAbCdEf123",
            "ghp_123456",
            "github_pat_11AA_bb",
            "gho_999",
            "ghs_888",
        ] {
            assert!(
                !scrubbed.contains(leaked),
                "secret '{leaked}' leaked in scrubbed output: {scrubbed}"
            );
        }
        assert!(scrubbed.contains("https://[REDACTED]@api.example.com/v1?[REDACTED]#access_token=[REDACTED]"));
        assert!(!scrubbed.contains('\u{202E}'));
        assert!(!scrubbed.contains('\u{200B}'));
        assert!(!scrubbed.contains('\u{0085}'));
        assert!(!scrubbed.contains('\u{009B}'));
        assert!(!scrubbed.contains('\x07'));
        assert!(!scrubbed.contains('\n'));
        assert!(!scrubbed.contains('\t'));

        // Separate check that benign `disk-0` is not mangled by `sk-` prefix matching
        let benign = scrub_detail("disk-0 task-1 ok");
        assert_eq!(benign, "disk-0 task-1 ok");

        // BiDi obfuscated secret key is stripped first, then redacted
        let obfuscated = scrub_detail("pa\u{200B}ssword=verysecret99 sk\u{202E}-live-xyz");
        assert!(!obfuscated.contains("verysecret99"));
        assert!(!obfuscated.contains("live-xyz"));

        // Truncation at 256 UTF-8 chars (multi-byte Korean characters)
        let long_kr = "가".repeat(300);
        let trunc = scrub_detail(&long_kr);
        assert_eq!(trunc.chars().count(), MAX_DETAIL_CHARS);
        assert!(trunc.ends_with('…'));
    }

    #[test]
    fn handle_diagnostics_request_validates_payload_and_rejects_unknown_fields() {
        let dir = TestDir::new();
        let ctx = DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: None,
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        };

        assert!(handle_diagnostics_request(br#"{"action":"run"}"#, &ctx).is_ok());
        assert!(handle_diagnostics_request(br#"{"action":"run","extra":1}"#, &ctx).is_err());
        assert!(handle_diagnostics_request(br#"{"action":"other"}"#, &ctx).is_err());
        assert!(handle_diagnostics_request(b"not-json", &ctx).is_err());

        let oversized = vec![b' '; MAX_REQUEST_BYTES + 1];
        assert!(handle_diagnostics_request(&oversized, &ctx).is_err());
    }

    #[test]
    fn sandbox_posture_covers_all_three_states() {
        let dir = TestDir::new();
        let bin = TestDir::new();

        let enabled = run_diagnostics(&DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: Some(bin.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        assert_eq!(
            enabled.checks.iter().find(|c| c.id == "sandbox_posture").unwrap().status,
            CheckStatus::Pass
        );

        let disabled = run_diagnostics(&DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: Some(bin.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostDisabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        assert_eq!(
            disabled.checks.iter().find(|c| c.id == "sandbox_posture").unwrap().status,
            CheckStatus::Fail
        );

        // CliUnverified with exe_dir missing naru-cef.exe -> Fail
        let cli_missing_host = run_diagnostics(&DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: Some(bin.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::CliUnverified,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        assert_eq!(
            cli_missing_host
                .checks
                .iter()
                .find(|c| c.id == "sandbox_posture")
                .unwrap()
                .status,
            CheckStatus::Fail
        );

        // CliUnverified with naru-cef.exe present -> Warn
        fs::write(bin.path().join("naru-cef.exe"), b"stub").unwrap();
        let cli_present_host = run_diagnostics(&DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: Some(bin.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::CliUnverified,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        assert_eq!(
            cli_present_host
                .checks
                .iter()
                .find(|c| c.id == "sandbox_posture")
                .unwrap()
                .status,
            CheckStatus::Warn
        );
    }

    #[test]
    fn helper_binaries_policy_classification_covers_missing_tampered_unsigned_and_signed() {
        let (st, detail) =
            classify_helper_binaries_outcome(&["naru-cli.exe"], &[], &[], 6, 7, false);
        assert_eq!(st, CheckStatus::Fail);
        assert!(detail.contains("naru-cli.exe"));

        let (st, detail) =
            classify_helper_binaries_outcome(&[], &["naru-cef.dll"], &[], 6, 7, false);
        assert_eq!(st, CheckStatus::Fail);
        assert!(detail.contains("naru-cef.dll"));

        // Unsigned with enforce_signed=false -> Warn with unsigned_local_dev (NEVER Pass!)
        let (st, detail) = classify_helper_binaries_outcome(
            &[],
            &[],
            &["naru-cef.exe", "naru-cli.exe"],
            5,
            7,
            false,
        );
        assert_eq!(st, CheckStatus::Warn);
        assert!(detail.contains("unsigned_local_dev"));

        // Unsigned with enforce_signed=true -> Fail
        let (st, _) =
            classify_helper_binaries_outcome(&[], &[], &["naru-cef.exe"], 6, 7, true);
        assert_eq!(st, CheckStatus::Fail);

        // All 7 signed -> Pass with signed_valid
        let (st, detail) = classify_helper_binaries_outcome(&[], &[], &[], 7, 7, true);
        assert_eq!(st, CheckStatus::Pass);
        assert!(detail.contains("signed_valid"));
    }

    #[cfg(windows)]
    fn find_signed_windows_pe() -> PathBuf {
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let mut candidates = vec![
            sys_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            sys_root.join(r"System32\notepad.exe"),
            sys_root.join(r"System32\cmd.exe"),
            sys_root.join(r"explorer.exe"),
            sys_root.join(r"System32\kernel32.dll"),
            sys_root.join(r"System32\ntdll.dll"),
        ];
        if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
            let pf86 = PathBuf::from(pf86);
            candidates.push(pf86.join(r"Microsoft\EdgeWebView\Application\msedgewebview2.exe"));
            candidates.push(pf86.join(r"Microsoft\Edge\Application\msedge.exe"));
            candidates.push(pf86.join(r"Windows Defender\MpCmdRun.exe"));
        }
        for candidate in candidates {
            if candidate.is_file()
                && candidate
                    .metadata()
                    .is_ok_and(|m| m.len() <= 32 * 1024 * 1024)
                && matches!(
                    verify_pe_signature(&candidate, None),
                    SignatureStatus::ValidTrustedPublisher { .. }
                )
            {
                return candidate;
            }
        }
        panic!("expected at least one signed Windows PE binary");
    }

    #[cfg(windows)]
    #[test]
    fn windows_helper_binaries_real_pe_unsigned_tampered_and_signed() {
        let profile = TestDir::new();
        let bin_dir = TestDir::new();

        // 1. Copy unsigned current test exe to all 7 slots -> Warn (unsigned_local_dev) when unpinned, Fail when require_signed=true
        let unsigned_src = std::env::current_exe().unwrap();
        for name in REQUIRED_HELPER_BINARIES {
            fs::copy(&unsigned_src, bin_dir.path().join(name)).unwrap();
        }
        let dev_report = run_diagnostics(&DiagnosticsContext {
            profile_dir: profile.path(),
            exe_dir: Some(bin_dir.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        let dev_check = dev_report
            .checks
            .iter()
            .find(|c| c.id == "helper_binaries")
            .unwrap();
        if EXPECTED_PUBLISHER_SHA256.is_none() {
            assert_eq!(dev_check.status, CheckStatus::Warn);
            assert!(dev_check.detail.contains("unsigned_local_dev"));
        } else {
            assert_eq!(dev_check.status, CheckStatus::Fail);
        }

        let strict_report = run_diagnostics(&DiagnosticsContext {
            profile_dir: profile.path(),
            exe_dir: Some(bin_dir.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: true,
        });
        assert_eq!(
            strict_report
                .checks
                .iter()
                .find(|c| c.id == "helper_binaries")
                .unwrap()
                .status,
            CheckStatus::Fail
        );

        // 2. Copy a validly signed Windows PE to all 7 slots -> Pass (signed_valid) when unpinned
        let signed_src = find_signed_windows_pe();
        let signed_bin_dir = TestDir::new();
        for name in REQUIRED_HELPER_BINARIES {
            fs::copy(&signed_src, signed_bin_dir.path().join(name)).unwrap();
        }
        if EXPECTED_PUBLISHER_SHA256.is_none() {
            let signed_report = run_diagnostics(&DiagnosticsContext {
                profile_dir: profile.path(),
                exe_dir: Some(signed_bin_dir.path()),
                current_version: "1.0.0",
                sandbox_posture: SandboxPosture::HostEnabled,
                is_debug_build: false,
                require_signed_binaries: true,
            });
            let signed_check = signed_report
                .checks
                .iter()
                .find(|c| c.id == "helper_binaries")
                .unwrap();
            assert_eq!(signed_check.status, CheckStatus::Pass, "{signed_check:?}");
            assert!(signed_check.detail.contains("signed_valid"));
        }

        // 3. Flip 1 byte in one signed binary -> UntrustedOrTampered -> Fail even with require_signed_binaries=false!
        let tampered_path = signed_bin_dir.path().join("naru-cef.dll");
        let mut bytes = fs::read(&tampered_path).unwrap();
        let flip = bytes.len() / 2;
        bytes[flip] ^= 0xFF;
        fs::write(&tampered_path, &bytes).unwrap();

        let tampered_report = run_diagnostics(&DiagnosticsContext {
            profile_dir: profile.path(),
            exe_dir: Some(signed_bin_dir.path()),
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        let tampered_check = tampered_report
            .checks
            .iter()
            .find(|c| c.id == "helper_binaries")
            .unwrap();
        assert_eq!(tampered_check.status, CheckStatus::Fail);
        assert!(tampered_check.detail.contains("naru-cef.dll"));
    }

    #[cfg(windows)]
    #[test]
    fn uninitialized_profile_reports_warn_not_spurious_fail_and_never_leaks_paths() {
        let base = TestDir::new();
        let uninit_profile = base.path().join("brand-new-profile").join("sub");
        assert!(!uninit_profile.exists());

        let report = run_diagnostics(&DiagnosticsContext {
            profile_dir: &uninit_profile,
            exe_dir: None,
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::CliUnverified,
            is_debug_build: false,
            require_signed_binaries: false,
        });

        let prof = report
            .checks
            .iter()
            .find(|c| c.id == "profile_dir_security")
            .unwrap();
        assert_eq!(prof.status, CheckStatus::Warn, "{prof:?}");
        assert!(prof.detail.contains("profile_not_initialized"));

        let vault = report.checks.iter().find(|c| c.id == "vault_health").unwrap();
        assert_eq!(vault.status, CheckStatus::Pass, "{vault:?}");

        let storage = report
            .checks
            .iter()
            .find(|c| c.id == "storage_health")
            .unwrap();
        assert_eq!(storage.status, CheckStatus::Pass, "{storage:?}");

        let serialized = serde_json::to_string(&report).unwrap();
        let base_str = base.path().to_string_lossy();
        assert!(
            !serialized.contains(base_str.as_ref()),
            "raw OS path leaked into diagnostics report: {serialized}"
        );
        assert!(!serialized.contains("brand-new-profile"));
    }

    #[cfg(windows)]
    #[test]
    fn ntfs_hardened_profile_secret_leak_negative_test_and_vault_hardlink_detection() {
        let base = TestDir::new();
        let profile = base.path().join("ntfs-prof");
        let _held_prof = crate::windows_security::prepare_private_directory(
            &profile,
            crate::windows_security::AclPolicy::default(),
        )
        .unwrap();
        let naru_dir = profile.join("naru");
        let _held_naru = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .unwrap();

        // Plant canary secrets inside workspace.json and cef-errors/ — diagnostics MUST NEVER read or leak them!
        let ws_canary = "CANARY_WS_SECRET_sk-proj-99999_password=do_not_read";
        fs::write(naru_dir.join("workspace.json"), ws_canary).unwrap();
        let err_dir = profile.join("cef-errors");
        fs::create_dir_all(&err_dir).unwrap();
        let err_canary = "CANARY_ERR_SECRET_ghp_88888_Bearer_leak";
        fs::write(err_dir.join("crash-1.log"), err_canary).unwrap();

        // Plant vault.dpapi without vault.lock.dpapi -> Warn ("마스터 잠금 미설정")
        let vault_path = naru_dir.join("vault.dpapi");
        fs::write(&vault_path, b"CANARY_VAULT_BYTES_eyJsecret").unwrap();

        let report = run_diagnostics(&DiagnosticsContext {
            profile_dir: &profile,
            exe_dir: None,
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });

        let prof_chk = report
            .checks
            .iter()
            .find(|c| c.id == "profile_dir_security")
            .unwrap();
        assert_eq!(prof_chk.status, CheckStatus::Pass, "{prof_chk:?}");

        let vault_chk = report.checks.iter().find(|c| c.id == "vault_health").unwrap();
        assert_eq!(vault_chk.status, CheckStatus::Warn, "{vault_chk:?}");

        let storage_chk = report
            .checks
            .iter()
            .find(|c| c.id == "storage_health")
            .unwrap();
        assert_eq!(storage_chk.status, CheckStatus::Warn, "{storage_chk:?}");
        assert!(storage_chk.detail.contains("cef-errors 1건"));

        let json_out = serde_json::to_string(&report).unwrap();
        for canary in [
            "CANARY_WS_SECRET",
            "CANARY_ERR_SECRET",
            "CANARY_VAULT_BYTES",
            "do_not_read",
            "ntfs-prof",
        ] {
            assert!(
                !json_out.contains(canary),
                "canary '{canary}' leaked into diagnostics JSON: {json_out}"
            );
        }

        // Now add a hardlink to vault.dpapi -> vault_health MUST Fail!
        let hardlink_alias = naru_dir.join("vault-hardlink-alias.tmp");
        fs::hard_link(&vault_path, &hardlink_alias).unwrap();
        let hl_report = run_diagnostics(&DiagnosticsContext {
            profile_dir: &profile,
            exe_dir: None,
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        let hl_vault = hl_report
            .checks
            .iter()
            .find(|c| c.id == "vault_health")
            .unwrap();
        assert_eq!(hl_vault.status, CheckStatus::Fail, "{hl_vault:?}");
        assert!(hl_vault.detail.contains("하드링크"));
        let _ = fs::remove_file(&hardlink_alias);

        // Corrupt vault.lock.dpapi -> vault_health MUST Fail!
        fs::write(naru_dir.join("vault.lock.dpapi"), b"not-valid-dpapi").unwrap();
        let corrupt_report = run_diagnostics(&DiagnosticsContext {
            profile_dir: &profile,
            exe_dir: None,
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        let corrupt_vault = corrupt_report
            .checks
            .iter()
            .find(|c| c.id == "vault_health")
            .unwrap();
        assert_eq!(corrupt_vault.status, CheckStatus::Fail, "{corrupt_vault:?}");
    }

    #[cfg(windows)]
    #[test]
    fn version_identity_and_cef_errors_cap_behave_as_specified() {
        let dir = TestDir::new();
        let err_dir = dir.path().join("cef-errors");
        fs::create_dir_all(&err_dir).unwrap();
        for idx in 0..260 {
            fs::write(err_dir.join(format!("e-{idx:03}.log")), b"x").unwrap();
        }

        let dbg_report = run_diagnostics(&DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: None,
            current_version: "1.0.0",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: true,
            require_signed_binaries: false,
        });
        assert_eq!(
            dbg_report
                .checks
                .iter()
                .find(|c| c.id == "version_identity")
                .unwrap()
                .status,
            CheckStatus::Warn
        );
        let storage = dbg_report
            .checks
            .iter()
            .find(|c| c.id == "storage_health")
            .unwrap();
        assert_eq!(storage.status, CheckStatus::Warn);
        assert!(storage.detail.contains("cef-errors 256+건"), "{storage:?}");

        let bad_ver = run_diagnostics(&DiagnosticsContext {
            profile_dir: dir.path(),
            exe_dir: None,
            current_version: "not-a-semver",
            sandbox_posture: SandboxPosture::HostEnabled,
            is_debug_build: false,
            require_signed_binaries: false,
        });
        assert_eq!(
            bad_ver
                .checks
                .iter()
                .find(|c| c.id == "version_identity")
                .unwrap()
                .status,
            CheckStatus::Fail
        );
        assert_eq!(bad_ver.overall, CheckStatus::Fail);
        assert!(!bad_ver.ok);
    }
}
