//! Read-only Windows desktop window inspector tool (`os_window`).
//!
//! Enumerates ONLY visible, non-zero-area, non-empty-title top-level windows via
//! read-only Win32 APIs (`EnumWindows`, `IsWindowVisible`, `GetWindowTextLengthW`,
//! `GetWindowTextW`, `GetWindowRect`, `GetWindowThreadProcessId`), redacts sensitive
//! window titles (vaults, password managers, incognito/private browsers, 2FA/banking/
//! wallets, secret tokens, and Luhn PANs), strips ASCII control and Unicode Format/BiDi
//! characters, enforces strict bounds, and requires explicit per-invocation
//! `ActionConfirmation` in `PermissionMode::Guard`.

use super::run_command::scrub_command_output;
use super::{ExecutionMode, Tool, ToolContext, ToolOutput};
use crate::agent_rt::permission::PermissionRequest;
use crate::agent_rt::session::SuspensionKind;
use serde_json::{json, Value};
use std::sync::Arc;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

pub const OS_WINDOW: &str = "os_window";
pub const MAX_INSPECTED_WINDOWS: usize = 64;
pub const MAX_WINDOW_TITLE_CHARS: usize = 120;
pub const MAX_OS_WINDOW_OUTPUT_BYTES: usize = 16 * 1024;
pub const REDACTED_WINDOW_TITLE: &str = "[REDACTED_WINDOW]";
const MAX_WIN32_TITLE_UTF16: usize = 512;
const MAX_FILTER_CHARS: usize = 64;

const TOOL_DESCRIPTION: &str = "Inspect currently visible top-level desktop windows (read-only) \
    with sensitive title redaction, BiDi sanitization, bounded output, and explicit user \
    confirmation before enumerating windows.";

const SENSITIVE_TITLE_KEYWORDS: &[&str] = &[
    "vault",
    "password",
    "bitwarden",
    "1password",
    "keepass",
    "keychain",
    "private",
    "incognito",
    "inprivate",
    "authenticator",
    "2fa",
    "totp",
    "recovery",
    "mnemonic",
    "seed",
    "wallet",
    "metamask",
    "tor browser",
    "naru vault",
    "시크릿",
    "금고",
    "비밀번호",
    "인증서",
    "otp",
    "banking",
    "보안",
    "계좌",
    "결제",
    "은행",
    "지갑",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WindowRect {
    pub fn has_positive_area(self) -> bool {
        self.right > self.left && self.bottom > self.top
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WindowInfo {
    pub hwnd_hex: String,
    pub pid: u32,
    pub title: String,
    pub visible: bool,
    pub rect: WindowRect,
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawWindowRecord {
    pub hwnd: usize,
    pub pid: u32,
    pub title: String,
    pub visible: bool,
    pub rect: WindowRect,
}

pub trait WindowEnumerator: Send + Sync {
    fn enumerate_top_level(&self) -> Result<Vec<RawWindowRecord>, String>;
    fn enumerate_top_level_with_status(&self) -> Result<(Vec<RawWindowRecord>, bool), String> {
        self.enumerate_top_level().map(|items| (items, false))
    }
}

pub struct SystemWindowEnumerator;

impl WindowEnumerator for SystemWindowEnumerator {
    fn enumerate_top_level(&self) -> Result<Vec<RawWindowRecord>, String> {
        enumerate_system_windows().map(|(items, _)| items)
    }

    fn enumerate_top_level_with_status(&self) -> Result<(Vec<RawWindowRecord>, bool), String> {
        enumerate_system_windows()
    }
}

pub struct OsWindowTool {
    enumerator: Arc<dyn WindowEnumerator>,
}

impl Default for OsWindowTool {
    fn default() -> Self {
        Self::new()
    }
}

impl OsWindowTool {
    pub fn new() -> Self {
        Self {
            enumerator: Arc::new(SystemWindowEnumerator),
        }
    }

    pub fn with_enumerator(enumerator: Arc<dyn WindowEnumerator>) -> Self {
        Self { enumerator }
    }
}

fn strip_control_and_format(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| !ch.is_control() && !matches!(ch.general_category(), GeneralCategory::Format))
        .collect()
}

/// Returns `true` when a desktop window title matches any sensitive privacy/credential
/// keyword or contains a secret token / PEM header / Luhn PAN pattern.
pub fn should_redact_window_title(title: &str) -> bool {
    let cleaned = strip_control_and_format(title);
    let lower = cleaned.to_lowercase();
    if SENSITIVE_TITLE_KEYWORDS
        .iter()
        .any(|kw| lower.contains(kw))
    {
        return true;
    }
    let scrubbed = scrub_command_output(&cleaned);
    scrubbed != cleaned
}

/// Sanitizes a single raw window record into a privacy-safe [`WindowInfo`].
/// Returns `None` for invisible, zero-area, or empty-title windows.
pub fn sanitize_window_record(raw: &RawWindowRecord) -> Option<WindowInfo> {
    if !raw.visible || !raw.rect.has_positive_area() {
        return None;
    }
    let cleaned = strip_control_and_format(&raw.title);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = should_redact_window_title(trimmed);
    let title = if redacted {
        REDACTED_WINDOW_TITLE.to_owned()
    } else {
        trimmed.chars().take(MAX_WINDOW_TITLE_CHARS).collect()
    };
    Some(WindowInfo {
        hwnd_hex: format!("0x{:08X}", raw.hwnd),
        pid: raw.pid,
        title,
        visible: true,
        rect: raw.rect,
        redacted,
    })
}

fn parse_filter(arguments: &Value) -> Result<Option<String>, String> {
    let Some(obj) = arguments.as_object() else {
        return Err("os_window 인수는 JSON 객체여야 합니다.".to_owned());
    };
    for key in obj.keys() {
        if key != "filter" {
            return Err(format!("알 수 없는 인수입니다: {key}"));
        }
    }
    match obj.get("filter") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.chars()
                .any(|ch| ch.is_control() || matches!(ch.general_category(), GeneralCategory::Format))
            {
                return Err("filter에 제어 문자 또는 BiDi 문자가 포함되어 있습니다.".to_owned());
            }
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > MAX_FILTER_CHARS {
                return Err(format!(
                    "filter는 최대 {MAX_FILTER_CHARS}자까지 허용됩니다."
                ));
            }
            Ok(Some(trimmed.to_lowercase()))
        }
        Some(_) => Err("filter는 문자열이어야 합니다.".to_owned()),
    }
}

/// Filters, redacts, caps to [`MAX_INSPECTED_WINDOWS`], and caps serialized JSON bytes
/// to [`MAX_OS_WINDOW_OUTPUT_BYTES`].
///
/// Note: `filter_lower` NEVER matches against raw redacted window titles so a filter query
/// cannot be used as an oracle to probe private/vault window titles.
pub fn build_inspected_window_payload(
    raw_windows: &[RawWindowRecord],
    filter_lower: Option<&str>,
) -> Result<(Vec<WindowInfo>, bool, String), String> {
    let mut windows = Vec::new();
    let mut truncated = false;

    for raw in raw_windows {
        let Some(info) = sanitize_window_record(raw) else {
            continue;
        };
        if let Some(needle) = filter_lower {
            if info.redacted || !info.title.to_lowercase().contains(needle) {
                continue;
            }
        }
        if windows.len() >= MAX_INSPECTED_WINDOWS {
            truncated = true;
            break;
        }
        windows.push(info);
    }

    loop {
        let payload = json!({
            "count": windows.len(),
            "truncated": truncated,
            "windows": &windows,
        });
        let encoded = serde_json::to_string(&payload)
            .map_err(|_| "창 목록 JSON 직렬화에 실패했습니다.".to_owned())?;
        if encoded.len() <= MAX_OS_WINDOW_OUTPUT_BYTES {
            return Ok((windows, truncated, encoded));
        }
        truncated = true;
        if windows.pop().is_none() {
            let empty = json!({
                "count": 0,
                "truncated": true,
                "windows": [],
            })
            .to_string();
            return Ok((Vec::new(), true, empty));
        }
    }
}

const MAX_RAW_ENUM_WINDOWS: usize = 256;

#[cfg(windows)]
fn enumerate_system_windows() -> Result<(Vec<RawWindowRecord>, bool), String> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsWindowVisible,
    };

    struct Collector {
        items: Vec<RawWindowRecord>,
        overflowed: bool,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if lparam.0 == 0 {
                return BOOL(0);
            }
            let collector = &mut *(lparam.0 as *mut Collector);
            if collector.items.len() >= MAX_RAW_ENUM_WINDOWS {
                collector.overflowed = true;
                return BOOL(0);
            }
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return BOOL(1);
            }
            let win_rect = WindowRect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            };
            if !win_rect.has_positive_area() {
                return BOOL(1);
            }
            let raw_len = GetWindowTextLengthW(hwnd);
            if raw_len <= 0 {
                return BOOL(1);
            }
            let mut buf = [0u16; MAX_WIN32_TITLE_UTF16];
            let copied = GetWindowTextW(hwnd, &mut buf);
            if copied <= 0 {
                return BOOL(1);
            }
            let valid_len = (copied as usize).min(buf.len());
            let title = String::from_utf16_lossy(&buf[..valid_len]);
            let mut pid: u32 = 0;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            collector.items.push(RawWindowRecord {
                hwnd: hwnd.0 as usize,
                pid,
                title,
                visible: true,
                rect: win_rect,
            });
            BOOL(1)
        }))
        .unwrap_or(BOOL(0))
    }

    let mut collector = Collector {
        items: Vec::with_capacity(MAX_INSPECTED_WINDOWS),
        overflowed: false,
    };
    let lparam = LPARAM((&mut collector as *mut Collector) as isize);
    // `EnumWindows` returns `Err` when our callback stops early at `MAX_RAW_ENUM_WINDOWS`.
    let _ = unsafe { EnumWindows(Some(enum_proc), lparam) };
    Ok((collector.items, collector.overflowed))
}

#[cfg(not(windows))]
fn enumerate_system_windows() -> Result<(Vec<RawWindowRecord>, bool), String> {
    Err("os_window 도구는 Windows 환경에서만 지원됩니다.".to_owned())
}

impl Tool for OsWindowTool {
    fn name(&self) -> &str {
        OS_WINDOW
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "filter": {
                    "type": "string",
                    "maxLength": MAX_FILTER_CHARS,
                    "description": "Optional case-insensitive title substring filter (never matches redacted windows)."
                }
            },
            "additionalProperties": false
        })
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        let filter = arguments
            .get("filter")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Some(match filter {
            Some(f) => format!("OS 창 목록 조회 (필터: {f})"),
            None => "OS 창 목록 조회".to_owned(),
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let filter_lower = parse_filter(arguments)?;

        let permit = context.gate.permit(
            &PermissionRequest::Tool {
                name: OS_WINDOW,
                args: arguments,
            },
            context.cwd,
        );
        if let Some(denied) = permit.denied {
            return Err(denied);
        }

        let confirmation = context.gate.ask(
            SuspensionKind::ActionConfirmation,
            json!({
                "title": "열린 Windows 창 목록 조회",
                "message": "현재 화면에 표시된 최상위 Windows 창 제목·위치·PID를 읽기 전용으로 조회할까요? 민감한 제목(금고·비밀번호·시크릿·금융 등)은 자동으로 가려집니다.",
            }),
        )?;

        match confirmation.get("verdict").and_then(Value::as_str) {
            Some("confirm") => {}
            Some("cancel") => {
                return Err("사용자가 OS 창 목록 조회를 승인하지 않았습니다.".to_owned());
            }
            _ => {
                return Err("OS 창 목록 조회 확인 응답이 올바르지 않습니다.".to_owned());
            }
        }

        let (raw_windows, raw_truncated) = self.enumerator.enumerate_top_level_with_status()?;
        let (windows, payload_truncated, encoded) =
            build_inspected_window_payload(&raw_windows, filter_lower.as_deref())?;
        let truncated = raw_truncated || payload_truncated;
        let final_encoded = if raw_truncated && !payload_truncated {
            let rewritten = json!({
                "count": windows.len(),
                "truncated": true,
                "windows": &windows,
            });
            let text = serde_json::to_string(&rewritten)
                .map_err(|_| "창 목록 JSON 직렬화에 실패했습니다.".to_owned())?;
            if text.len() <= MAX_OS_WINDOW_OUTPUT_BYTES {
                text
            } else {
                encoded
            }
        } else {
            encoded
        };
        Ok(ToolOutput::text(final_encoded).with_details(json!({
            "count": windows.len(),
            "truncated": truncated,
            "redacted_count": windows.iter().filter(|w| w.redacted).count(),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::gate::{Permit, UserGate, NOBODY_TO_ASK};
    use crate::agent_rt::permission::{PermissionEvaluator, PermissionRules, Verdict};
    use crate::agent_rt::session::PermissionMode;
    use crate::agent_rt::tools::testing::Bench;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeEnumerator {
        windows: Vec<RawWindowRecord>,
        raw_truncated: bool,
    }
    impl FakeEnumerator {
        fn new(windows: Vec<RawWindowRecord>) -> Self {
            Self {
                windows,
                raw_truncated: false,
            }
        }
    }
    impl WindowEnumerator for FakeEnumerator {
        fn enumerate_top_level(&self) -> Result<Vec<RawWindowRecord>, String> {
            Ok(self.windows.clone())
        }

        fn enumerate_top_level_with_status(&self) -> Result<(Vec<RawWindowRecord>, bool), String> {
            Ok((self.windows.clone(), self.raw_truncated))
        }
    }

    struct ScriptedGate {
        evaluator: Arc<PermissionEvaluator>,
        response: Result<Value, String>,
        ask_calls: AtomicUsize,
    }

    impl ScriptedGate {
        fn new(evaluator: PermissionEvaluator, response: Result<Value, String>) -> Self {
            Self {
                evaluator: Arc::new(evaluator),
                response,
                ask_calls: AtomicUsize::new(0),
            }
        }
    }

    impl UserGate for ScriptedGate {
        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            Arc::clone(&self.evaluator)
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            match self.evaluator.evaluate(request) {
                Verdict::Deny { source } => Permit::denied(
                    crate::agent_rt::permission::denial_message(request, shown, source),
                ),
                _ => Permit::allowed(),
            }
        }

        fn ask(&self, kind: SuspensionKind, _request: Value) -> Result<Value, String> {
            assert_eq!(kind, SuspensionKind::ActionConfirmation);
            self.ask_calls.fetch_add(1, Ordering::SeqCst);
            self.response.clone()
        }
    }

    fn sample_window(hwnd: usize, title: &str) -> RawWindowRecord {
        RawWindowRecord {
            hwnd,
            pid: 1234,
            title: title.to_owned(),
            visible: true,
            rect: WindowRect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
        }
    }

    #[test]
    fn os_window_redacts_vault_private_titles_and_enforces_bounds() {
        for sensitive in [
            "Naru Vault - Unlock",
            "Bitwarden Password Manager",
            "1Password - Work",
            "KeePassXC",
            "InPrivate - Microsoft Edge",
            "Incognito - Chrome",
            "Google Authenticator 2FA",
            "MetaMask Wallet",
            "Tor Browser",
            "KB 국민은행 계좌 이체",
            "비밀번호 설정",
            "시크릿 모드",
            "금고 관리",
            "공동인증서 선택",
            "TOTP Recovery Seed",
            "결제 보안 확인",
            "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
            "Card 4111-1111-1111-1111",
        ] {
            assert!(
                should_redact_window_title(sensitive),
                "expected redaction for: {sensitive}"
            );
            let sanitized = sanitize_window_record(&sample_window(0x100, sensitive)).unwrap();
            assert!(sanitized.redacted);
            assert_eq!(sanitized.title, REDACTED_WINDOW_TITLE);
        }

        // Invisible, zero-area, and empty windows are dropped.
        let mut hidden = sample_window(0x1, "Hidden Vault");
        hidden.visible = false;
        assert!(sanitize_window_record(&hidden).is_none());

        let mut zero_area = sample_window(0x2, "Zero Area");
        zero_area.rect.right = zero_area.rect.left;
        assert!(sanitize_window_record(&zero_area).is_none());

        assert!(sanitize_window_record(&sample_window(0x3, "   \u{202E}\x07  ")).is_none());

        // BiDi & control chars stripped and capped at MAX_WINDOW_TITLE_CHARS.
        let dirty = format!("Editor\u{202E}\x07 {}", "A".repeat(200));
        let clean = sanitize_window_record(&sample_window(0x4, &dirty)).unwrap();
        assert!(!clean.redacted);
        assert!(!clean.title.contains('\u{202E}'));
        assert!(!clean.title.contains('\x07'));
        assert_eq!(clean.title.chars().count(), MAX_WINDOW_TITLE_CHARS);

        // Max 64 windows enforced and filter never matches redacted raw title.
        let mut many: Vec<RawWindowRecord> = (0..80)
            .map(|i| sample_window(i + 1, &format!("Window {i}")))
            .collect();
        many.insert(0, sample_window(0x999, "1Password Secret Vault"));
        let (items, truncated, encoded) = build_inspected_window_payload(&many, None).unwrap();
        assert_eq!(items.len(), MAX_INSPECTED_WINDOWS);
        assert!(truncated);
        assert!(encoded.len() <= MAX_OS_WINDOW_OUTPUT_BYTES);
        assert_eq!(items[0].title, REDACTED_WINDOW_TITLE);
        assert!(items[0].redacted);

        // Filter oracle resistance: searching for "1password" must NOT return redacted entry.
        let (filtered, _, _) =
            build_inspected_window_payload(&many, Some("1password")).unwrap();
        assert!(filtered.is_empty());
    }

    #[test]
    fn os_window_enforces_guard_approval_and_closed_gate_rejection() {
        let mut bench = Bench::new();
        let tool = OsWindowTool::with_enumerator(Arc::new(FakeEnumerator::new(vec![
            sample_window(0x10, "Naru Browser"),
            sample_window(0x20, "Bitwarden Vault"),
        ])));
        assert_eq!(tool.execution_mode(), ExecutionMode::Sequential);
        assert!(tool.description().len() > 40 && tool.description().is_ascii());

        // ClosedGate rejects because nobody can confirm.
        let err = bench.run(&tool, json!({})).unwrap_err();
        assert_eq!(err, NOBODY_TO_ASK);

        // Cancel verdict blocks enumeration.
        let cancel_gate = Arc::new(ScriptedGate::new(
            bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
            Ok(json!({"verdict": "cancel"})),
        ));
        bench.gate = cancel_gate.clone();
        assert!(bench.run(&tool, json!({})).is_err());
        assert_eq!(cancel_gate.ask_calls.load(Ordering::SeqCst), 1);

        // Confirm verdict returns sanitized JSON with redaction.
        let confirm_gate = Arc::new(ScriptedGate::new(
            bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
            Ok(json!({"verdict": "confirm"})),
        ));
        bench.gate = confirm_gate.clone();
        let output = bench.run(&tool, json!({})).unwrap();
        assert!(!output.is_error);
        assert_eq!(confirm_gate.ask_calls.load(Ordering::SeqCst), 1);
        let text = crate::agent_rt::tools::testing::text_of(&output);
        assert!(text.contains("Naru Browser"));
        assert!(text.contains(REDACTED_WINDOW_TITLE));
        assert!(!text.contains("Bitwarden"));

        // Raw enumerator overflow flag propagates even when filtered/sanitized count <= 64.
        let overflow_tool = OsWindowTool::with_enumerator(Arc::new(FakeEnumerator {
            windows: vec![sample_window(0x30, "Visible Window")],
            raw_truncated: true,
        }));
        let overflow_out = bench.run(&overflow_tool, json!({})).unwrap();
        assert_eq!(overflow_out.details["truncated"], true);
        let overflow_text = crate::agent_rt::tools::testing::text_of(&overflow_out);
        let parsed: Value = serde_json::from_str(&overflow_text).unwrap();
        assert_eq!(parsed["truncated"], true);
    }

    #[cfg(windows)]
    #[test]
    fn system_enumerator_runs_read_only_without_panicking() {
        let (windows, _truncated) = enumerate_system_windows().unwrap();
        assert!(windows.len() <= MAX_RAW_ENUM_WINDOWS);
        for w in &windows {
            assert!(w.visible);
            assert!(w.rect.has_positive_area());
        }
    }
}
