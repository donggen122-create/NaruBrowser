//! Host-atomic, zero-TOCTOU active Vault credential & TOTP injection into the focused
//! input element of a verified main-frame, non-OTR, non-Naru web tab.
//!
//! Security invariants:
//! - Enforces `snap1.target_is_main && snap1.frame_ids_top_to_target.len() == 1` (main-frame only,
//!   fail-closed for subframes because CDP `Runtime.evaluate` without `contextId` inspects the
//!   main frame only).
//! - Verifies `EntryOriginBinding` origin match BEFORE any Vault secret checkout.
//! - `AutofillFieldKind::Username` reads ONLY non-secret `EntryOriginBinding.username_label`
//!   and NEVER decrypts `vault.dpapi` passwords.
//! - For `Password` and `TotpCode`, executes strict TOCTOU ordering:
//!   1. `snap1` + `tree1` + `probe1` (rejecting Shadow DOM, iframe ancestors, external form
//!      action, contentEditable, hidden/disabled/readonly, or mismatched input type).
//!   2. Zeroizing `Secret` checkout from Vault.
//!   3. Immediate re-verification (`snap2` + `tree2` + `probe2`) RIGHT BEFORE `Input.insertText`,
//!      asserting identical main-frame identity, origin, normalized href, tag, elementId/name,
//!      and inputType.
//! - Uses ONLY `serde_json::Value` (no `serde` derive or `unicode-properties` in `cef-host`).
//! - Never dispatches Enter keys, `Input.dispatchKeyEvent`, or `form.submit()`.

use crate::autofill_frame::{
    resolve_target_cdp_frame_id, verify_host_and_cdp_autofill,
    verify_host_and_cdp_card_autofill_with_trusted_psp, HostCefFrameSnapshot,
};
use naru_browser::shell_core::vault::{
    autofill_guard::{
        AutofillDecision, AutofillFieldKind, DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
    },
    payment_policy::unix_secs_to_year_month,
    Secret,
};
use serde_json::{json, Value};
use std::{
    fmt,
    sync::atomic::{compiler_fence, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use url::Url;

pub const MAX_FILL_ORIGIN_BYTES: usize = 512;
pub const MAX_FILL_ENTRY_NAME_CHARS: usize = 80;
pub const MAX_FILL_REQUEST_BYTES: usize = 4_096;
pub const MAX_USERNAME_LABEL_CHARS: usize = 120;

/// Read-only CDP `Runtime.evaluate` expression (run in an isolated world) that probes the focused
/// `<input>` element in the main frame without piercing Shadow DOM or mutating page state.
pub const FOCUSED_ELEMENT_PROBE_JS: &str = r#"(() => {
  try {
    if (!document || !window || !window.location) {
      return { ok: false, reason: "no_focus" };
    }
    let hasIframeAncestors = false;
    try {
      hasIframeAncestors = window.self !== window.top || Boolean(window.frameElement);
    } catch (_) {
      hasIframeAncestors = true;
    }
    const el = document.activeElement;
    const inShadowDom = Boolean(el && el.shadowRoot && el.shadowRoot.activeElement);
    if (!el || !el.isConnected || inShadowDom || el.tagName !== "INPUT") {
      return {
        ok: false,
        reason: inShadowDom ? "shadow_dom" : "not_input",
        inShadowDom,
        hasIframeAncestors
      };
    }
    const pageOrigin = String(window.location.origin || "");
    const baseHref = String(document.baseURI || window.location.href || "");
    let formTargetExternal = false;
    try {
      const baseOrigin = new URL(baseHref, window.location.href).origin;
      if (baseOrigin !== pageOrigin) {
        formTargetExternal = true;
      }
    } catch (_) {
      formTargetExternal = true;
    }
    const checkFormTargetUrl = (rawTarget) => {
      if (!rawTarget || String(rawTarget).trim() === "") return;
      try {
        const resolved = new URL(String(rawTarget), baseHref);
        if (resolved.origin !== pageOrigin) {
          formTargetExternal = true;
        }
      } catch (_) {
        formTargetExternal = true;
      }
    };
    const form = el.form || (typeof el.closest === "function" ? el.closest("form") : null);
    if (form) {
      const rawAction = typeof form.getAttribute === "function" ? form.getAttribute("action") : "";
      checkFormTargetUrl(rawAction);
      const controls = form.elements ? Array.from(form.elements) : [];
      for (const ctrl of document.querySelectorAll("[formaction]")) {
        if (ctrl && ctrl.form === form && !controls.includes(ctrl)) {
          controls.push(ctrl);
        }
      }
      for (const ctrl of controls) {
        if (ctrl && typeof ctrl.getAttribute === "function") {
          const fa = ctrl.getAttribute("formaction");
          if (fa !== null) checkFormTargetUrl(fa);
        }
      }
    }
    if (typeof el.getAttribute === "function") {
      const selfFa = el.getAttribute("formaction");
      if (selfFa !== null) checkFormTargetUrl(selfFa);
    }
    const style = window.getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    const opacity = Number.parseFloat(style ? style.opacity : "1");
    const visible = Boolean(
      style &&
      style.display !== "none" &&
      style.visibility !== "hidden" &&
      style.visibility !== "collapse" &&
      Number.isFinite(opacity) && opacity > 0 &&
      rect.width > 0 && rect.height > 0
    );
    const pathParts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.parentElement && depth < 32) {
      const siblings = cur.parentElement.children;
      let idx = -1;
      for (let i = 0; i < siblings.length; i += 1) {
        if (siblings[i] === cur) {
          idx = i;
          break;
        }
      }
      pathParts.push(String(idx));
      cur = cur.parentElement;
      depth += 1;
    }
    return {
      ok: true,
      href: String(window.location.href || ""),
      origin: pageOrigin,
      isOpaqueOrigin: pageOrigin === "" || pageOrigin === "null",
      tagName: String(el.tagName || ""),
      elementId: String(el.id || ""),
      elementName: String(el.name || ""),
      inputType: String(el.type || "text").toLowerCase(),
      autocomplete: String(el.autocomplete || "").toLowerCase(),
      disabled: Boolean(el.disabled),
      readOnly: Boolean(el.readOnly),
      isContentEditable: Boolean(el.isContentEditable),
      inShadowDom,
      hasIframeAncestors,
      formTargetExternal,
      visible,
      domPath: pathParts.reverse().join("/"),
      rectLeft: Math.round(rect.left || 0),
      rectTop: Math.round(rect.top || 0),
      rectWidth: Math.round(rect.width || 0),
      rectHeight: Math.round(rect.height || 0),
      hasFocus: true
    };
  } catch (_) {
    return { ok: false, reason: "probe_error" };
  }
})()"#;

/// Inline BiDi/format character detector (no `unicode-properties` crate in `cef-host`).
pub fn is_bidi_or_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryOriginBinding {
    pub origin: String,
    pub username_label: Option<String>,
}

/// Non-secret card policy metadata checked before any card secret decryption or confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardAutofillPolicy {
    pub card_id: String,
    pub label: String,
    pub last4: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub allowed_merchants: Vec<String>,
    pub enabled: bool,
}

/// Sanitized confirmation dialog context shown BEFORE decrypting `vault.card_secret.enc`.
/// Intentionally contains zero plaintext PAN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardConfirmContext {
    pub owner_hwnd: isize,
    pub merchant_origin: String,
    pub payment_iframe_origin: Option<String>,
    pub card_id: String,
    pub card_label: String,
    pub last4: String,
    pub field_type: AutofillFieldKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillFocusedFieldRequest {
    pub entry_name: String,
    pub saved_origin: String,
    pub field_type: AutofillFieldKind,
    pub tab_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FillRejectReason {
    OriginGuard(AutofillDecision),
    OriginBindingMismatch,
    VaultLocked,
    NoFocusedTarget,
    NonMainFrameUnsupported,
    ElementNotEditable,
    FieldKindMismatch,
    ToctouFrameChanged,
    CdpUnavailable,
    SecretUnavailable,
    UsernameLabelUnavailable,
    UserConfirmationDenied,
    CardPolicyUnavailable,
}

impl FillRejectReason {
    pub const fn as_code(&self) -> &'static str {
        match self {
            Self::OriginGuard(decision) => decision.as_code(),
            Self::OriginBindingMismatch => "origin_binding_mismatch",
            Self::VaultLocked => "vault_locked",
            Self::NoFocusedTarget => "no_focused_target",
            Self::NonMainFrameUnsupported => "non_main_frame_unsupported",
            Self::ElementNotEditable => "element_not_editable",
            Self::FieldKindMismatch => "field_kind_mismatch",
            Self::ToctouFrameChanged => "toctou_frame_changed",
            Self::CdpUnavailable => "cdp_unavailable",
            Self::SecretUnavailable => "secret_unavailable",
            Self::UsernameLabelUnavailable => "username_label_unavailable",
            Self::UserConfirmationDenied => "user_confirmation_denied",
            Self::CardPolicyUnavailable => "card_policy_unavailable",
        }
    }
}

pub fn describe_autofill_denial_ko(reason: &FillRejectReason) -> &'static str {
    match reason {
        FillRejectReason::OriginGuard(AutofillDecision::Allow) => "자동 완성이 허용되었습니다.",
        FillRejectReason::OriginGuard(AutofillDecision::DenyCrossOriginAncestor) => {
            "상위 프레임과 출처가 다른 내장 프레임에서는 자동 완성을 차단했습니다."
        }
        FillRejectReason::OriginGuard(AutofillDecision::DenyInsecureScheme) => {
            "HTTPS가 아닌 안전하지 않은 연결에서는 자동 완성을 사용할 수 없습니다."
        }
        FillRejectReason::OriginGuard(AutofillDecision::DenyOpaqueSandbox) => {
            "격리(sandbox) 또는 불명확한 출처의 페이지에서는 자동 완성이 차단됩니다."
        }
        FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch) => {
            "저장된 사이트 주소 또는 허용 가맹점 출처와 현재 페이지가 일치하지 않습니다."
        }
        FillRejectReason::OriginBindingMismatch => {
            "이 항목에 바인딩된 사이트 출처가 현재 페이지와 달라 자동 완성을 차단했습니다."
        }
        FillRejectReason::VaultLocked => {
            "Vault가 잠겨 있습니다. 마스터 비밀번호 또는 Windows Hello로 잠금을 해제해 주세요."
        }
        FillRejectReason::NoFocusedTarget => {
            "현재 웹 페이지에서 포커스된 입력 필드를 찾지 못했습니다. 입력 칸을 클릭한 뒤 다시 시도해 주세요."
        }
        FillRejectReason::NonMainFrameUnsupported => {
            "다른 출처의 하위 프레임 입력 칸에는 보안을 위해 자동 완성을 지원하지 않습니다."
        }
        FillRejectReason::ElementNotEditable => {
            "현재 포커스된 요소가 읽기 전용이거나 숨겨져 있어 입력할 수 없습니다."
        }
        FillRejectReason::FieldKindMismatch => {
            "선택한 항목 유형과 현재 입력 필드의 용도(아이디/비밀번호/카드)가 맞지 않습니다."
        }
        FillRejectReason::ToctouFrameChanged => {
            "입력 직전에 페이지 주소나 포커스 대상이 변경되어 안전을 위해 자동 완성을 취소했습니다."
        }
        FillRejectReason::CdpUnavailable => {
            "브라우저 페이지 입력 채널이 준비되지 않았습니다. 페이지를 새로고침한 뒤 다시 시도해 주세요."
        }
        FillRejectReason::SecretUnavailable => {
            "저장된 자격 증명 또는 카드 비밀값을 읽지 못했습니다. Vault 항목 상태를 확인해 주세요."
        }
        FillRejectReason::UsernameLabelUnavailable => {
            "이 항목에 저장된 사용자 이름 레이블이 없어 아이디 자동 완성을 실행할 수 없습니다."
        }
        FillRejectReason::UserConfirmationDenied => {
            "사용자가 카드 자동 완성 확인 대화상자에서 입력을 취소했습니다."
        }
        FillRejectReason::CardPolicyUnavailable => {
            "결제 카드 정책이 비활성화되었거나 만료되어 자동 완성을 진행할 수 없습니다."
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillFocusedFieldOutcome {
    pub filled: bool,
    pub decision: AutofillDecision,
    pub reject_reason: Option<FillRejectReason>,
    pub vault_locked: bool,
}

impl FillFocusedFieldOutcome {
    fn reject(
        decision: AutofillDecision,
        reason: FillRejectReason,
        vault_locked: bool,
    ) -> Self {
        Self {
            filled: false,
            decision,
            reject_reason: Some(reason),
            vault_locked,
        }
    }

    pub fn to_json_value(&self) -> Value {
        json!({
            "ok": true,
            "filled": self.filled,
            "decision": self.decision.as_code(),
            "rejectReason": self.reject_reason.as_ref().map(FillRejectReason::as_code),
            "userReason": self.reject_reason.as_ref().map(describe_autofill_denial_ko),
            "vaultLocked": self.vault_locked,
        })
    }
}

/// Zeroizing UTF-8 byte buffer for transient credential and CDP payload construction.
pub struct ZeroizingUtf8(Vec<u8>);

impl ZeroizingUtf8 {
    pub fn with_capacity(cap: usize) -> Self {
        Self(Vec::with_capacity(cap))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push_slice(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn push_byte(&mut self, byte: u8) {
        self.0.push(byte);
    }
}

impl fmt::Debug for ZeroizingUtf8 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZeroizingUtf8([REDACTED])")
    }
}

impl Drop for ZeroizingUtf8 {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        for uninit in self.0.spare_capacity_mut() {
            unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Builds a CDP `Page.createIsolatedWorld` payload so `FOCUSED_ELEMENT_PROBE_JS` executes
/// outside the web page's mutable main JS world.
pub fn build_cdp_create_isolated_world_payload(msg_id: u64, frame_id: &str) -> Value {
    json!({
        "id": msg_id,
        "method": "Page.createIsolatedWorld",
        "params": {
            "frameId": frame_id,
            "worldName": "naru_autofill_probe",
            "grantUniveralAccess": false
        }
    })
}

/// Builds the read-only CDP `Runtime.evaluate` payload for `FOCUSED_ELEMENT_PROBE_JS`,
/// scoped to `contextId` when executing inside a `Page.createIsolatedWorld` execution context.
pub fn build_cdp_eval_probe_in_world_payload(msg_id: u64, context_id: Option<i64>) -> Value {
    let mut params = json!({
        "expression": FOCUSED_ELEMENT_PROBE_JS,
        "returnByValue": true,
        "awaitPromise": false,
        "userGesture": false
    });
    if let (Some(cid), Some(map)) = (context_id, params.as_object_mut()) {
        map.insert("contextId".to_owned(), Value::from(cid));
    }
    json!({
        "id": msg_id,
        "method": "Runtime.evaluate",
        "params": params
    })
}

/// Builds the read-only CDP `Runtime.evaluate` payload for `FOCUSED_ELEMENT_PROBE_JS`.
#[allow(dead_code)]
pub fn build_cdp_eval_probe_payload(msg_id: u64) -> Value {
    build_cdp_eval_probe_in_world_payload(msg_id, None)
}

/// Returns `true` iff `bytes` consists strictly of 6 or 8 ASCII digits (`b'0'..=b'9'`).
pub fn is_valid_totp_code_bytes(bytes: &[u8]) -> bool {
    (bytes.len() == 6 || bytes.len() == 8) && bytes.iter().all(u8::is_ascii_digit)
}

/// Builds a CDP `Input.insertText` JSON payload directly inside a volatile-zeroizing buffer
/// so plaintext credentials never leave an unzeroized `String` copy in memory.
pub fn build_cdp_insert_text_payload(
    msg_id: u64,
    text_utf8: &[u8],
) -> Result<ZeroizingUtf8, String> {
    let text = std::str::from_utf8(text_utf8)
        .map_err(|_| "자동완성 텍스트가 올바른 UTF-8 형식이 아닙니다.".to_owned())?;
    if text.is_empty()
        || text
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("자동완성 텍스트에 허용되지 않은 제어 문자나 서식 문자가 있습니다.".into());
    }

    let header = format!(r#"{{"id":{msg_id},"method":"Input.insertText","params":{{"text":""#);
    let footer = r#""}}"#;
    let mut payload = ZeroizingUtf8::with_capacity(header.len() + text.len() * 2 + footer.len());
    payload.push_slice(header.as_bytes());
    for byte in text.as_bytes() {
        match *byte {
            b'"' => payload.push_slice(br#"\""#),
            b'\\' => payload.push_slice(br#"\\"#),
            b => payload.push_byte(b),
        }
    }
    payload.push_slice(footer.as_bytes());
    Ok(payload)
}

fn sanitize_dialog_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_control() || is_bidi_or_format_char(ch) {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            out.push(ch);
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().to_owned()
}

fn card_field_label_ko(field_type: AutofillFieldKind) -> &'static str {
    match field_type {
        AutofillFieldKind::CardNumber => "카드 번호",
        AutofillFieldKind::CardHolder => "카드 소유자 이름",
        AutofillFieldKind::CardExpiryMonth => "유효기간 (월)",
        AutofillFieldKind::CardExpiryYear => "유효기간 (연도)",
        AutofillFieldKind::CardExpiryMmYy => "유효기간 (MM/YY)",
        _ => "카드 정보",
    }
}

/// Formats sanitized title and body for the native card autofill confirmation modal.
/// Guarantees zero plaintext PAN in the prompt text (displays ONLY `****-last4`).
pub fn format_card_confirm_dialog_text(ctx: &CardConfirmContext) -> Result<(String, String), String> {
    if !ctx.field_type.is_card() {
        return Err("카드 자동완성 필드 형식이 아닙니다.".into());
    }
    let origin = sanitize_dialog_text(&ctx.merchant_origin, 160);
    if !origin.starts_with("https://") {
        return Err("카드 자동완성 가맹점 오리진은 HTTPS여야 합니다.".into());
    }
    let psp_line = match ctx.payment_iframe_origin.as_deref() {
        Some(raw) => {
            let clean = sanitize_dialog_text(raw, 160);
            if !clean.starts_with("https://") {
                return Err("카드 자동완성 결제 입력 프레임(PG) 오리진은 HTTPS여야 합니다.".into());
            }
            format!("\n결제 입력 프레임(PG): {clean}")
        }
        None => String::new(),
    };
    let raw_label = sanitize_dialog_text(&ctx.card_label, 64);
    let label = if raw_label.bytes().filter(u8::is_ascii_digit).count() >= 13 {
        "등록 카드".to_owned()
    } else {
        raw_label
    };
    let last4_ok = ctx.last4.len() == 4 && ctx.last4.bytes().all(|b| b.is_ascii_digit());
    if !last4_ok {
        return Err("카드 끝 4자리(last4) 정보가 올바르지 않습니다.".into());
    }
    let card_display = if label.is_empty() {
        format!("****-{}", ctx.last4)
    } else {
        format!("{label} (****-{})", ctx.last4)
    };
    let field_desc = card_field_label_ko(ctx.field_type);
    let caption = "나루 결제 카드 자동완성 확인".to_owned();
    let body = format!(
        "가맹점: {origin}{psp_line}\n카드: {card_display}\n자동완성 항목: {field_desc}\n\n이 페이지의 입력란에 위 카드 정보를 입력할까요?\n(취소하려면 '아니오'를 누르세요. 기본 선택: 아니오)"
    );
    Ok((caption, body))
}

/// Native Win32 confirmation dialog (`MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND`)
/// executed immediately BEFORE decrypting `vault.card_secret.enc`. Never displays plaintext PAN.
#[cfg(windows)]
pub fn confirm_card_autofill_native(ctx: &CardConfirmContext) -> Result<bool, String> {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindow(hwnd: *mut c_void) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn MessageBoxW(
            owner: *mut c_void,
            text: *const u16,
            caption: *const u16,
            flags: u32,
        ) -> i32;
    }

    const MB_YESNO: u32 = 0x0000_0004;
    const MB_ICONWARNING: u32 = 0x0000_0030;
    const MB_DEFBUTTON2: u32 = 0x0000_0100;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;
    const MB_TOPMOST: u32 = 0x0004_0000;
    const IDYES: i32 = 6;

    if ctx.owner_hwnd == 0 {
        return Err("카드 자동완성 확인 창 핸들을 확인할 수 없습니다.".into());
    }
    let owner_ptr = ctx.owner_hwnd as *mut c_void;
    let mut pid: u32 = 0;
    let valid_owner = unsafe { IsWindow(owner_ptr) != 0 }
        && unsafe { GetWindowThreadProcessId(owner_ptr, &mut pid) != 0 }
        && pid == std::process::id();
    if !valid_owner {
        return Err("카드 자동완성 확인 창의 소유자 윈도우가 유효하지 않습니다.".into());
    }

    let (caption, message) = format_card_confirm_dialog_text(ctx)?;
    let text_u16: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    let caption_u16: Vec<u16> = caption.encode_utf16().chain(Some(0)).collect();
    let clicked = unsafe {
        MessageBoxW(
            owner_ptr,
            text_u16.as_ptr(),
            caption_u16.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    if clicked == 0 {
        return Err("네이티브 카드 자동완성 확인 창을 표시하지 못했습니다.".into());
    }
    Ok(clicked == IDYES)
}

#[cfg(not(windows))]
pub fn confirm_card_autofill_native(_ctx: &CardConfirmContext) -> Result<bool, String> {
    Err("이 플랫폼에서는 네이티브 카드 자동완성 확인 창을 지원하지 않습니다.".into())
}

/// Testable abstraction over CEF UI-thread snapshots, CDP commands, origin bindings, and Vault checkout.
pub trait AutofillInjectDriver {
    fn owner_hwnd(&self) -> isize {
        0
    }
    fn lookup_origin_binding(
        &self,
        entry_name: &str,
    ) -> Result<Option<EntryOriginBinding>, String>;
    fn lookup_card_policy(
        &self,
        _card_id: &str,
    ) -> Result<Option<CardAutofillPolicy>, String> {
        Ok(None)
    }
    fn current_unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(u64::MAX, |d| d.as_secs())
    }
    fn confirm_card_autofill(&self, ctx: &CardConfirmContext) -> Result<bool, String> {
        confirm_card_autofill_native(ctx)
    }
    fn snapshot_focused_frame(&self, field_type: AutofillFieldKind) -> Option<HostCefFrameSnapshot>;
    fn cdp_get_frame_tree(&self) -> Option<Value>;
    fn cdp_eval_focused_element(&self, expression: &str) -> Option<Value>;
    fn cdp_eval_focused_element_in_frame(
        &self,
        _frame_id: &str,
        expression: &str,
    ) -> Option<Value> {
        self.cdp_eval_focused_element(expression)
    }
    fn focus_target_before_insert(&self) -> Result<(), String> {
        Ok(())
    }
    fn cdp_insert_text(&self, text_utf8: &[u8]) -> Result<(), String>;
    fn checkout_secret(
        &self,
        entry_name: &str,
        field_type: AutofillFieldKind,
    ) -> Result<Secret, String>;
    fn is_vault_locked(&self) -> Result<bool, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CanonicalOrigin {
    scheme: String,
    host: String,
    port: u16,
}

impl CanonicalOrigin {
    fn to_origin_string(&self) -> String {
        let default_port = match self.scheme.as_str() {
            "https" => 443,
            "http" => 80,
            _ => 0,
        };
        if self.port == default_port {
            format!("{}://{}", self.scheme, self.host)
        } else {
            format!("{}://{}:{}", self.scheme, self.host, self.port)
        }
    }
}

fn parse_canonical_origin_for_field(
    raw: &str,
    field_type: AutofillFieldKind,
) -> Option<CanonicalOrigin> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_FILL_ORIGIN_BYTES
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port() == Some(0) {
        return None;
    }
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    let strict_https_only = field_type.is_card();
    let allowed = match scheme.as_str() {
        "https" => !host.is_empty(),
        "http" if !strict_https_only => host == "localhost" || host == "127.0.0.1",
        _ => false,
    };
    if !allowed {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    Some(CanonicalOrigin { scheme, host, port })
}

fn normalize_href_for_toctou(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parsed = Url::parse(trimmed).ok()?;
    parsed.set_fragment(None);
    Some(parsed.into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedProbe {
    href_normalized: String,
    origin_canonical: CanonicalOrigin,
    tag_name: String,
    element_id: String,
    element_name: String,
    input_type: String,
    dom_path: String,
    rect_key: (i64, i64, i64, i64),
}

fn unwrap_cdp_probe_value(raw: &Value) -> &Value {
    raw.get("result")
        .and_then(|res| res.get("value"))
        .unwrap_or(raw)
}

enum ProbeEvalError {
    NoFocus,
    OpaqueOrigin,
    OriginMismatch,
    NotEditable,
    FieldKindMismatch,
}

fn parse_and_validate_probe(
    raw: &Value,
    expected_origin: &CanonicalOrigin,
    field_type: AutofillFieldKind,
) -> Result<ParsedProbe, ProbeEvalError> {
    let obj = unwrap_cdp_probe_value(raw);
    let ok = obj.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let in_shadow_dom = obj
        .get("inShadowDom")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_iframe_ancestors = obj
        .get("hasIframeAncestors")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if !ok {
        if in_shadow_dom || has_iframe_ancestors {
            return Err(ProbeEvalError::NotEditable);
        }
        let reason = obj.get("reason").and_then(Value::as_str).unwrap_or("");
        return Err(match reason {
            "no_focus" => ProbeEvalError::NoFocus,
            _ => ProbeEvalError::NotEditable,
        });
    }

    let has_focus = obj
        .get("hasFocus")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !has_focus {
        return Err(ProbeEvalError::NoFocus);
    }

    let is_opaque = obj
        .get("isOpaqueOrigin")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if is_opaque {
        return Err(ProbeEvalError::OpaqueOrigin);
    }

    let origin_raw = obj.get("origin").and_then(Value::as_str).unwrap_or("");
    let origin_canonical = parse_canonical_origin_for_field(origin_raw, field_type)
        .ok_or(ProbeEvalError::OriginMismatch)?;
    if &origin_canonical != expected_origin {
        return Err(ProbeEvalError::OriginMismatch);
    }

    let href_raw = obj.get("href").and_then(Value::as_str).unwrap_or("");
    let href_normalized =
        normalize_href_for_toctou(href_raw).ok_or(ProbeEvalError::OriginMismatch)?;

    let tag_name = obj
        .get("tagName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    let element_id = obj
        .get("elementId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let element_name = obj
        .get("elementName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let input_type = obj
        .get("inputType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let disabled = obj.get("disabled").and_then(Value::as_bool).unwrap_or(true);
    let read_only = obj.get("readOnly").and_then(Value::as_bool).unwrap_or(true);
    let is_content_editable = obj
        .get("isContentEditable")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let in_shadow_dom = obj
        .get("inShadowDom")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let has_iframe_ancestors = obj
        .get("hasIframeAncestors")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let form_target_external = obj
        .get("formTargetExternal")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let visible = obj.get("visible").and_then(Value::as_bool).unwrap_or(false);

    if tag_name != "INPUT"
        || disabled
        || read_only
        || is_content_editable
        || in_shadow_dom
        || has_iframe_ancestors
        || form_target_external
        || !visible
    {
        return Err(ProbeEvalError::NotEditable);
    }

    let kind_ok = match field_type {
        AutofillFieldKind::Password => input_type == "password",
        AutofillFieldKind::TotpCode => {
            matches!(input_type.as_str(), "text" | "tel" | "number" | "password")
        }
        AutofillFieldKind::Username => {
            matches!(input_type.as_str(), "text" | "email" | "tel" | "search")
        }
        AutofillFieldKind::IdentityFullName | AutofillFieldKind::IdentityAddress => {
            input_type == "text"
        }
        AutofillFieldKind::IdentityEmail => matches!(input_type.as_str(), "email" | "text"),
        AutofillFieldKind::IdentityPhone => matches!(input_type.as_str(), "tel" | "text"),
        AutofillFieldKind::IdentityPostalCode => {
            matches!(input_type.as_str(), "text" | "tel" | "number")
        }
        AutofillFieldKind::CardNumber => {
            matches!(input_type.as_str(), "text" | "tel" | "number" | "password")
        }
        AutofillFieldKind::CardHolder => input_type == "text",
        AutofillFieldKind::CardExpiryMonth
        | AutofillFieldKind::CardExpiryYear
        | AutofillFieldKind::CardExpiryMmYy => {
            matches!(input_type.as_str(), "text" | "tel" | "number" | "month")
        }
        AutofillFieldKind::Other => false,
    };
    if !kind_ok {
        return Err(ProbeEvalError::FieldKindMismatch);
    }

    let dom_path = obj
        .get("domPath")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let rect_key = (
        obj.get("rectLeft").and_then(Value::as_i64).unwrap_or(0),
        obj.get("rectTop").and_then(Value::as_i64).unwrap_or(0),
        obj.get("rectWidth").and_then(Value::as_i64).unwrap_or(0),
        obj.get("rectHeight").and_then(Value::as_i64).unwrap_or(0),
    );

    Ok(ParsedProbe {
        href_normalized,
        origin_canonical,
        tag_name,
        element_id,
        element_name,
        input_type,
        dom_path,
        rect_key,
    })
}

fn secret_utf16le_to_zeroizing_utf8(secret: &Secret) -> Result<ZeroizingUtf8, String> {
    let raw = secret.as_bytes();
    if raw.is_empty() || !raw.len().is_multiple_of(2) {
        return Err("Vault 비밀값 형식이 올바르지 않습니다.".into());
    }
    let units = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]));
    let mut out = ZeroizingUtf8::with_capacity(raw.len() / 2 * 3);
    for decoded in char::decode_utf16(units) {
        let ch = decoded.map_err(|_| "Vault 비밀값에 손상된 문자가 포함되어 있습니다.".to_owned())?;
        if ch.is_control() || is_bidi_or_format_char(ch) {
            return Err("Vault 비밀값에 자동완성할 수 없는 제어 문자가 있습니다.".into());
        }
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        out.push_slice(encoded.as_bytes());
        for b in &mut buf {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
    if out.is_empty() {
        return Err("Vault 비밀값이 비어 있습니다.".into());
    }
    Ok(out)
}

fn sanitize_username_for_fill(label: &str) -> Option<ZeroizingUtf8> {
    if label
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return None;
    }
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_USERNAME_LABEL_CHARS {
        return None;
    }
    Some(ZeroizingUtf8::from_bytes(trimmed.as_bytes().to_vec()))
}

/// Parses a `/v1/vault` JSON body for `action == "fill_focused_field"` without `serde` derive.
/// Returns `Ok(None)` when the body is a different Vault action.
pub fn parse_fill_focused_field_request(
    body: &[u8],
) -> Result<Option<FillFocusedFieldRequest>, String> {
    if body.len() > MAX_FILL_REQUEST_BYTES {
        return Err("자동완성 요청 크기가 허용 한도를 넘었습니다.".into());
    }
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|_| "자동완성 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
    let Some(obj) = parsed.as_object() else {
        return Ok(None);
    };
    if obj.get("action").and_then(Value::as_str) != Some("fill_focused_field") {
        return Ok(None);
    }

    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "action" | "entry_name" | "saved_origin" | "field_type" | "tab_id"
        ) {
            return Err("자동완성 요청에 알 수 없는 필드가 포함되어 있습니다.".into());
        }
    }

    let entry_name_raw = obj
        .get("entry_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "자동완성 항목 이름이 필요합니다.".to_owned())?;
    if entry_name_raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("자동완성 항목 이름에 허용되지 않은 문자가 있습니다.".into());
    }
    let entry_name = entry_name_raw.trim().to_owned();
    if entry_name.is_empty() || entry_name.chars().count() > MAX_FILL_ENTRY_NAME_CHARS {
        return Err("자동완성 항목 이름은 1~80자로 적어 주세요.".into());
    }

    let saved_origin_raw = obj
        .get("saved_origin")
        .and_then(Value::as_str)
        .ok_or_else(|| "자동완성 오리진이 필요합니다.".to_owned())?;
    if saved_origin_raw.len() > MAX_FILL_ORIGIN_BYTES
        || saved_origin_raw
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("자동완성 오리진 형식이 올바르지 않습니다.".into());
    }
    let saved_origin = saved_origin_raw.trim().to_owned();
    if saved_origin.is_empty() {
        return Err("자동완성 오리진이 비어 있습니다.".into());
    }

    let field_type_str = obj
        .get("field_type")
        .and_then(Value::as_str)
        .ok_or_else(|| "자동완성 입력란 종류가 필요합니다.".to_owned())?;
    let field_type = match field_type_str {
        "username" => AutofillFieldKind::Username,
        "password" => AutofillFieldKind::Password,
        "totp_code" | "totp" => AutofillFieldKind::TotpCode,
        "identity_full_name" => AutofillFieldKind::IdentityFullName,
        "identity_email" => AutofillFieldKind::IdentityEmail,
        "identity_phone" => AutofillFieldKind::IdentityPhone,
        "identity_address" => AutofillFieldKind::IdentityAddress,
        "identity_postal_code" => AutofillFieldKind::IdentityPostalCode,
        "card_number" => AutofillFieldKind::CardNumber,
        "card_holder" => AutofillFieldKind::CardHolder,
        "card_expiry_month" => AutofillFieldKind::CardExpiryMonth,
        "card_expiry_year" => AutofillFieldKind::CardExpiryYear,
        "card_expiry_mm_yy" => AutofillFieldKind::CardExpiryMmYy,
        "other" => AutofillFieldKind::Other,
        _ => return Err("지원하지 않는 자동완성 입력란 종류입니다.".into()),
    };

    let tab_id = match obj.get("tab_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| "tab_id는 양의 정수여야 합니다.".to_owned())?;
            let id = i32::try_from(n)
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| "tab_id는 양의 정수여야 합니다.".to_owned())?;
            Some(id)
        }
    };

    Ok(Some(FillFocusedFieldRequest {
        entry_name,
        saved_origin,
        field_type,
        tab_id,
    }))
}

fn validate_card_payload_bytes(field_type: AutofillFieldKind, bytes: &[u8]) -> bool {
    match field_type {
        AutofillFieldKind::CardNumber => {
            (13..=19).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_digit)
        }
        AutofillFieldKind::CardHolder => !bytes.is_empty(),
        AutofillFieldKind::CardExpiryMonth => {
            bytes.len() == 2
                && bytes.iter().all(u8::is_ascii_digit)
                && std::str::from_utf8(bytes)
                    .ok()
                    .and_then(|s| s.parse::<u8>().ok())
                    .is_some_and(|m| (1..=12).contains(&m))
        }
        AutofillFieldKind::CardExpiryYear => {
            bytes.len() == 4 && bytes.iter().all(u8::is_ascii_digit)
        }
        AutofillFieldKind::CardExpiryMmYy => {
            bytes.len() == 5
                && bytes[2] == b'/'
                && bytes[0].is_ascii_digit()
                && bytes[1].is_ascii_digit()
                && bytes[3].is_ascii_digit()
                && bytes[4].is_ascii_digit()
                && std::str::from_utf8(&bytes[0..2])
                    .ok()
                    .and_then(|s| s.parse::<u8>().ok())
                    .is_some_and(|m| (1..=12).contains(&m))
        }
        _ => true,
    }
}

/// Verifies origin binding / card policy, Vault lock state, main-frame-only CEF + CDP frame
/// identity, focused input element properties, runs native confirmation for `Card*` BEFORE any
/// secret checkout, checks out the single field (never for `Username`), re-verifies
/// `snap2 + tree2 + probe2` right before `Input.insertText` to close TOCTOU, and injects text.
pub fn verify_and_fill_focused_field<D: AutofillInjectDriver>(
    req: &FillFocusedFieldRequest,
    driver: &D,
) -> Result<FillFocusedFieldOutcome, String> {
    // 1. Fail-closed field kind & request origin validation.
    if matches!(req.field_type, AutofillFieldKind::Other) {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch),
            false,
        ));
    }
    let Some(expected_origin) =
        parse_canonical_origin_for_field(&req.saved_origin, req.field_type)
    else {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyInsecureScheme,
            FillRejectReason::OriginGuard(AutofillDecision::DenyInsecureScheme),
            false,
        ));
    };

    // 2. Verify OriginBinding (Username/Password/Totp) or CardPolicy (Card*) BEFORE any checkout.
    let mut username_payload: Option<ZeroizingUtf8> = None;
    let mut card_confirm_ctx: Option<CardConfirmContext> = None;

    if req.field_type.is_card() {
        let Some(policy) = driver.lookup_card_policy(&req.entry_name)? else {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::CardPolicyUnavailable,
                false,
            ));
        };
        if policy.card_id != req.entry_name || !policy.enabled {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::CardPolicyUnavailable,
                false,
            ));
        }
        let Ok(now_i64) = i64::try_from(driver.current_unix_secs()) else {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::CardPolicyUnavailable,
                false,
            ));
        };
        let (now_year, now_month) = unix_secs_to_year_month(now_i64);
        if (i32::from(policy.exp_year), policy.exp_month) < (now_year, now_month) {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::CardPolicyUnavailable,
                false,
            ));
        }
        let merchant_allowed = policy.allowed_merchants.iter().any(|m| {
            parse_canonical_origin_for_field(m, req.field_type).as_ref() == Some(&expected_origin)
        });
        if !merchant_allowed {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch),
                false,
            ));
        }
        card_confirm_ctx = Some(CardConfirmContext {
            owner_hwnd: driver.owner_hwnd(),
            merchant_origin: expected_origin.to_origin_string(),
            payment_iframe_origin: None,
            card_id: policy.card_id,
            card_label: policy.label,
            last4: policy.last4,
            field_type: req.field_type,
        });
    } else if !req.field_type.is_identity() {
        let Some(binding) = driver.lookup_origin_binding(&req.entry_name)? else {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::OriginBindingMismatch,
                false,
            ));
        };
        let Some(bound_origin) =
            parse_canonical_origin_for_field(&binding.origin, req.field_type)
        else {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::OriginBindingMismatch,
                false,
            ));
        };
        if bound_origin != expected_origin {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::OriginBindingMismatch,
                false,
            ));
        }

        // Username autofill uses ONLY OriginBinding.username_label (NEVER vault.dpapi fallback).
        if matches!(req.field_type, AutofillFieldKind::Username) {
            match binding
                .username_label
                .as_deref()
                .and_then(sanitize_username_for_fill)
            {
                Some(buf) => username_payload = Some(buf),
                None => {
                    return Ok(FillFocusedFieldOutcome::reject(
                        AutofillDecision::DenyOriginMismatch,
                        FillRejectReason::UsernameLabelUnavailable,
                        false,
                    ));
                }
            }
        }
    }

    // 3. Pre-flight Vault lock check.
    if driver.is_vault_locked()? {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::VaultLocked,
            true,
        ));
    }

    // 4. Snapshot #1 + FrameTree #1 + trusted ancestor chain (cards allow main-frame or 2-level trusted PSP iframe).
    let Some(snap1) = driver.snapshot_focused_frame(req.field_type) else {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::NoFocusedTarget,
            false,
        ));
    };
    let tree1 = driver.cdp_get_frame_tree();
    let psp_origin1 = if req.field_type.is_card() {
        match verify_host_and_cdp_card_autofill_with_trusted_psp(
            &req.saved_origin,
            &snap1,
            tree1.as_ref(),
            DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
        ) {
            Ok(psp_opt) => psp_opt,
            Err(decision1) => {
                return Ok(FillFocusedFieldOutcome::reject(
                    decision1,
                    FillRejectReason::OriginGuard(decision1),
                    false,
                ));
            }
        }
    } else {
        let decision1 = verify_host_and_cdp_autofill(&req.saved_origin, &snap1, tree1.as_ref());
        if decision1 != AutofillDecision::Allow {
            return Ok(FillFocusedFieldOutcome::reject(
                decision1,
                FillRejectReason::OriginGuard(decision1),
                false,
            ));
        }
        None
    };
    let is_main_only1 = snap1.target_is_main && snap1.frame_ids_top_to_target.len() == 1;
    let is_trusted_psp_child1 =
        psp_origin1.is_some() && !snap1.target_is_main && snap1.frame_ids_top_to_target.len() == 2;
    if req.field_type.is_card() && !is_main_only1 && !is_trusted_psp_child1 {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyCrossOriginAncestor,
            FillRejectReason::NonMainFrameUnsupported,
            false,
        ));
    }
    if let (Some(ref mut ctx), Some(ref psp)) = (&mut card_confirm_ctx, &psp_origin1) {
        ctx.payment_iframe_origin = Some(psp.clone());
    }
    let probe_expected_origin = match psp_origin1.as_deref() {
        Some(psp) => {
            let Some(parsed) = parse_canonical_origin_for_field(psp, req.field_type) else {
                return Ok(FillFocusedFieldOutcome::reject(
                    AutofillDecision::DenyOriginMismatch,
                    FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch),
                    false,
                ));
            };
            parsed
        }
        None => expected_origin.clone(),
    };
    let Some(cdp_frame_id1) = resolve_target_cdp_frame_id(&snap1, tree1.as_ref()) else {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyCrossOriginAncestor,
            FillRejectReason::NonMainFrameUnsupported,
            false,
        ));
    };

    // 5. Focused element probe #1 (read-only isolated-world target-frame DOM check).
    let Some(probe1_val) =
        driver.cdp_eval_focused_element_in_frame(&cdp_frame_id1, FOCUSED_ELEMENT_PROBE_JS)
    else {
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::CdpUnavailable,
            false,
        ));
    };
    let probe1 = match parse_and_validate_probe(&probe1_val, &probe_expected_origin, req.field_type) {
        Ok(p) => p,
        Err(ProbeEvalError::NoFocus) => {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::Allow,
                FillRejectReason::NoFocusedTarget,
                false,
            ));
        }
        Err(ProbeEvalError::OpaqueOrigin) => {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOpaqueSandbox,
                FillRejectReason::OriginGuard(AutofillDecision::DenyOpaqueSandbox),
                false,
            ));
        }
        Err(ProbeEvalError::OriginMismatch) => {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch),
                false,
            ));
        }
        Err(ProbeEvalError::NotEditable) => {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::Allow,
                FillRejectReason::ElementNotEditable,
                false,
            ));
        }
        Err(ProbeEvalError::FieldKindMismatch) => {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::Allow,
                FillRejectReason::FieldKindMismatch,
                false,
            ));
        }
    };

    // 5.5. Card* fields require explicit native confirmation BEFORE decrypting `vault.card_secret.enc`.
    if let Some(ref confirm_ctx) = card_confirm_ctx {
        if !driver.confirm_card_autofill(confirm_ctx)? {
            return Ok(FillFocusedFieldOutcome::reject(
                AutofillDecision::Allow,
                FillRejectReason::UserConfirmationDenied,
                false,
            ));
        }
    }

    // 6. Prepare zeroizing UTF-8 payload (Username -> metadata only; Secret/Identity/Card -> Vault checkout).
    let payload: ZeroizingUtf8 = match username_payload {
        Some(user_buf) => user_buf,
        None => {
            if driver.is_vault_locked()? {
                return Ok(FillFocusedFieldOutcome::reject(
                    AutofillDecision::DenyOriginMismatch,
                    FillRejectReason::VaultLocked,
                    true,
                ));
            }
            let secret = match driver.checkout_secret(&req.entry_name, req.field_type) {
                Ok(s) => s,
                Err(_) => {
                    let locked_now = driver.is_vault_locked().unwrap_or(false);
                    let reason = if locked_now {
                        FillRejectReason::VaultLocked
                    } else {
                        FillRejectReason::SecretUnavailable
                    };
                    return Ok(FillFocusedFieldOutcome::reject(
                        AutofillDecision::DenyOriginMismatch,
                        reason,
                        locked_now,
                    ));
                }
            };
            let converted = secret_utf16le_to_zeroizing_utf8(&secret);
            drop(secret);
            match converted {
                Ok(utf8_buf) => {
                    if matches!(req.field_type, AutofillFieldKind::TotpCode)
                        && !is_valid_totp_code_bytes(utf8_buf.as_bytes())
                    {
                        drop(utf8_buf);
                        return Ok(FillFocusedFieldOutcome::reject(
                            AutofillDecision::DenyOriginMismatch,
                            FillRejectReason::SecretUnavailable,
                            false,
                        ));
                    }
                    if req.field_type.is_card()
                        && !validate_card_payload_bytes(req.field_type, utf8_buf.as_bytes())
                    {
                        drop(utf8_buf);
                        return Ok(FillFocusedFieldOutcome::reject(
                            AutofillDecision::DenyOriginMismatch,
                            FillRejectReason::SecretUnavailable,
                            false,
                        ));
                    }
                    utf8_buf
                }
                Err(_) => {
                    return Ok(FillFocusedFieldOutcome::reject(
                        AutofillDecision::DenyOriginMismatch,
                        FillRejectReason::SecretUnavailable,
                        false,
                    ));
                }
            }
        }
    };

    // 7. Re-focus the verified target web tab (e.g. after clicking in vault.html or confirmation modal),
    //    then re-verify snap2 + tree2 + isolated-world probe2 right before `Input.insertText`.
    if driver.focus_target_before_insert().is_err() {
        drop(payload);
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::NoFocusedTarget,
            false,
        ));
    }

    let Some(snap2) = driver.snapshot_focused_frame(req.field_type) else {
        drop(payload);
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::ToctouFrameChanged,
            false,
        ));
    };
    let tree2 = driver.cdp_get_frame_tree();
    let cdp_frame_id2 = resolve_target_cdp_frame_id(&snap2, tree2.as_ref()).unwrap_or_default();
    let (decision2_ok, card_target_ok2) = if req.field_type.is_card() {
        match verify_host_and_cdp_card_autofill_with_trusted_psp(
            &req.saved_origin,
            &snap2,
            tree2.as_ref(),
            DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
        ) {
            Ok(psp_opt2) => {
                let is_main_only2 = snap2.target_is_main && snap2.frame_ids_top_to_target.len() == 1;
                let is_trusted_psp_child2 = psp_opt2.is_some()
                    && !snap2.target_is_main
                    && snap2.frame_ids_top_to_target.len() == 2;
                (
                    psp_opt2 == psp_origin1,
                    is_main_only2 || is_trusted_psp_child2,
                )
            }
            Err(_) => (false, false),
        }
    } else {
        (
            verify_host_and_cdp_autofill(&req.saved_origin, &snap2, tree2.as_ref())
                == AutofillDecision::Allow,
            true,
        )
    };
    if !decision2_ok
        || !card_target_ok2
        || snap2.target_is_main != snap1.target_is_main
        || snap2.frame_ids_top_to_target != snap1.frame_ids_top_to_target
        || cdp_frame_id2 != cdp_frame_id1
        || normalize_href_for_toctou(&snap2.target_url)
            != normalize_href_for_toctou(&snap1.target_url)
    {
        drop(payload);
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyCrossOriginAncestor,
            FillRejectReason::ToctouFrameChanged,
            false,
        ));
    }

    let Some(probe2_val) =
        driver.cdp_eval_focused_element_in_frame(&cdp_frame_id2, FOCUSED_ELEMENT_PROBE_JS)
    else {
        drop(payload);
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::ToctouFrameChanged,
            false,
        ));
    };
    let Ok(probe2) = parse_and_validate_probe(&probe2_val, &probe_expected_origin, req.field_type) else {
        drop(payload);
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::ToctouFrameChanged,
            false,
        ));
    };
    if probe2.origin_canonical != probe1.origin_canonical
        || probe2.href_normalized != probe1.href_normalized
        || probe2.tag_name != probe1.tag_name
        || probe2.element_id != probe1.element_id
        || probe2.element_name != probe1.element_name
        || probe2.input_type != probe1.input_type
        || probe2.dom_path != probe1.dom_path
        || probe2.rect_key != probe1.rect_key
    {
        drop(payload);
        return Ok(FillFocusedFieldOutcome::reject(
            AutofillDecision::DenyOriginMismatch,
            FillRejectReason::ToctouFrameChanged,
            false,
        ));
    }

    // 8. Inject ONLY via CDP `Input.insertText` (never Enter / dispatchKeyEvent / form.submit).
    let insert_result = driver.cdp_insert_text(payload.as_bytes());
    drop(payload);
    insert_result?;

    Ok(FillFocusedFieldOutcome {
        filled: true,
        decision: AutofillDecision::Allow,
        reject_reason: None,
        vault_locked: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use naru_browser::shell_core::vault::autofill_guard::FrameOriginChain;
    use std::cell::{Cell, RefCell};

    struct MockDriver {
        binding: Option<EntryOriginBinding>,
        card_policy: Option<CardAutofillPolicy>,
        card_confirmed: bool,
        card_confirm_calls: Cell<usize>,
        now_unix: u64,
        snapshots: RefCell<Vec<Option<HostCefFrameSnapshot>>>,
        trees: RefCell<Vec<Option<Value>>>,
        probes: RefCell<Vec<Option<Value>>>,
        locked_sequence: RefCell<Vec<bool>>,
        secret_value: Option<String>,
        checkout_calls: Cell<usize>,
        inserted_texts: RefCell<Vec<String>>,
    }

    impl MockDriver {
        fn main_snap(id: &str, url: &str, field_type: AutofillFieldKind) -> HostCefFrameSnapshot {
            HostCefFrameSnapshot {
                chain_result: Ok(FrameOriginChain {
                    ancestors_top_to_target: vec![url.to_owned()],
                    target_is_main: true,
                    target_sandboxed_opaque: false,
                    field_type,
                }),
                frame_ids_top_to_target: vec![id.to_owned()],
                target_url: url.to_owned(),
                target_is_main: true,
                field_type,
            }
        }

        fn main_tree(id: &str, url: &str, sec_origin: &str) -> Value {
            json!({
                "frameTree": {
                    "frame": {
                        "id": id,
                        "url": url,
                        "securityOrigin": sec_origin
                    },
                    "childFrames": []
                }
            })
        }

        fn valid_probe(origin: &str, href: &str, input_type: &str, elem_id: &str) -> Value {
            json!({
                "ok": true,
                "href": href,
                "origin": origin,
                "isOpaqueOrigin": false,
                "tagName": "INPUT",
                "elementId": elem_id,
                "elementName": elem_id,
                "inputType": input_type,
                "autocomplete": "",
                "disabled": false,
                "readOnly": false,
                "isContentEditable": false,
                "inShadowDom": false,
                "hasIframeAncestors": false,
                "formTargetExternal": false,
                "visible": true,
                "hasFocus": true
            })
        }

        fn happy(
            origin: &str,
            href: &str,
            input_type: &str,
            field_type: AutofillFieldKind,
            username_label: Option<&str>,
            secret: &str,
        ) -> Self {
            Self {
                binding: Some(EntryOriginBinding {
                    origin: origin.to_owned(),
                    username_label: username_label.map(str::to_owned),
                }),
                card_policy: None,
                card_confirmed: false,
                card_confirm_calls: Cell::new(0),
                now_unix: 1_795_478_400,
                snapshots: RefCell::new(vec![
                    Some(Self::main_snap("F-MAIN", href, field_type)),
                    Some(Self::main_snap("F-MAIN", href, field_type)),
                ]),
                trees: RefCell::new(vec![
                    Some(Self::main_tree("F-MAIN", href, origin)),
                    Some(Self::main_tree("F-MAIN", href, origin)),
                ]),
                probes: RefCell::new(vec![
                    Some(Self::valid_probe(origin, href, input_type, "login-field")),
                    Some(Self::valid_probe(origin, href, input_type, "login-field")),
                ]),
                locked_sequence: RefCell::new(vec![false, false]),
                secret_value: Some(secret.to_owned()),
                checkout_calls: Cell::new(0),
                inserted_texts: RefCell::new(Vec::new()),
            }
        }

        fn happy_card(
            origin: &str,
            href: &str,
            input_type: &str,
            field_type: AutofillFieldKind,
            secret: &str,
            confirmed: bool,
        ) -> Self {
            let mut d = Self::happy(origin, href, input_type, field_type, None, secret);
            d.card_policy = Some(CardAutofillPolicy {
                card_id: "card-1".into(),
                label: "Naru Personal Visa".into(),
                last4: "1111".into(),
                exp_month: 12,
                exp_year: 2029,
                allowed_merchants: vec![origin.to_owned()],
                enabled: true,
            });
            d.card_confirmed = confirmed;
            d
        }
    }

    impl AutofillInjectDriver for MockDriver {
        fn owner_hwnd(&self) -> isize {
            1
        }

        fn lookup_origin_binding(
            &self,
            _entry_name: &str,
        ) -> Result<Option<EntryOriginBinding>, String> {
            Ok(self.binding.clone())
        }

        fn lookup_card_policy(
            &self,
            _card_id: &str,
        ) -> Result<Option<CardAutofillPolicy>, String> {
            Ok(self.card_policy.clone())
        }

        fn current_unix_secs(&self) -> u64 {
            self.now_unix
        }

        fn confirm_card_autofill(&self, _ctx: &CardConfirmContext) -> Result<bool, String> {
            self.card_confirm_calls.set(self.card_confirm_calls.get() + 1);
            Ok(self.card_confirmed)
        }

        fn snapshot_focused_frame(
            &self,
            _field_type: AutofillFieldKind,
        ) -> Option<HostCefFrameSnapshot> {
            let mut q = self.snapshots.borrow_mut();
            if q.is_empty() {
                None
            } else {
                q.remove(0)
            }
        }

        fn cdp_get_frame_tree(&self) -> Option<Value> {
            let mut q = self.trees.borrow_mut();
            if q.is_empty() {
                None
            } else {
                q.remove(0)
            }
        }

        fn cdp_eval_focused_element(&self, _expression: &str) -> Option<Value> {
            let mut q = self.probes.borrow_mut();
            if q.is_empty() {
                None
            } else {
                q.remove(0)
            }
        }

        fn cdp_insert_text(&self, text_utf8: &[u8]) -> Result<(), String> {
            let s = std::str::from_utf8(text_utf8).unwrap().to_owned();
            self.inserted_texts.borrow_mut().push(s);
            Ok(())
        }

        fn checkout_secret(
            &self,
            _entry_name: &str,
            _field_type: AutofillFieldKind,
        ) -> Result<Secret, String> {
            self.checkout_calls.set(self.checkout_calls.get() + 1);
            match &self.secret_value {
                Some(s) => Ok(Secret::from_utf16le_str(s)),
                None => Err("locked".into()),
            }
        }

        fn is_vault_locked(&self) -> Result<bool, String> {
            let mut q = self.locked_sequence.borrow_mut();
            if q.is_empty() {
                Ok(false)
            } else {
                Ok(q.remove(0))
            }
        }
    }

    #[test]
    fn happy_paths_username_password_and_totp_enforce_secret_separation() {
        // 1. Username uses ONLY OriginBinding.username_label -> checkout_secret called 0 times!
        let user_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "email",
            AutofillFieldKind::Username,
            Some("alice@bank.example"),
            "NEVER-USE-THIS-PASSWORD",
        );
        let user_req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Username,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&user_req, &user_driver).unwrap();
        assert!(out.filled);
        assert_eq!(user_driver.checkout_calls.get(), 0);
        assert_eq!(
            user_driver.inserted_texts.borrow().as_slice(),
            &["alice@bank.example"]
        );

        // 2. Password checks out Secret and injects into type="password" ONLY
        let pw_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            Some("alice@bank.example"),
            "S3cur3!Pass#99",
        );
        let pw_req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Password,
            tab_id: Some(42),
        };
        let out = verify_and_fill_focused_field(&pw_req, &pw_driver).unwrap();
        assert!(out.filled);
        assert_eq!(pw_driver.checkout_calls.get(), 1);
        assert_eq!(
            pw_driver.inserted_texts.borrow().as_slice(),
            &["S3cur3!Pass#99"]
        );

        // 3. TOTP injects 6-digit code into type="tel"
        let totp_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/mfa",
            "tel",
            AutofillFieldKind::TotpCode,
            None,
            "482913",
        );
        let totp_req = FillFocusedFieldRequest {
            entry_name: "Bank (TOTP)".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::TotpCode,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&totp_req, &totp_driver).unwrap();
        assert!(out.filled);
        assert_eq!(totp_driver.checkout_calls.get(), 1);
        assert_eq!(totp_driver.inserted_texts.borrow().as_slice(), &["482913"]);
    }

    #[test]
    fn toctou_swap_before_insert_blocks_injection() {
        let driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        // Simulate focus changing to a different input element between probe1 and probe2
        driver.probes.borrow_mut()[1] = Some(MockDriver::valid_probe(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            "attacker-swapped-field",
        ));
        let req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Password,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &driver).unwrap();
        assert!(!out.filled);
        assert_eq!(out.reject_reason, Some(FillRejectReason::ToctouFrameChanged));
        assert!(driver.inserted_texts.borrow().is_empty());
    }

    #[test]
    fn rejects_subframe_opaque_sandbox_cross_origin_and_bad_input_kinds() {
        // 1. Trusted same-origin nested iframe -> ALLOWED for Password when host+CDP origins match & TOCTOU unchanged
        let subframe_snap1 = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://bank.example/".into(),
                    "https://bank.example/embed".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::Password,
            }),
            frame_ids_top_to_target: vec!["F-MAIN".into(), "F-SUB".into()],
            target_url: "https://bank.example/embed".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::Password,
        };
        let subframe_snap2 = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://bank.example/".into(),
                    "https://bank.example/embed".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::Password,
            }),
            frame_ids_top_to_target: vec!["F-MAIN".into(), "F-SUB".into()],
            target_url: "https://bank.example/embed".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::Password,
        };
        let subframe_tree = json!({
            "frameTree": {
                "frame": { "id": "F-MAIN", "url": "https://bank.example/", "securityOrigin": "https://bank.example" },
                "childFrames": [{
                    "frame": { "id": "F-SUB", "url": "https://bank.example/embed", "securityOrigin": "https://bank.example" },
                    "childFrames": []
                }]
            }
        });
        let sub_probe1 = MockDriver::valid_probe(
            "https://bank.example",
            "https://bank.example/embed",
            "password",
            "pw",
        );
        let sub_probe2 = MockDriver::valid_probe(
            "https://bank.example",
            "https://bank.example/embed",
            "password",
            "pw",
        );
        let sub_driver = MockDriver {
            binding: Some(EntryOriginBinding {
                origin: "https://bank.example".into(),
                username_label: None,
            }),
            snapshots: RefCell::new(vec![Some(subframe_snap1), Some(subframe_snap2)]),
            trees: RefCell::new(vec![Some(subframe_tree.clone()), Some(subframe_tree.clone())]),
            probes: RefCell::new(vec![Some(sub_probe1), Some(sub_probe2)]),
            locked_sequence: RefCell::new(vec![false, false]),
            secret_value: Some("Secret!123456".into()),
            checkout_calls: Cell::new(0),
            inserted_texts: RefCell::new(Vec::new()),
            card_policy: None,
            card_confirmed: false,
            card_confirm_calls: Cell::new(0),
            now_unix: 1_795_478_400,
        };
        let req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Password,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &sub_driver).unwrap();
        assert!(out.filled, "expected same-origin subframe password fill to succeed");
        assert_eq!(sub_driver.checkout_calls.get(), 1);
        assert_eq!(
            sub_driver.inserted_texts.borrow().as_slice(),
            &["Secret!123456"]
        );

        // 1b. Cross-origin ancestor iframe -> DENIED (DenyCrossOriginAncestor) with 0 checkouts
        let cross_snap = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://evil.example/".into(),
                    "https://bank.example/embed".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::Password,
            }),
            frame_ids_top_to_target: vec!["F-MAIN".into(), "F-SUB".into()],
            target_url: "https://bank.example/embed".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::Password,
        };
        let cross_driver = MockDriver {
            binding: Some(EntryOriginBinding {
                origin: "https://bank.example".into(),
                username_label: None,
            }),
            snapshots: RefCell::new(vec![Some(cross_snap)]),
            trees: RefCell::new(vec![Some(subframe_tree.clone())]),
            probes: RefCell::new(vec![]),
            locked_sequence: RefCell::new(vec![false]),
            secret_value: Some("Secret!123456".into()),
            checkout_calls: Cell::new(0),
            inserted_texts: RefCell::new(Vec::new()),
            card_policy: None,
            card_confirmed: false,
            card_confirm_calls: Cell::new(0),
            now_unix: 1_795_478_400,
        };
        let cross_out = verify_and_fill_focused_field(&req, &cross_driver).unwrap();
        assert!(!cross_out.filled);
        assert_eq!(cross_out.decision, AutofillDecision::DenyCrossOriginAncestor);
        assert_eq!(cross_driver.checkout_calls.get(), 0);

        // 1c. Payment Card* fields remain strictly DENIED inside even same-origin iframes
        let card_sub_snap = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://bank.example/".into(),
                    "https://bank.example/pay-embed".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::CardNumber,
            }),
            frame_ids_top_to_target: vec!["F-MAIN".into(), "F-SUB".into()],
            target_url: "https://bank.example/pay-embed".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::CardNumber,
        };
        let card_sub_driver = MockDriver {
            binding: None,
            card_policy: Some(CardAutofillPolicy {
                card_id: "card-1".into(),
                label: "Work Card".into(),
                last4: "1111".into(),
                exp_month: 12,
                exp_year: 2029,
                allowed_merchants: vec!["https://bank.example".into()],
                enabled: true,
            }),
            card_confirmed: true,
            card_confirm_calls: Cell::new(0),
            now_unix: 1_795_478_400,
            snapshots: RefCell::new(vec![Some(card_sub_snap)]),
            trees: RefCell::new(vec![Some(subframe_tree)]),
            probes: RefCell::new(vec![]),
            locked_sequence: RefCell::new(vec![false]),
            secret_value: Some("4111111111111111".into()),
            checkout_calls: Cell::new(0),
            inserted_texts: RefCell::new(Vec::new()),
        };
        let card_req = FillFocusedFieldRequest {
            entry_name: "card-1".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::CardNumber,
            tab_id: None,
        };
        let card_sub_out = verify_and_fill_focused_field(&card_req, &card_sub_driver).unwrap();
        assert!(!card_sub_out.filled);
        assert_eq!(card_sub_out.decision, AutofillDecision::DenyCrossOriginAncestor);
        assert_eq!(card_sub_driver.card_confirm_calls.get(), 0);
        assert_eq!(card_sub_driver.checkout_calls.get(), 0);

        // 2. Opaque sandbox securityOrigin == "://" -> OriginGuard(DenyOpaqueSandbox)
        let opaque_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        opaque_driver.trees.borrow_mut()[0] = Some(MockDriver::main_tree(
            "F-MAIN",
            "https://bank.example/signin",
            "://",
        ));
        let out = verify_and_fill_focused_field(&req, &opaque_driver).unwrap();
        assert!(!out.filled);
        assert_eq!(
            out.reject_reason,
            Some(FillRejectReason::OriginGuard(
                AutofillDecision::DenyOpaqueSandbox
            ))
        );
        assert_eq!(opaque_driver.checkout_calls.get(), 0);

        // 3. Password into type="text" -> FieldKindMismatch
        let mismatch_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "text",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        let out = verify_and_fill_focused_field(&req, &mismatch_driver).unwrap();
        assert!(!out.filled);
        assert_eq!(out.reject_reason, Some(FillRejectReason::FieldKindMismatch));
        assert_eq!(mismatch_driver.checkout_calls.get(), 0);

        // 4. External form action -> ElementNotEditable
        let ext_form_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        ext_form_driver.probes.borrow_mut()[0]
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("formTargetExternal".into(), Value::Bool(true));
        let out = verify_and_fill_focused_field(&req, &ext_form_driver).unwrap();
        assert!(!out.filled);
        assert_eq!(out.reject_reason, Some(FillRejectReason::ElementNotEditable));
        assert_eq!(ext_form_driver.checkout_calls.get(), 0);
    }

    #[test]
    fn vault_lock_between_preflight_and_checkout_refuses_injection() {
        let driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        // Preflight unlocked, then locks right before checkout!
        *driver.locked_sequence.borrow_mut() = vec![false, true];
        let req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Password,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &driver).unwrap();
        assert!(!out.filled);
        assert!(out.vault_locked);
        assert_eq!(out.reject_reason, Some(FillRejectReason::VaultLocked));
        assert_eq!(driver.checkout_calls.get(), 0);
        assert!(driver.inserted_texts.borrow().is_empty());
    }

    #[test]
    fn rejects_binding_mismatch_missing_username_and_cross_origin_ancestor() {
        // OriginBinding mismatch -> OriginBindingMismatch, 0 secret checkouts
        let mismatch_binding = MockDriver::happy(
            "https://other.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        let req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Password,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &mismatch_binding).unwrap();
        assert!(!out.filled);
        assert_eq!(
            out.reject_reason,
            Some(FillRejectReason::OriginBindingMismatch)
        );
        assert_eq!(mismatch_binding.checkout_calls.get(), 0);

        // Username with missing username_label NEVER decrypts password fallback
        let no_user_label = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "email",
            AutofillFieldKind::Username,
            None,
            "NEVER-FALLBACK-PASSWORD",
        );
        let user_req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Username,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&user_req, &no_user_label).unwrap();
        assert!(!out.filled);
        assert_eq!(
            out.reject_reason,
            Some(FillRejectReason::UsernameLabelUnavailable)
        );
        assert_eq!(no_user_label.checkout_calls.get(), 0);

        // Cross-origin ancestor -> OriginGuard(DenyCrossOriginAncestor)
        let cross_snap = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://evil.example/".into(),
                    "https://bank.example/signin".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::Password,
            }),
            frame_ids_top_to_target: vec!["F-EVIL".into(), "F-BANK".into()],
            target_url: "https://bank.example/signin".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::Password,
        };
        let cross_driver = MockDriver {
            binding: Some(EntryOriginBinding {
                origin: "https://bank.example".into(),
                username_label: None,
            }),
            snapshots: RefCell::new(vec![Some(cross_snap)]),
            trees: RefCell::new(vec![None]),
            probes: RefCell::new(vec![]),
            locked_sequence: RefCell::new(vec![false]),
            secret_value: Some("Secret!123456".into()),
            checkout_calls: Cell::new(0),
            inserted_texts: RefCell::new(Vec::new()),
            card_policy: None,
            card_confirmed: false,
            card_confirm_calls: Cell::new(0),
            now_unix: 1_795_478_400,
        };
        let out = verify_and_fill_focused_field(&req, &cross_driver).unwrap();
        assert!(!out.filled);
        assert_eq!(
            out.reject_reason,
            Some(FillRejectReason::OriginGuard(
                AutofillDecision::DenyCrossOriginAncestor
            ))
        );
        assert_eq!(cross_driver.checkout_calls.get(), 0);
    }

    #[test]
    fn parse_request_rejects_unknown_fields_and_bidi_and_builds_insert_text_payload() {
        let ok = br#"{"action":"fill_focused_field","entry_name":"Bank","saved_origin":"https://bank.example","field_type":"password","tab_id":5}"#;
        let parsed = parse_fill_focused_field_request(ok).unwrap().unwrap();
        assert_eq!(parsed.entry_name, "Bank");
        assert_eq!(parsed.field_type, AutofillFieldKind::Password);
        assert_eq!(parsed.tab_id, Some(5));

        let unknown = br#"{"action":"fill_focused_field","entry_name":"Bank","saved_origin":"https://bank.example","field_type":"password","extra":1}"#;
        assert!(parse_fill_focused_field_request(unknown).is_err());

        let bidi = "{\"action\":\"fill_focused_field\",\"entry_name\":\"Bank\u{202E}\",\"saved_origin\":\"https://bank.example\",\"field_type\":\"password\"}";
        assert!(parse_fill_focused_field_request(bidi.as_bytes()).is_err());

        let payload = build_cdp_insert_text_payload(9, br#"ab"c\d"#).unwrap();
        assert_eq!(
            std::str::from_utf8(payload.as_bytes()).unwrap(),
            r#"{"id":9,"method":"Input.insertText","params":{"text":"ab\"c\\d"}}"#
        );

        // Probe JS must not depend on document.hasFocus(), and must inspect document.baseURI + formaction.
        assert!(!FOCUSED_ELEMENT_PROBE_JS.contains("!document.hasFocus()"));
        assert!(FOCUSED_ELEMENT_PROBE_JS.contains("document.baseURI"));
        assert!(FOCUSED_ELEMENT_PROBE_JS.contains("formaction"));

        let world_payload = build_cdp_create_isolated_world_payload(7, "F-MAIN");
        assert_eq!(world_payload["method"], "Page.createIsolatedWorld");
        assert_eq!(world_payload["params"]["frameId"], "F-MAIN");
        let eval_world = build_cdp_eval_probe_in_world_payload(8, Some(42));
        assert_eq!(eval_world["method"], "Runtime.evaluate");
        assert_eq!(eval_world["params"]["contextId"], 42);
    }

    #[test]
    fn toctou_detects_unnamed_input_swap_via_dom_path_and_rect() {
        let mut driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            AutofillFieldKind::Password,
            None,
            "Secret!123456",
        );
        let mut p1 = MockDriver::valid_probe(
            "https://bank.example",
            "https://bank.example/signin",
            "password",
            "",
        );
        p1["domPath"] = json!("0/1/0");
        p1["rectTop"] = json!(100);
        let mut p2 = p1.clone();
        p2["domPath"] = json!("0/1/2");
        p2["rectTop"] = json!(240);
        driver.probes = RefCell::new(vec![Some(p1), Some(p2)]);

        let req = FillFocusedFieldRequest {
            entry_name: "Bank".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::Password,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &driver).unwrap();
        assert!(!out.filled);
        assert_eq!(out.reject_reason, Some(FillRejectReason::ToctouFrameChanged));
        assert!(driver.inserted_texts.borrow().is_empty());
    }

    #[test]
    fn autofill_inject_totp_validates_digits_wipes_zeroizing_utf8_and_blocks_toctou() {
        // 1. 6-digit and 8-digit TOTP codes pass and outcome JSON contains zero digits
        for code in ["482913", "09182736"] {
            let driver = MockDriver::happy(
                "https://bank.example",
                "https://bank.example/mfa",
                "text",
                AutofillFieldKind::TotpCode,
                None,
                code,
            );
            let req = FillFocusedFieldRequest {
                entry_name: "Bank TOTP".into(),
                saved_origin: "https://bank.example".into(),
                field_type: AutofillFieldKind::TotpCode,
                tab_id: None,
            };
            let out = verify_and_fill_focused_field(&req, &driver).unwrap();
            assert!(out.filled);
            assert_eq!(driver.inserted_texts.borrow().as_slice(), &[code]);
            let outcome_json = out.to_json_value().to_string();
            assert!(!outcome_json.contains(code));
        }

        // 2. Invalid TOTP payloads (wrong length or non-digits) are rejected fail-closed
        for bad_code in ["12345", "1234567", "123456789", "12ab56", "123 456"] {
            let driver = MockDriver::happy(
                "https://bank.example",
                "https://bank.example/mfa",
                "tel",
                AutofillFieldKind::TotpCode,
                None,
                bad_code,
            );
            let req = FillFocusedFieldRequest {
                entry_name: "Bank TOTP".into(),
                saved_origin: "https://bank.example".into(),
                field_type: AutofillFieldKind::TotpCode,
                tab_id: None,
            };
            let out = verify_and_fill_focused_field(&req, &driver).unwrap();
            assert!(!out.filled);
            assert_eq!(out.reject_reason, Some(FillRejectReason::SecretUnavailable));
            assert!(driver.inserted_texts.borrow().is_empty());
        }

        // 3. TOCTOU focus swap during TOTP checkout blocks insertion
        let toctou_driver = MockDriver::happy(
            "https://bank.example",
            "https://bank.example/mfa",
            "tel",
            AutofillFieldKind::TotpCode,
            None,
            "654321",
        );
        toctou_driver.probes.borrow_mut()[1] = Some(MockDriver::valid_probe(
            "https://bank.example",
            "https://bank.example/mfa",
            "tel",
            "swapped-otp-input",
        ));
        let req = FillFocusedFieldRequest {
            entry_name: "Bank TOTP".into(),
            saved_origin: "https://bank.example".into(),
            field_type: AutofillFieldKind::TotpCode,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &toctou_driver).unwrap();
        assert!(!out.filled);
        assert_eq!(out.reject_reason, Some(FillRejectReason::ToctouFrameChanged));
        assert!(toctou_driver.inserted_texts.borrow().is_empty());
        assert!(!out.to_json_value().to_string().contains("654321"));

        // 4. CDP Input.insertText payload built directly into ZeroizingUtf8
        let cdp_payload = build_cdp_insert_text_payload(11, b"482913").unwrap();
        assert_eq!(
            std::str::from_utf8(cdp_payload.as_bytes()).unwrap(),
            r#"{"id":11,"method":"Input.insertText","params":{"text":"482913"}}"#
        );
    }

    #[test]
    fn autofill_inject_parses_identity_and_card_field_kinds() {
        let cases = [
            ("username", AutofillFieldKind::Username),
            ("password", AutofillFieldKind::Password),
            ("totp_code", AutofillFieldKind::TotpCode),
            ("totp", AutofillFieldKind::TotpCode),
            ("identity_full_name", AutofillFieldKind::IdentityFullName),
            ("identity_email", AutofillFieldKind::IdentityEmail),
            ("identity_phone", AutofillFieldKind::IdentityPhone),
            ("identity_address", AutofillFieldKind::IdentityAddress),
            ("identity_postal_code", AutofillFieldKind::IdentityPostalCode),
            ("card_number", AutofillFieldKind::CardNumber),
            ("card_holder", AutofillFieldKind::CardHolder),
            ("card_expiry_month", AutofillFieldKind::CardExpiryMonth),
            ("card_expiry_year", AutofillFieldKind::CardExpiryYear),
            ("card_expiry_mm_yy", AutofillFieldKind::CardExpiryMmYy),
        ];
        for (raw, expected) in cases {
            let body = json!({
                "action": "fill_focused_field",
                "entry_name": "profile-1",
                "saved_origin": "https://shop.example",
                "field_type": raw,
            })
            .to_string();
            let parsed = parse_fill_focused_field_request(body.as_bytes())
                .unwrap()
                .expect("should parse fill_focused_field");
            assert_eq!(parsed.field_type, expected);
        }

        // CVV/unknown field types are strictly rejected
        for bad in ["cvv", "card_cvv", "cvc", "security_code"] {
            let body = json!({
                "action": "fill_focused_field",
                "entry_name": "card-1",
                "saved_origin": "https://shop.example",
                "field_type": bad,
            })
            .to_string();
            assert!(parse_fill_focused_field_request(body.as_bytes()).is_err());
        }
    }

    #[test]
    fn autofill_inject_identity_happy_and_input_type_checks() {
        // 1. Identity fields allow localhost/HTTPS and check inputType compatibility
        let driver = MockDriver::happy(
            "http://localhost:3000",
            "http://localhost:3000/checkout",
            "email",
            AutofillFieldKind::IdentityEmail,
            None,
            "alice@example.com",
        );
        let req = FillFocusedFieldRequest {
            entry_name: "id-1".into(),
            saved_origin: "http://localhost:3000".into(),
            field_type: AutofillFieldKind::IdentityEmail,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &driver).unwrap();
        assert!(out.filled);
        assert_eq!(driver.checkout_calls.get(), 1);
        assert_eq!(driver.card_confirm_calls.get(), 0);
        assert_eq!(driver.inserted_texts.borrow().as_slice(), &["alice@example.com"]);

        // 2. Mismatched inputType is blocked without secret checkout
        let bad_driver = MockDriver::happy(
            "https://shop.example",
            "https://shop.example/signup",
            "password",
            AutofillFieldKind::IdentityEmail,
            None,
            "alice@example.com",
        );
        let bad_req = FillFocusedFieldRequest {
            entry_name: "id-1".into(),
            saved_origin: "https://shop.example".into(),
            field_type: AutofillFieldKind::IdentityEmail,
            tab_id: None,
        };
        let bad_out = verify_and_fill_focused_field(&bad_req, &bad_driver).unwrap();
        assert!(!bad_out.filled);
        assert_eq!(bad_out.reject_reason, Some(FillRejectReason::FieldKindMismatch));
        assert_eq!(bad_driver.checkout_calls.get(), 0);
        assert!(bad_driver.inserted_texts.borrow().is_empty());

        let name_into_email = MockDriver::happy(
            "https://shop.example",
            "https://shop.example/signup",
            "email",
            AutofillFieldKind::IdentityFullName,
            None,
            "Hong Gil Dong",
        );
        let name_req = FillFocusedFieldRequest {
            entry_name: "id-1".into(),
            saved_origin: "https://shop.example".into(),
            field_type: AutofillFieldKind::IdentityFullName,
            tab_id: None,
        };
        let name_out = verify_and_fill_focused_field(&name_req, &name_into_email).unwrap();
        assert!(!name_out.filled);
        assert_eq!(name_out.reject_reason, Some(FillRejectReason::FieldKindMismatch));
        assert_eq!(name_into_email.checkout_calls.get(), 0);
    }

    #[test]
    fn autofill_inject_card_policy_and_origin_enforcement() {
        // 1. All http:// schemes including http://localhost and http://127.0.0.1 are denied for Card*
        for insecure in ["http://localhost:3000", "http://127.0.0.1:8080", "http://shop.example"] {
            let driver = MockDriver::happy_card(
                insecure,
                &format!("{insecure}/pay"),
                "text",
                AutofillFieldKind::CardNumber,
                "4111111111111111",
                true,
            );
            let req = FillFocusedFieldRequest {
                entry_name: "card-1".into(),
                saved_origin: insecure.into(),
                field_type: AutofillFieldKind::CardNumber,
                tab_id: None,
            };
            let out = verify_and_fill_focused_field(&req, &driver).unwrap();
            assert!(!out.filled);
            assert_eq!(
                out.reject_reason,
                Some(FillRejectReason::OriginGuard(AutofillDecision::DenyInsecureScheme))
            );
            assert_eq!(driver.card_confirm_calls.get(), 0);
            assert_eq!(driver.checkout_calls.get(), 0);
        }

        // 2. Merchant not in allowed_merchants is denied before confirmation or checkout
        let mut merchant_driver = MockDriver::happy_card(
            "https://other.example",
            "https://other.example/pay",
            "text",
            AutofillFieldKind::CardNumber,
            "4111111111111111",
            true,
        );
        if let Some(policy) = merchant_driver.card_policy.as_mut() {
            policy.allowed_merchants = vec!["https://trusted.example".into()];
        }
        let m_req = FillFocusedFieldRequest {
            entry_name: "card-1".into(),
            saved_origin: "https://other.example".into(),
            field_type: AutofillFieldKind::CardNumber,
            tab_id: None,
        };
        let m_out = verify_and_fill_focused_field(&m_req, &merchant_driver).unwrap();
        assert!(!m_out.filled);
        assert_eq!(
            m_out.reject_reason,
            Some(FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch))
        );
        assert_eq!(merchant_driver.card_confirm_calls.get(), 0);
        assert_eq!(merchant_driver.checkout_calls.get(), 0);

        // 3. Disabled or expired card is rejected before confirmation or checkout
        let mut disabled_driver = MockDriver::happy_card(
            "https://shop.example",
            "https://shop.example/pay",
            "text",
            AutofillFieldKind::CardNumber,
            "4111111111111111",
            true,
        );
        disabled_driver.card_policy.as_mut().unwrap().enabled = false;
        let card_req = FillFocusedFieldRequest {
            entry_name: "card-1".into(),
            saved_origin: "https://shop.example".into(),
            field_type: AutofillFieldKind::CardNumber,
            tab_id: None,
        };
        let d_out = verify_and_fill_focused_field(&card_req, &disabled_driver).unwrap();
        assert!(!d_out.filled);
        assert_eq!(d_out.reject_reason, Some(FillRejectReason::CardPolicyUnavailable));
        assert_eq!(disabled_driver.card_confirm_calls.get(), 0);
        assert_eq!(disabled_driver.checkout_calls.get(), 0);

        let mut expired_driver = MockDriver::happy_card(
            "https://shop.example",
            "https://shop.example/pay",
            "text",
            AutofillFieldKind::CardNumber,
            "4111111111111111",
            true,
        );
        expired_driver.card_policy.as_mut().unwrap().exp_year = 2025;
        let e_out = verify_and_fill_focused_field(&card_req, &expired_driver).unwrap();
        assert!(!e_out.filled);
        assert_eq!(e_out.reject_reason, Some(FillRejectReason::CardPolicyUnavailable));
        assert_eq!(expired_driver.card_confirm_calls.get(), 0);
        assert_eq!(expired_driver.checkout_calls.get(), 0);

        // 4. Incompatible inputType rejects before confirmation or checkout
        let bad_type_driver = MockDriver::happy_card(
            "https://shop.example",
            "https://shop.example/pay",
            "email",
            AutofillFieldKind::CardExpiryMonth,
            "12",
            true,
        );
        let bad_type_req = FillFocusedFieldRequest {
            entry_name: "card-1".into(),
            saved_origin: "https://shop.example".into(),
            field_type: AutofillFieldKind::CardExpiryMonth,
            tab_id: None,
        };
        let bt_out = verify_and_fill_focused_field(&bad_type_req, &bad_type_driver).unwrap();
        assert!(!bt_out.filled);
        assert_eq!(bt_out.reject_reason, Some(FillRejectReason::FieldKindMismatch));
        assert_eq!(bad_type_driver.card_confirm_calls.get(), 0);
        assert_eq!(bad_type_driver.checkout_calls.get(), 0);
    }

    #[test]
    fn autofill_inject_card_confirmation_gate_and_toctou() {
        // 1. Denied confirmation aborts BEFORE checkout_secret (0 checkout calls)
        let denied_driver = MockDriver::happy_card(
            "https://shop.example",
            "https://shop.example/pay",
            "text",
            AutofillFieldKind::CardNumber,
            "4111111111111111",
            false,
        );
        let pan_req = FillFocusedFieldRequest {
            entry_name: "card-1".into(),
            saved_origin: "https://shop.example".into(),
            field_type: AutofillFieldKind::CardNumber,
            tab_id: None,
        };
        let denied_out = verify_and_fill_focused_field(&pan_req, &denied_driver).unwrap();
        assert!(!denied_out.filled);
        assert_eq!(denied_out.reject_reason, Some(FillRejectReason::UserConfirmationDenied));
        assert_eq!(denied_driver.card_confirm_calls.get(), 1);
        assert_eq!(denied_driver.checkout_calls.get(), 0);
        assert!(denied_driver.inserted_texts.borrow().is_empty());

        // 2. Approved confirmation followed by focus/TOCTOU drift aborts before Input.insertText
        let toctou_driver = MockDriver::happy_card(
            "https://shop.example",
            "https://shop.example/pay",
            "text",
            AutofillFieldKind::CardNumber,
            "4111111111111111",
            true,
        );
        toctou_driver.probes.borrow_mut()[1] = Some(MockDriver::valid_probe(
            "https://shop.example",
            "https://shop.example/pay",
            "text",
            "attacker-swapped-pan",
        ));
        let toctou_out = verify_and_fill_focused_field(&pan_req, &toctou_driver).unwrap();
        assert!(!toctou_out.filled);
        assert_eq!(toctou_out.reject_reason, Some(FillRejectReason::ToctouFrameChanged));
        assert_eq!(toctou_driver.card_confirm_calls.get(), 1);
        assert_eq!(toctou_driver.checkout_calls.get(), 1);
        assert!(toctou_driver.inserted_texts.borrow().is_empty());

        // 3. All 5 card fields succeed when confirmed and outcome JSON exposes zero PAN digits
        let card_cases = [
            (AutofillFieldKind::CardNumber, "tel", "4111111111111111"),
            (AutofillFieldKind::CardHolder, "text", "HONG GIL DONG"),
            (AutofillFieldKind::CardExpiryMonth, "number", "12"),
            (AutofillFieldKind::CardExpiryYear, "text", "2029"),
            (AutofillFieldKind::CardExpiryMmYy, "text", "12/29"),
        ];
        for (kind, input_type, secret) in card_cases {
            let driver = MockDriver::happy_card(
                "https://shop.example",
                "https://shop.example/pay",
                input_type,
                kind,
                secret,
                true,
            );
            let req = FillFocusedFieldRequest {
                entry_name: "card-1".into(),
                saved_origin: "https://shop.example".into(),
                field_type: kind,
                tab_id: None,
            };
            let out = verify_and_fill_focused_field(&req, &driver).unwrap();
            assert!(out.filled, "expected filled for {kind:?}");
            assert_eq!(driver.card_confirm_calls.get(), 1);
            assert_eq!(driver.checkout_calls.get(), 1);
            assert_eq!(driver.inserted_texts.borrow().as_slice(), &[secret]);
            if kind == AutofillFieldKind::CardNumber {
                assert!(!out.to_json_value().to_string().contains(secret));
            }
        }
    }

    #[test]
    fn autofill_inject_card_dialog_text_hides_pan_and_matches_security_contract() {
        let ctx = CardConfirmContext {
            owner_hwnd: 1,
            merchant_origin: "https://shop.example\u{202E}".into(),
            payment_iframe_origin: None,
            card_id: "card-1".into(),
            card_label: "4111222233334444".into(),
            last4: "4444".into(),
            field_type: AutofillFieldKind::CardNumber,
        };
        let (caption, body) = format_card_confirm_dialog_text(&ctx).unwrap();
        assert!(!caption.is_empty());
        assert!(!body.contains("4111222233334444"));
        assert!(!body.contains('\u{202E}'));
        assert!(body.contains("****-4444"));
        assert!(body.contains("https://shop.example"));
        assert!(!body.contains("결제 입력 프레임(PG)"));

        let mut psp_ctx = ctx.clone();
        psp_ctx.payment_iframe_origin = Some("https://js.stripe.com\u{202E}".into());
        let (_, psp_body) = format_card_confirm_dialog_text(&psp_ctx).unwrap();
        assert!(psp_body.contains("가맹점: https://shop.example"));
        assert!(psp_body.contains("결제 입력 프레임(PG): https://js.stripe.com"));
        assert!(!psp_body.contains('\u{202E}'));

        let mut bad_psp = ctx.clone();
        bad_psp.payment_iframe_origin = Some("http://js.stripe.com".into());
        assert!(format_card_confirm_dialog_text(&bad_psp).is_err());

        let mut bad_scheme = ctx.clone();
        bad_scheme.merchant_origin = "http://localhost:3000".into();
        assert!(format_card_confirm_dialog_text(&bad_scheme).is_err());

        let mut bad_field = ctx.clone();
        bad_field.field_type = AutofillFieldKind::Password;
        assert!(format_card_confirm_dialog_text(&bad_field).is_err());

        let src = include_str!("autofill_inject.rs");
        assert!(src.contains("MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND"));
        assert!(!src.contains(&format!("#[derive({}", "Serialize")));
        assert!(!src.contains(&format!("#[derive({}", "Deserialize")));
    }

    #[test]
    fn autofill_inject_allows_verified_2_level_trusted_psp_iframe_and_rejects_untrusted() {
        let psp_snap = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://shop.example/checkout".into(),
                    "https://js.stripe.com/v3/elements".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::CardNumber,
            }),
            frame_ids_top_to_target: vec!["F-MAIN".into(), "F-PSP".into()],
            target_url: "https://js.stripe.com/v3/elements".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::CardNumber,
        };
        let psp_tree = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://shop.example/checkout",
                    "securityOrigin": "https://shop.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-PSP",
                        "url": "https://js.stripe.com/v3/elements",
                        "securityOrigin": "https://js.stripe.com"
                    }
                }]
            }
        });
        let probe = MockDriver::valid_probe(
            "https://js.stripe.com",
            "https://js.stripe.com/v3/elements",
            "tel",
            "cardnumber",
        );
        let driver = MockDriver {
            binding: None,
            card_policy: Some(CardAutofillPolicy {
                card_id: "card-1".into(),
                label: "Work Card".into(),
                last4: "4242".into(),
                exp_month: 12,
                exp_year: 2029,
                allowed_merchants: vec!["https://shop.example".into()],
                enabled: true,
            }),
            card_confirmed: true,
            card_confirm_calls: Cell::new(0),
            now_unix: 1_795_478_400,
            snapshots: RefCell::new(vec![Some(psp_snap.clone()), Some(psp_snap)]),
            trees: RefCell::new(vec![Some(psp_tree.clone()), Some(psp_tree)]),
            probes: RefCell::new(vec![Some(probe.clone()), Some(probe)]),
            locked_sequence: RefCell::new(vec![false, false]),
            secret_value: Some("4111111111114242".into()),
            checkout_calls: Cell::new(0),
            inserted_texts: RefCell::new(Vec::new()),
        };
        let req = FillFocusedFieldRequest {
            entry_name: "card-1".into(),
            saved_origin: "https://shop.example".into(),
            field_type: AutofillFieldKind::CardNumber,
            tab_id: None,
        };
        let out = verify_and_fill_focused_field(&req, &driver).unwrap();
        assert!(out.filled);
        assert_eq!(driver.card_confirm_calls.get(), 1);
        assert_eq!(driver.checkout_calls.get(), 1);
        assert_eq!(driver.inserted_texts.borrow().as_slice(), &["4111111111114242"]);

        // Untrusted cross-origin card iframe is rejected before confirmation or checkout
        let evil_snap = HostCefFrameSnapshot {
            chain_result: Ok(FrameOriginChain {
                ancestors_top_to_target: vec![
                    "https://shop.example/checkout".into(),
                    "https://evil-psp.example/steal".into(),
                ],
                target_is_main: false,
                target_sandboxed_opaque: false,
                field_type: AutofillFieldKind::CardNumber,
            }),
            frame_ids_top_to_target: vec!["F-MAIN".into(), "F-EVIL".into()],
            target_url: "https://evil-psp.example/steal".into(),
            target_is_main: false,
            field_type: AutofillFieldKind::CardNumber,
        };
        let evil_tree = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://shop.example/checkout",
                    "securityOrigin": "https://shop.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-EVIL",
                        "url": "https://evil-psp.example/steal",
                        "securityOrigin": "https://evil-psp.example"
                    }
                }]
            }
        });
        let evil_driver = MockDriver {
            binding: None,
            card_policy: driver.card_policy.clone(),
            card_confirmed: true,
            card_confirm_calls: Cell::new(0),
            now_unix: 1_795_478_400,
            snapshots: RefCell::new(vec![Some(evil_snap)]),
            trees: RefCell::new(vec![Some(evil_tree)]),
            probes: RefCell::new(vec![]),
            locked_sequence: RefCell::new(vec![false]),
            secret_value: Some("4111111111114242".into()),
            checkout_calls: Cell::new(0),
            inserted_texts: RefCell::new(Vec::new()),
        };
        let evil_out = verify_and_fill_focused_field(&req, &evil_driver).unwrap();
        assert!(!evil_out.filled);
        assert_eq!(evil_driver.card_confirm_calls.get(), 0);
        assert_eq!(evil_driver.checkout_calls.get(), 0);
    }

    #[test]
    fn autofill_outcome_includes_korean_user_reason_on_denial_and_null_on_success() {
        let ok_outcome = FillFocusedFieldOutcome {
            filled: true,
            decision: AutofillDecision::Allow,
            reject_reason: None,
            vault_locked: false,
        };
        let ok_json = ok_outcome.to_json_value();
        assert!(ok_json["userReason"].is_null());

        for reason in [
            FillRejectReason::OriginGuard(AutofillDecision::DenyInsecureScheme),
            FillRejectReason::OriginGuard(AutofillDecision::DenyCrossOriginAncestor),
            FillRejectReason::OriginGuard(AutofillDecision::DenyOpaqueSandbox),
            FillRejectReason::OriginGuard(AutofillDecision::DenyOriginMismatch),
            FillRejectReason::OriginBindingMismatch,
            FillRejectReason::VaultLocked,
            FillRejectReason::NoFocusedTarget,
            FillRejectReason::NonMainFrameUnsupported,
            FillRejectReason::ElementNotEditable,
            FillRejectReason::FieldKindMismatch,
            FillRejectReason::ToctouFrameChanged,
            FillRejectReason::CdpUnavailable,
            FillRejectReason::SecretUnavailable,
            FillRejectReason::UsernameLabelUnavailable,
            FillRejectReason::UserConfirmationDenied,
            FillRejectReason::CardPolicyUnavailable,
        ] {
            let rej = FillFocusedFieldOutcome::reject(
                AutofillDecision::DenyOriginMismatch,
                reason,
                false,
            );
            let msg = rej.to_json_value()["userReason"].as_str().unwrap_or("").to_owned();
            assert!(!msg.is_empty());
        }
    }
}
