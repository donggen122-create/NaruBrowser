//! Host CDP orchestration for lossless full-page translation (`TASK_SPEC_V140.md` Track 1
//! & `TASK_SPEC_V140_ADDENDUM.md` §1.1–1.2).
//!
//! Security & reliability invariants:
//! - Uses `serde_json::Value` ONLY (no `serde` derive, no `unicode-properties` in `cef-host`).
//! - Blocks off-the-record tabs, non-HTTP(S) schemes, `naru-api.localhost` / `*.naru-api.localhost`,
//!   and `[data-naru-vault]` documents before extraction and again before every batch apply.
//! - Caches `(browser_id, main_frame_id, normalized_url, execution_context_id)` in
//!   `TabTranslateState`: `Page.createIsolatedWorld(worldName: "naru_page_translate",
//!   grantUniveralAccess: false)` runs AT MOST once per page session, and context invalidation
//!   (`Cannot find context with specified id`) immediately aborts with `toctou_page_changed`
//!   instead of recreating a fresh world.
//! - Every `Runtime.evaluate` payload sets `returnByValue: true`, `awaitPromise: false`,
//!   `userGesture: false`, `disableBreaks: true`, `silent: true`, paired with `CDP_EVAL_TIMEOUT` (5s).
//! - Guards against SPA in-place DOM mutation by recording `(nodeId, expectedText)` at extract time
//!   and re-checking `node.isConnected === true && !shouldSkipTextNode(node) && node.nodeValue === expectedText`
//!   right before applying each node's translation; mismatched nodes are skipped and counted.
//! - `WeakRef` temporary handle map is bounded by `MAX_PAGE_NODES` (2,000) and cleared immediately
//!   upon completion or abort; `restore` re-walks `TreeWalker(document.body, SHOW_TEXT)` inside
//!   the Isolated World using `originals.has(node)` / `originals.delete(node)`.
//! - Never holds `Mutex<HashMap<i32, TabTranslateState>>` across CDP or AI translation calls.

use naru_browser::shell_core::page_translate::{
    validate_source_origin, validate_target_lang, TranslateBatchRequest, TranslateBatchResponse,
    MAX_BATCH_CHARS, MAX_BATCH_NODES, MAX_PAGE_NODES,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::Duration,
};
use url::Url;

#[allow(dead_code)]
pub const ISOLATED_WORLD_NAME: &str = "naru_page_translate";
#[allow(dead_code)]
pub const COMMAND_NARU_TRANSLATE: i32 = 26521;
#[allow(dead_code)]
pub const COMMAND_NARU_TRANSLATE_RESTORE: i32 = 26522;
#[allow(dead_code)]
pub const MAX_PAGE_TRANSLATE_BODY_BYTES: usize = 4 * 1024;
#[allow(dead_code)]
pub const CDP_EVAL_TIMEOUT: Duration = Duration::from_secs(5);

/// 23 non-prose / interactive / sensitive ancestor tags excluded from translation.
/// Must match `SKIP_ANCESTOR_TAGS` in `cef-host/extension/page_translate.js`.
#[allow(dead_code)]
pub const SKIP_ANCESTOR_TAGS: [&str; 23] = [
    "SCRIPT",
    "STYLE",
    "NOSCRIPT",
    "TEMPLATE",
    "HEAD",
    "TITLE",
    "OBJECT",
    "EMBED",
    "CANVAS",
    "AUDIO",
    "VIDEO",
    "SLOT",
    "CODE",
    "PRE",
    "KBD",
    "SAMP",
    "SVG",
    "MATH",
    "INPUT",
    "TEXTAREA",
    "SELECT",
    "OPTION",
    "IFRAME",
];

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

/// Strips C0/C1 control chars (preserving `\n` and `\t`) and BiDi/format characters.
pub fn sanitize_display_text(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| {
            if ch == '\n' || ch == '\t' {
                return true;
            }
            !ch.is_control() && !is_bidi_or_format_char(ch)
        })
        .collect()
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageTranslateAction {
    Translate {
        target_lang: String,
        tab_id: Option<i32>,
    },
    Restore {
        tab_id: Option<i32>,
    },
    Status {
        tab_id: Option<i32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslatePhase {
    Idle,
    Translating,
    Translated,
}

impl TranslatePhase {
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Translating => "translating",
            Self::Translated => "translated",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageTranslateApiResult {
    pub ok: bool,
    pub state: TranslatePhase,
    pub target_lang: Option<String>,
    pub translated_count: usize,
    pub limit_reached: bool,
    pub skipped_count: usize,
    pub reason: Option<String>,
}

impl PageTranslateApiResult {
    #[allow(dead_code)]
    pub fn to_json_value(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("ok".to_owned(), Value::Bool(self.ok));
        obj.insert("state".to_owned(), Value::String(self.state.as_str().to_owned()));
        obj.insert(
            "targetLang".to_owned(),
            match &self.target_lang {
                Some(lang) => Value::String(lang.clone()),
                None => Value::Null,
            },
        );
        obj.insert(
            "translatedCount".to_owned(),
            Value::from(self.translated_count as u64),
        );
        if self.limit_reached {
            obj.insert("limitReached".to_owned(), Value::Bool(true));
        }
        if self.skipped_count > 0 {
            obj.insert(
                "skippedCount".to_owned(),
                Value::from(self.skipped_count as u64),
            );
        }
        if let Some(reason) = &self.reason {
            obj.insert(
                "reason".to_owned(),
                Value::String(sanitize_display_text(reason)),
            );
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageTranslateTabSnapshot {
    pub browser_id: i32,
    pub main_frame_id: String,
    pub main_frame_url: String,
    pub is_off_the_record: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdpEvalError {
    ContextDestroyed,
    EvalFailed(String),
    #[allow(dead_code)]
    Unavailable,
}

pub trait PageTranslateCdpDriver {
    fn snapshot_main_frame(&self, tab_id: Option<i32>) -> Option<PageTranslateTabSnapshot>;
    fn cdp_create_isolated_world(&self, browser_id: i32, frame_id: &str) -> Option<i64>;
    fn cdp_eval_in_world(
        &self,
        browser_id: i32,
        context_id: i64,
        expr: &str,
    ) -> Option<Value>;
    fn translate_batch(&self, req: &TranslateBatchRequest) -> Result<TranslateBatchResponse, String>;
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Parses a `POST /v1/page-translate` JSON request manually via `serde_json::Value`,
/// enforcing `<= 4 KiB` body limit, strict `action` routing, and zero unknown fields.
#[allow(dead_code)]
pub fn parse_page_translate_request(body: &[u8]) -> Result<PageTranslateAction, String> {
    if body.len() > MAX_PAGE_TRANSLATE_BODY_BYTES {
        return Err("페이지 번역 요청 크기가 허용 한도(4 KiB)를 초과했습니다.".into());
    }
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|_| "페이지 번역 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
    let Some(obj) = parsed.as_object() else {
        return Err("페이지 번역 요청은 JSON 객체여야 합니다.".into());
    };

    let action_raw = obj
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "페이지 번역 action 필드가 필요합니다.".to_owned())?;
    if action_raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("페이지 번역 action 형식이 올바르지 않습니다.".into());
    }

    let tab_id = match obj.get("tab_id") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let n = val
                .as_i64()
                .ok_or_else(|| "tab_id는 양의 정수여야 합니다.".to_owned())?;
            let id = i32::try_from(n)
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| "tab_id는 양의 정수여야 합니다.".to_owned())?;
            Some(id)
        }
    };

    match action_raw {
        "translate" => {
            for key in obj.keys() {
                if !matches!(key.as_str(), "action" | "target_lang" | "tab_id") {
                    return Err("페이지 번역 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
                }
            }
            let raw_lang = obj
                .get("target_lang")
                .and_then(Value::as_str)
                .ok_or_else(|| "번역 대상 언어(target_lang)가 필요합니다.".to_owned())?;
            if raw_lang
                .chars()
                .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
            {
                return Err("대상 언어 코드에 허용되지 않는 문자가 포함되어 있습니다.".into());
            }
            let validated_lang = validate_target_lang(raw_lang)?;
            Ok(PageTranslateAction::Translate {
                target_lang: validated_lang.to_owned(),
                tab_id,
            })
        }
        "restore" => {
            for key in obj.keys() {
                if !matches!(key.as_str(), "action" | "tab_id") {
                    return Err("원문 복원 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
                }
            }
            Ok(PageTranslateAction::Restore { tab_id })
        }
        "status" => {
            for key in obj.keys() {
                if !matches!(key.as_str(), "action" | "tab_id") {
                    return Err("번역 상태 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
                }
            }
            Ok(PageTranslateAction::Status { tab_id })
        }
        _ => Err("지원하지 않는 페이지 번역 action입니다.".into()),
    }
}

/// Validates a full main-frame URL for page translation and returns `(source_origin, normalized_url)`.
/// Strips `#fragment` in `normalized_url` for TOCTOU comparison.
pub fn validate_translatable_url(raw_url: &str) -> Result<(String, String), &'static str> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("missing_origin");
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("invalid_origin");
    }
    let mut parsed = Url::parse(trimmed).map_err(|_| "invalid_origin")?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("disallowed_scheme");
    }
    let Some(host_raw) = parsed.host_str() else {
        return Err("missing_origin");
    };
    let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host == "naru-api.localhost"
        || host.ends_with(".naru-api.localhost")
    {
        return Err("privileged_host_forbidden");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("invalid_origin");
    }
    let default_port = match scheme.as_str() {
        "https" => 443u16,
        "http" => 80u16,
        _ => return Err("disallowed_scheme"),
    };
    let port = parsed.port_or_known_default().ok_or("invalid_origin")?;
    let origin = if port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    };
    if validate_source_origin(&origin).is_err() {
        return Err("privileged_host_forbidden");
    }
    parsed.set_fragment(None);
    Ok((origin, parsed.into()))
}

#[allow(dead_code)]
pub fn is_page_translatable_for_menu(url: &str, is_off_the_record: bool) -> bool {
    !is_off_the_record && validate_translatable_url(url).is_ok()
}

/// Builds the CDP `Page.createIsolatedWorld` payload (`grantUniveralAccess: false`).
#[allow(dead_code)]
pub fn build_cdp_create_isolated_world_payload(msg_id: u64, frame_id: &str) -> Value {
    json!({
        "id": msg_id,
        "method": "Page.createIsolatedWorld",
        "params": {
            "frameId": frame_id,
            "worldName": ISOLATED_WORLD_NAME,
            "grantUniveralAccess": false
        }
    })
}

/// Builds a CDP `Runtime.evaluate` payload targeting `context_id` with full safety flags.
#[allow(dead_code)]
pub fn build_cdp_eval_in_world_payload(msg_id: u64, context_id: i64, expression: &str) -> Value {
    json!({
        "id": msg_id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": expression,
            "contextId": context_id,
            "returnByValue": true,
            "awaitPromise": false,
            "userGesture": false,
            "disableBreaks": true,
            "silent": true
        }
    })
}

/// Detects CDP execution-context invalidation errors (`Cannot find context with specified id`).
pub fn is_context_invalidated_error_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("cannot find context with specified id")
        || lower.contains("execution context was destroyed")
}

fn parse_cdp_eval_result(raw: Value) -> Result<Value, CdpEvalError> {
    if let Some(err_obj) = raw.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err_obj.as_str())
            .unwrap_or("cdp_error");
        if is_context_invalidated_error_message(msg) {
            return Err(CdpEvalError::ContextDestroyed);
        }
        return Err(CdpEvalError::EvalFailed(msg.to_owned()));
    }
    if let Some(exc) = raw.get("exceptionDetails") {
        let exc_text = exc
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| {
                exc.get("exception")
                    .and_then(|e| e.get("description"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("exception");
        if is_context_invalidated_error_message(exc_text) {
            return Err(CdpEvalError::ContextDestroyed);
        }
        return Err(CdpEvalError::EvalFailed(exc_text.to_owned()));
    }
    if let Some(inner) = raw.get("result").and_then(|res| res.get("value")) {
        return Ok(inner.clone());
    }
    Ok(raw)
}

/// Shared Isolated World DOM helpers executed inside `naru_page_translate`.
/// Keep `SKIP_ANCESTOR_TAGS` and `hasSensitiveAutocomplete` identical to `cef-host/extension/page_translate.js`.
pub const ISOLATED_WORLD_HELPERS_JS: &str = r#"
const MAX_PAGE_NODES = 2000;
const SHOW_TEXT_FILTER = 4;
const STATE_KEY = Symbol.for("naru.pageTranslate.v1");
const UNSAFE_DISPLAY_CHARS_RE = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/g;
const SKIP_ANCESTOR_TAGS = new Set([
  "SCRIPT",
  "STYLE",
  "NOSCRIPT",
  "TEMPLATE",
  "HEAD",
  "TITLE",
  "OBJECT",
  "EMBED",
  "CANVAS",
  "AUDIO",
  "VIDEO",
  "SLOT",
  "CODE",
  "PRE",
  "KBD",
  "SAMP",
  "SVG",
  "MATH",
  "INPUT",
  "TEXTAREA",
  "SELECT",
  "OPTION",
  "IFRAME",
]);

function sanitizeDisplayText(raw) {
  if (typeof raw !== "string") return "";
  return raw.replace(UNSAFE_DISPLAY_CHARS_RE, "");
}

function hasSensitiveAutocomplete(el) {
  const raw = typeof el?.getAttribute === "function" ? el.getAttribute("autocomplete") : null;
  if (typeof raw !== "string" || !raw.trim()) return false;
  const lower = raw.toLowerCase();
  if (lower.includes("password") || lower.includes("cc-")) {
    return true;
  }
  const tokens = lower.trim().split(/\s+/);
  return tokens.includes("one-time-code");
}

function hasNoTranslateAttr(el) {
  if (!el) return false;
  if (typeof el.hasAttribute === "function") {
    return el.hasAttribute("data-naru-no-translate");
  }
  if (typeof el.getAttribute === "function") {
    return el.getAttribute("data-naru-no-translate") !== null;
  }
  return false;
}

function shouldSkipTextNode(textNode) {
  let cur = textNode?.parentElement ?? textNode?.parentNode ?? null;
  if (!cur) return true;

  let resolvedEditableFromProp = false;
  if (typeof cur.isContentEditable === "boolean") {
    resolvedEditableFromProp = true;
    if (cur.isContentEditable === true) {
      return true;
    }
  }

  let resolvedEditableFromAttr = false;
  while (cur && cur.nodeType !== 9) {
    const tag = typeof cur.tagName === "string" ? cur.tagName.toUpperCase() : "";
    if (SKIP_ANCESTOR_TAGS.has(tag)) {
      return true;
    }
    if (cur.isContentEditable === true && !resolvedEditableFromProp) {
      return true;
    }
    if (!resolvedEditableFromProp && !resolvedEditableFromAttr && typeof cur.getAttribute === "function") {
      const ce = cur.getAttribute("contenteditable");
      if (ce !== null && ce !== undefined) {
        const normalized = String(ce).trim().toLowerCase();
        if (normalized === "false") {
          resolvedEditableFromAttr = true;
        } else if (normalized === "" || normalized === "true" || normalized === "plaintext-only") {
          return true;
        }
      }
    }
    if (hasNoTranslateAttr(cur) || hasSensitiveAutocomplete(cur)) {
      return true;
    }
    cur = cur.parentElement ?? cur.parentNode ?? null;
  }
  return false;
}

function checkTranslatablePage(doc, win) {
  if (!doc || !win) {
    return { ok: false, reason: "missing_document" };
  }
  if (
    doc.documentElement?.hasAttribute?.("data-naru-vault") ||
    (doc.documentElement?.getAttribute?.("data-naru-vault") !== null &&
      doc.documentElement?.getAttribute?.("data-naru-vault") !== undefined) ||
    doc.body?.hasAttribute?.("data-naru-vault") ||
    (doc.body?.getAttribute?.("data-naru-vault") !== null &&
      doc.body?.getAttribute?.("data-naru-vault") !== undefined) ||
    (typeof doc.querySelector === "function" && doc.querySelector("[data-naru-vault]") !== null)
  ) {
    return { ok: false, reason: "vault_document_forbidden" };
  }
  const rawHref =
    typeof win.location?.href === "string" && win.location.href.trim()
      ? win.location.href.trim()
      : typeof doc.location?.href === "string" && doc.location.href.trim()
        ? doc.location.href.trim()
        : "";
  if (!rawHref) {
    return { ok: false, reason: "missing_origin" };
  }
  let parsed;
  try {
    parsed = new URL(rawHref);
  } catch {
    return { ok: false, reason: "invalid_origin" };
  }
  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== "http:" && protocol !== "https:") {
    return { ok: false, reason: "disallowed_scheme" };
  }
  const hostname = parsed.hostname.toLowerCase().replace(/\.+$/, "");
  if (
    !hostname ||
    hostname === "naru-api.localhost" ||
    hostname.endsWith(".naru-api.localhost")
  ) {
    return { ok: false, reason: "privileged_host_forbidden" };
  }
  return { ok: true, origin: parsed.origin };
}

function getTranslateState() {
  let state = globalThis[STATE_KEY];
  if (!state || typeof state !== "object") {
    state = {
      originals: new WeakMap(),
      pendingNodes: new Map(),
      isTranslated: false,
      targetLang: null,
    };
    globalThis[STATE_KEY] = state;
  }
  return state;
}
"#;

pub fn build_extract_script() -> String {
    format!(
        r#"(() => {{
{ISOLATED_WORLD_HELPERS_JS}
  try {{
    const pageCheck = checkTranslatablePage(document, window);
    if (!pageCheck.ok) {{
      return {{ ok: false, reason: pageCheck.reason || "policy_denied" }};
    }}
    const rootNode = document.body || document.documentElement;
    if (!rootNode) {{
      return {{ ok: false, reason: "missing_document" }};
    }}
    const state = getTranslateState();
    state.pendingNodes.clear();
    const showText = window.NodeFilter?.SHOW_TEXT ?? SHOW_TEXT_FILTER;
    const walker = document.createTreeWalker(rootNode, showText);
    const items = [];
    let limitReached = false;
    let node;
    while ((node = walker.nextNode())) {{
      if (typeof node.nodeValue !== "string" || node.nodeValue.trim().length === 0) {{
        continue;
      }}
      if (shouldSkipTextNode(node)) {{
        continue;
      }}
      if (items.length >= MAX_PAGE_NODES) {{
        limitReached = true;
        break;
      }}
      const id = items.length;
      const expectedText = String(node.nodeValue ?? "");
      const sourceText = state.originals.has(node)
        ? String(state.originals.get(node) ?? "")
        : expectedText;
      state.pendingNodes.set(id, {{
        ref: new WeakRef(node),
        expectedText,
      }});
      items.push({{ id, text: sourceText }});
    }}
    return {{
      ok: true,
      origin: pageCheck.origin,
      limitReached,
      items,
    }};
  }} catch (_) {{
    return {{ ok: false, reason: "extract_failed" }};
  }}
}})()"#
    )
}

pub fn build_apply_script(
    entries: &[(usize, &str)],
    target_lang: &str,
    clear_after: bool,
) -> Result<String, String> {
    let serialized_entries = Value::Array(
        entries
            .iter()
            .map(|(id, text)| {
                json!({
                    "id": *id as u64,
                    "text": *text,
                })
            })
            .collect(),
    )
    .to_string();
    let serialized_lang = Value::String(target_lang.to_owned()).to_string();
    let clear_flag = if clear_after { "true" } else { "false" };

    Ok(format!(
        r#"((entries, targetLang, clearAfter) => {{
{ISOLATED_WORLD_HELPERS_JS}
  try {{
    const state = getTranslateState();
    const pageCheck = checkTranslatablePage(document, window);
    if (!pageCheck.ok) {{
      state.pendingNodes.clear();
      return {{
        ok: false,
        reason: pageCheck.reason || "vault_document_forbidden",
        appliedCount: 0,
        skippedCount: 0,
      }};
    }}
    let appliedCount = 0;
    let skippedCount = 0;
    for (const entry of entries) {{
      if (!entry || typeof entry.id !== "number" || typeof entry.text !== "string") {{
        skippedCount += 1;
        continue;
      }}
      const pending = state.pendingNodes.get(entry.id);
      state.pendingNodes.delete(entry.id);
      const node = pending && pending.ref ? pending.ref.deref() : null;
      if (
        !node ||
        node.isConnected !== true ||
        shouldSkipTextNode(node) ||
        node.nodeValue !== pending.expectedText
      ) {{
        skippedCount += 1;
        continue;
      }}
      if (!state.originals.has(node)) {{
        state.originals.set(node, String(node.nodeValue ?? ""));
      }}
      node.nodeValue = sanitizeDisplayText(entry.text);
      appliedCount += 1;
    }}
    if (clearAfter) {{
      state.pendingNodes.clear();
    }}
    if (appliedCount > 0) {{
      state.isTranslated = true;
      state.targetLang = targetLang;
    }}
    return {{ ok: true, appliedCount, skippedCount }};
  }} catch (_) {{
    try {{
      getTranslateState().pendingNodes.clear();
    }} catch (_2) {{}}
    return {{ ok: false, reason: "apply_failed", appliedCount: 0, skippedCount: 0 }};
  }}
}})({serialized_entries}, {serialized_lang}, {clear_flag})"#
    ))
}

pub fn build_restore_script() -> String {
    format!(
        r#"(() => {{
{ISOLATED_WORLD_HELPERS_JS}
  try {{
    const state = getTranslateState();
    state.pendingNodes.clear();
    const rootNode = document.body || document.documentElement;
    if (!rootNode) {{
      return {{ ok: false, reason: "missing_document", restoredCount: 0 }};
    }}
    const showText = window.NodeFilter?.SHOW_TEXT ?? SHOW_TEXT_FILTER;
    const walker = document.createTreeWalker(rootNode, showText);
    let restoredCount = 0;
    let node;
    while ((node = walker.nextNode())) {{
      if (state.originals.has(node)) {{
        node.nodeValue = String(state.originals.get(node) ?? "");
        state.originals.delete(node);
        restoredCount += 1;
      }}
    }}
    state.isTranslated = false;
    state.targetLang = null;
    return {{ ok: true, restoredCount }};
  }} catch (_) {{
    return {{ ok: false, reason: "restore_failed", restoredCount: 0 }};
  }}
}})()"#
    )
}

pub fn build_clear_pending_script() -> String {
    format!(
        r#"(() => {{
{ISOLATED_WORLD_HELPERS_JS}
  try {{
    const state = getTranslateState();
    state.pendingNodes.clear();
    return {{ ok: true }};
  }} catch (_) {{
    return {{ ok: false }};
  }}
}})()"#
    )
}

#[allow(dead_code)]
pub fn build_status_script() -> String {
    format!(
        r#"(() => {{
{ISOLATED_WORLD_HELPERS_JS}
  try {{
    const state = globalThis[STATE_KEY];
    if (!state || typeof state !== "object") {{
      return {{ ok: true, isTranslated: false, targetLang: null }};
    }}
    return {{
      ok: true,
      isTranslated: Boolean(state.isTranslated),
      targetLang: typeof state.targetLang === "string" ? state.targetLang : null,
    }};
  }} catch (_) {{
    return {{ ok: false, isTranslated: false, targetLang: null }};
  }}
}})()"#
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabTranslateState {
    pub browser_id: i32,
    pub main_frame_id: String,
    pub normalized_url: String,
    pub execution_context_id: Option<i64>,
    pub phase: TranslatePhase,
    pub target_lang: Option<String>,
    pub translated_count: usize,
    pub limit_reached: bool,
}

impl TabTranslateState {
    fn same_page(&self, snap: &PageTranslateTabSnapshot, normalized_url: &str) -> bool {
        self.browser_id == snap.browser_id
            && self.main_frame_id == snap.main_frame_id
            && self.normalized_url == normalized_url
    }

    fn reset_for_page(&mut self, main_frame_id: String, normalized_url: String) {
        self.main_frame_id = main_frame_id;
        self.normalized_url = normalized_url;
        self.execution_context_id = None;
        self.phase = TranslatePhase::Idle;
        self.target_lang = None;
        self.translated_count = 0;
        self.limit_reached = false;
    }
}

/// Thread-safe registry of per-tab translation states and cached Isolated World IDs.
/// Lock acquisitions are microsecond-scoped state transitions only; never held across CDP or AI calls.
#[derive(Default)]
pub struct PageTranslateStateRegistry {
    tabs: Mutex<HashMap<i32, TabTranslateState>>,
}

struct TranslatingResetGuard<'a> {
    registry: &'a PageTranslateStateRegistry,
    browser_id: i32,
    fallback_phase: TranslatePhase,
    fallback_lang: Option<String>,
    fallback_count: usize,
    fallback_limit: bool,
    committed: bool,
}

impl<'a> TranslatingResetGuard<'a> {
    fn commit(
        mut self,
        clear_context: bool,
        phase: TranslatePhase,
        target_lang: Option<String>,
        translated_count: usize,
        limit_reached: bool,
    ) {
        self.committed = true;
        if let Ok(mut guard) = self.registry.tabs.lock() {
            if let Some(entry) = guard.get_mut(&self.browser_id) {
                if clear_context {
                    entry.execution_context_id = None;
                }
                entry.phase = phase;
                entry.target_lang = target_lang;
                entry.translated_count = translated_count;
                entry.limit_reached = limit_reached;
            }
        }
    }
}

impl Drop for TranslatingResetGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Ok(mut guard) = self.registry.tabs.lock() {
            if let Some(entry) = guard.get_mut(&self.browser_id) {
                if entry.phase == TranslatePhase::Translating {
                    entry.phase = self.fallback_phase;
                    entry.target_lang = self.fallback_lang.clone();
                    entry.translated_count = self.fallback_count;
                    entry.limit_reached = self.fallback_limit;
                }
            }
        }
    }
}

impl PageTranslateStateRegistry {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn clear_tab(&self, browser_id: i32) {
        if let Ok(mut guard) = self.tabs.lock() {
            guard.remove(&browser_id);
        }
    }

    pub fn get_snapshot(&self, browser_id: i32) -> Option<TabTranslateState> {
        self.tabs
            .lock()
            .ok()
            .and_then(|guard| guard.get(&browser_id).cloned())
    }

    #[allow(dead_code)]
    pub fn can_restore_on_page(
        &self,
        browser_id: i32,
        main_frame_id: &str,
        url: &str,
        is_off_the_record: bool,
    ) -> bool {
        if is_off_the_record {
            return false;
        }
        let Ok((_, normalized_url)) = validate_translatable_url(url) else {
            return false;
        };
        let Ok(guard) = self.tabs.lock() else {
            return false;
        };
        guard.get(&browser_id).is_some_and(|entry| {
            entry.main_frame_id == main_frame_id
                && entry.normalized_url == normalized_url
                && entry.phase == TranslatePhase::Translated
                && entry.translated_count > 0
                && entry.execution_context_id.is_some()
        })
    }

    #[allow(dead_code)]
    pub fn execute_action<D: PageTranslateCdpDriver>(
        &self,
        action: &PageTranslateAction,
        driver: &D,
    ) -> PageTranslateApiResult {
        match action {
            PageTranslateAction::Translate {
                target_lang,
                tab_id,
            } => self.translate_tab(target_lang, *tab_id, driver),
            PageTranslateAction::Restore { tab_id } => self.restore_tab(*tab_id, driver),
            PageTranslateAction::Status { tab_id } => self.status_tab(*tab_id, driver),
        }
    }

    fn preflight_snapshot<D: PageTranslateCdpDriver>(
        &self,
        tab_id: Option<i32>,
        driver: &D,
    ) -> Result<(PageTranslateTabSnapshot, String, String), PageTranslateApiResult> {
        let Some(snap) = driver.snapshot_main_frame(tab_id) else {
            return Err(PageTranslateApiResult {
                ok: false,
                state: TranslatePhase::Idle,
                target_lang: None,
                translated_count: 0,
                limit_reached: false,
                skipped_count: 0,
                reason: Some("no_active_tab".into()),
            });
        };
        if snap.is_off_the_record {
            return Err(PageTranslateApiResult {
                ok: false,
                state: TranslatePhase::Idle,
                target_lang: None,
                translated_count: 0,
                limit_reached: false,
                skipped_count: 0,
                reason: Some("off_the_record_forbidden".into()),
            });
        }
        if snap.main_frame_id.is_empty() {
            return Err(PageTranslateApiResult {
                ok: false,
                state: TranslatePhase::Idle,
                target_lang: None,
                translated_count: 0,
                limit_reached: false,
                skipped_count: 0,
                reason: Some("missing_main_frame".into()),
            });
        }
        match validate_translatable_url(&snap.main_frame_url) {
            Ok((origin, normalized)) => Ok((snap, origin, normalized)),
            Err(reason) => Err(PageTranslateApiResult {
                ok: false,
                state: TranslatePhase::Idle,
                target_lang: None,
                translated_count: 0,
                limit_reached: false,
                skipped_count: 0,
                reason: Some(reason.into()),
            }),
        }
    }

    #[allow(dead_code)]
    pub fn status_tab<D: PageTranslateCdpDriver>(
        &self,
        tab_id: Option<i32>,
        driver: &D,
    ) -> PageTranslateApiResult {
        let (snap, _, normalized_url) = match self.preflight_snapshot(tab_id, driver) {
            Ok(ok) => ok,
            Err(err) => return err,
        };
        let Ok(mut guard) = self.tabs.lock() else {
            return PageTranslateApiResult {
                ok: false,
                state: TranslatePhase::Idle,
                target_lang: None,
                translated_count: 0,
                limit_reached: false,
                skipped_count: 0,
                reason: Some("state_lock_error".into()),
            };
        };
        if let Some(entry) = guard.get_mut(&snap.browser_id) {
            if entry.same_page(&snap, &normalized_url) {
                return PageTranslateApiResult {
                    ok: true,
                    state: entry.phase,
                    target_lang: entry.target_lang.clone(),
                    translated_count: entry.translated_count,
                    limit_reached: entry.limit_reached,
                    skipped_count: 0,
                    reason: None,
                };
            }
            if entry.phase != TranslatePhase::Translating {
                entry.reset_for_page(snap.main_frame_id, normalized_url);
            }
        }
        PageTranslateApiResult {
            ok: true,
            state: TranslatePhase::Idle,
            target_lang: None,
            translated_count: 0,
            limit_reached: false,
            skipped_count: 0,
            reason: None,
        }
    }

    pub fn restore_tab<D: PageTranslateCdpDriver>(
        &self,
        tab_id: Option<i32>,
        driver: &D,
    ) -> PageTranslateApiResult {
        let (snap, _, normalized_url) = match self.preflight_snapshot(tab_id, driver) {
            Ok(ok) => ok,
            Err(err) => return err,
        };

        let ctx_id = {
            let Ok(mut guard) = self.tabs.lock() else {
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("state_lock_error".into()),
                };
            };
            let Some(entry) = guard.get_mut(&snap.browser_id) else {
                return PageTranslateApiResult {
                    ok: true,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: None,
                };
            };
            if entry.phase == TranslatePhase::Translating {
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Translating,
                    target_lang: entry.target_lang.clone(),
                    translated_count: entry.translated_count,
                    limit_reached: entry.limit_reached,
                    skipped_count: 0,
                    reason: Some("busy".into()),
                };
            }
            if !entry.same_page(&snap, &normalized_url) {
                entry.reset_for_page(snap.main_frame_id, normalized_url);
                return PageTranslateApiResult {
                    ok: true,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: None,
                };
            }
            let Some(cid) = entry.execution_context_id else {
                entry.phase = TranslatePhase::Idle;
                entry.target_lang = None;
                entry.translated_count = 0;
                entry.limit_reached = false;
                return PageTranslateApiResult {
                    ok: true,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: None,
                };
            };
            cid
        };

        // Call Runtime.evaluate on the cached Isolated World ONLY — never call Page.createIsolatedWorld on restore.
        let eval_raw = match driver.cdp_eval_in_world(snap.browser_id, ctx_id, &build_restore_script())
        {
            Some(v) => v,
            None => {
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Translated,
                    target_lang: self
                        .get_snapshot(snap.browser_id)
                        .and_then(|s| s.target_lang),
                    translated_count: self
                        .get_snapshot(snap.browser_id)
                        .map_or(0, |s| s.translated_count),
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("cdp_unavailable".into()),
                };
            }
        };

        match parse_cdp_eval_result(eval_raw) {
            Ok(val) if val.get("ok").and_then(Value::as_bool) == Some(true) => {
                if let Ok(mut guard) = self.tabs.lock() {
                    if let Some(entry) = guard.get_mut(&snap.browser_id) {
                        if entry.same_page(&snap, &normalized_url) {
                            entry.phase = TranslatePhase::Idle;
                            entry.target_lang = None;
                            entry.translated_count = 0;
                            entry.limit_reached = false;
                        }
                    }
                }
                PageTranslateApiResult {
                    ok: true,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: None,
                }
            }
            Err(CdpEvalError::ContextDestroyed) => {
                if let Ok(mut guard) = self.tabs.lock() {
                    if let Some(entry) = guard.get_mut(&snap.browser_id) {
                        entry.execution_context_id = None;
                        entry.phase = TranslatePhase::Idle;
                        entry.target_lang = None;
                        entry.translated_count = 0;
                        entry.limit_reached = false;
                    }
                }
                PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("toctou_page_changed".into()),
                }
            }
            Ok(val) => {
                let reason = val
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("restore_failed")
                    .to_owned();
                let cur = self.get_snapshot(snap.browser_id);
                PageTranslateApiResult {
                    ok: false,
                    state: cur.as_ref().map_or(TranslatePhase::Idle, |s| s.phase),
                    target_lang: cur.as_ref().and_then(|s| s.target_lang.clone()),
                    translated_count: cur.as_ref().map_or(0, |s| s.translated_count),
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some(reason),
                }
            }
            Err(_) => {
                let cur = self.get_snapshot(snap.browser_id);
                PageTranslateApiResult {
                    ok: false,
                    state: cur.as_ref().map_or(TranslatePhase::Idle, |s| s.phase),
                    target_lang: cur.as_ref().and_then(|s| s.target_lang.clone()),
                    translated_count: cur.as_ref().map_or(0, |s| s.translated_count),
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("cdp_eval_failed".into()),
                }
            }
        }
    }

    pub fn translate_tab<D: PageTranslateCdpDriver>(
        &self,
        raw_target_lang: &str,
        tab_id: Option<i32>,
        driver: &D,
    ) -> PageTranslateApiResult {
        let target_lang = match validate_target_lang(raw_target_lang) {
            Ok(lang) => lang,
            Err(_) => {
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("invalid_target_lang".into()),
                };
            }
        };

        let (snap, source_origin, normalized_url) = match self.preflight_snapshot(tab_id, driver) {
            Ok(ok) => ok,
            Err(err) => return err,
        };

        // Acquire registry mutex only to check/claim Translating state and read cached contextId.
        let (cached_context_id, prev_phase, prev_lang, prev_count, prev_limit) = {
            let Ok(mut guard) = self.tabs.lock() else {
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("state_lock_error".into()),
                };
            };
            let entry = guard.entry(snap.browser_id).or_insert_with(|| TabTranslateState {
                browser_id: snap.browser_id,
                main_frame_id: snap.main_frame_id.clone(),
                normalized_url: normalized_url.clone(),
                execution_context_id: None,
                phase: TranslatePhase::Idle,
                target_lang: None,
                translated_count: 0,
                limit_reached: false,
            });
            if entry.phase == TranslatePhase::Translating {
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Translating,
                    target_lang: entry.target_lang.clone(),
                    translated_count: entry.translated_count,
                    limit_reached: entry.limit_reached,
                    skipped_count: 0,
                    reason: Some("busy".into()),
                };
            }
            if !entry.same_page(&snap, &normalized_url) {
                entry.reset_for_page(snap.main_frame_id.clone(), normalized_url.clone());
            }
            let prev_phase = entry.phase;
            let prev_lang = entry.target_lang.clone();
            let prev_count = entry.translated_count;
            let prev_limit = entry.limit_reached;
            let cached_ctx = entry.execution_context_id;
            entry.phase = TranslatePhase::Translating;
            (cached_ctx, prev_phase, prev_lang, prev_count, prev_limit)
        };

        let reset_guard = TranslatingResetGuard {
            registry: self,
            browser_id: snap.browser_id,
            fallback_phase: prev_phase,
            fallback_lang: prev_lang.clone(),
            fallback_count: prev_count,
            fallback_limit: prev_limit,
            committed: false,
        };

        // Create Isolated World ONCE per (browser_id, main_frame_id, normalized_url) session.
        let ctx_id = match cached_context_id {
            Some(cid) => cid,
            None => {
                let Some(cid) = driver.cdp_create_isolated_world(snap.browser_id, &snap.main_frame_id)
                else {
                    reset_guard.commit(true, prev_phase, prev_lang, prev_count, prev_limit);
                    return PageTranslateApiResult {
                        ok: false,
                        state: prev_phase,
                        target_lang: None,
                        translated_count: prev_count,
                        limit_reached: prev_limit,
                        skipped_count: 0,
                        reason: Some("cdp_unavailable".into()),
                    };
                };
                if let Ok(mut guard) = self.tabs.lock() {
                    if let Some(entry) = guard.get_mut(&snap.browser_id) {
                        entry.execution_context_id = Some(cid);
                    }
                }
                cid
            }
        };

        // Step 1: Extract eligible DOM text nodes via Runtime.evaluate in cached Isolated World.
        let extract_raw = match driver.cdp_eval_in_world(snap.browser_id, ctx_id, &build_extract_script())
        {
            Some(v) => v,
            None => {
                reset_guard.commit(false, prev_phase, prev_lang, prev_count, prev_limit);
                return PageTranslateApiResult {
                    ok: false,
                    state: prev_phase,
                    target_lang: None,
                    translated_count: prev_count,
                    limit_reached: prev_limit,
                    skipped_count: 0,
                    reason: Some("cdp_unavailable".into()),
                };
            }
        };

        let extract_val = match parse_cdp_eval_result(extract_raw) {
            Ok(v) => v,
            Err(CdpEvalError::ContextDestroyed) => {
                // Addendum §1.1: NEVER recreate Isolated World when context is destroyed mid-flow.
                reset_guard.commit(true, TranslatePhase::Idle, None, 0, false);
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached: false,
                    skipped_count: 0,
                    reason: Some("toctou_page_changed".into()),
                };
            }
            Err(_) => {
                reset_guard.commit(false, prev_phase, prev_lang, prev_count, prev_limit);
                return PageTranslateApiResult {
                    ok: false,
                    state: prev_phase,
                    target_lang: None,
                    translated_count: prev_count,
                    limit_reached: prev_limit,
                    skipped_count: 0,
                    reason: Some("cdp_eval_failed".into()),
                };
            }
        };

        if extract_val.get("ok").and_then(Value::as_bool) != Some(true) {
            let reason = extract_val
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("policy_denied")
                .to_owned();
            reset_guard.commit(false, prev_phase, prev_lang, prev_count, prev_limit);
            return PageTranslateApiResult {
                ok: false,
                state: prev_phase,
                target_lang: None,
                translated_count: prev_count,
                limit_reached: prev_limit,
                skipped_count: 0,
                reason: Some(reason),
            };
        }

        let limit_reached = extract_val
            .get("limitReached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let Some(raw_items) = extract_val.get("items").and_then(Value::as_array) else {
            reset_guard.commit(false, prev_phase, prev_lang, prev_count, prev_limit);
            return PageTranslateApiResult {
                ok: false,
                state: prev_phase,
                target_lang: None,
                translated_count: prev_count,
                limit_reached: prev_limit,
                skipped_count: 0,
                reason: Some("invalid_extract_payload".into()),
            };
        };

        let mut extracted_nodes: Vec<(usize, String)> =
            Vec::with_capacity(raw_items.len().min(MAX_PAGE_NODES));
        for item in raw_items.iter().take(MAX_PAGE_NODES) {
            let Some(id_u64) = item.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let Ok(id) = usize::try_from(id_u64) else {
                continue;
            };
            let Some(text) = item.get("text").and_then(Value::as_str) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            extracted_nodes.push((id, text.to_owned()));
        }

        if extracted_nodes.is_empty() {
            let _ = driver.cdp_eval_in_world(snap.browser_id, ctx_id, &build_clear_pending_script());
            reset_guard.commit(false, prev_phase, prev_lang.clone(), prev_count, limit_reached);
            return PageTranslateApiResult {
                ok: true,
                state: prev_phase,
                target_lang: if prev_phase == TranslatePhase::Translated {
                    prev_lang
                } else {
                    Some(target_lang.to_owned())
                },
                translated_count: prev_count,
                limit_reached,
                skipped_count: 0,
                reason: None,
            };
        }

        // Step 2: Partition extracted nodes into bounded AI batches.
        let (batches, pre_skipped) = partition_nodes_into_batches(&extracted_nodes);
        if batches.is_empty() {
            let _ = driver.cdp_eval_in_world(snap.browser_id, ctx_id, &build_clear_pending_script());
            reset_guard.commit(false, prev_phase, prev_lang.clone(), prev_count, limit_reached);
            return PageTranslateApiResult {
                ok: true,
                state: prev_phase,
                target_lang: prev_lang,
                translated_count: prev_count,
                limit_reached,
                skipped_count: pre_skipped,
                reason: None,
            };
        }

        let mut expected_pieces: HashMap<usize, usize> = HashMap::new();
        for batch in &batches {
            for &id in &batch.segments {
                *expected_pieces.entry(id).or_insert(0) += 1;
            }
        }
        let mut pending_chunks: HashMap<usize, Vec<String>> = HashMap::new();
        let mut total_applied = 0usize;
        let mut total_skipped = pre_skipped;
        let total_batches = batches.len();

        for (batch_idx, batch) in batches.into_iter().enumerate() {
            if driver.is_cancelled() {
                let _ = driver.cdp_eval_in_world(
                    snap.browser_id,
                    ctx_id,
                    &build_clear_pending_script(),
                );
                let final_phase = if total_applied > 0 {
                    TranslatePhase::Translated
                } else {
                    prev_phase
                };
                let final_lang = if total_applied > 0 {
                    Some(target_lang.to_owned())
                } else {
                    prev_lang
                };
                let final_count = if total_applied > 0 {
                    total_applied
                } else {
                    prev_count
                };
                reset_guard.commit(false, final_phase, final_lang.clone(), final_count, limit_reached);
                return PageTranslateApiResult {
                    ok: false,
                    state: final_phase,
                    target_lang: final_lang,
                    translated_count: final_count,
                    limit_reached,
                    skipped_count: total_skipped,
                    reason: Some("cancelled".into()),
                };
            }

            let req = TranslateBatchRequest {
                target_lang: target_lang.to_owned(),
                source_origin: source_origin.clone(),
                items: batch.texts,
            };

            let resp = match driver.translate_batch(&req) {
                Ok(r) if r.translations.len() == batch.segments.len() => r,
                Ok(_) | Err(_) => {
                    let cancel_hit = driver.is_cancelled();
                    let _ = driver.cdp_eval_in_world(
                        snap.browser_id,
                        ctx_id,
                        &build_clear_pending_script(),
                    );
                    let final_phase = if total_applied > 0 {
                        TranslatePhase::Translated
                    } else {
                        prev_phase
                    };
                    let final_lang = if total_applied > 0 {
                        Some(target_lang.to_owned())
                    } else {
                        prev_lang
                    };
                    let final_count = if total_applied > 0 {
                        total_applied
                    } else {
                        prev_count
                    };
                    reset_guard.commit(false, final_phase, final_lang.clone(), final_count, limit_reached);
                    return PageTranslateApiResult {
                        ok: false,
                        state: final_phase,
                        target_lang: final_lang,
                        translated_count: final_count,
                        limit_reached,
                        skipped_count: total_skipped,
                        reason: Some(if cancel_hit {
                            "cancelled".into()
                        } else {
                            "translation_batch_failed".into()
                        }),
                    };
                }
            };

            // Post-AI TOCTOU gate #1: re-verify host snapshot before touching DOM.
            let Some(post_snap) = driver.snapshot_main_frame(Some(snap.browser_id)) else {
                reset_guard.commit(true, TranslatePhase::Idle, None, 0, false);
                return PageTranslateApiResult {
                    ok: false,
                    state: TranslatePhase::Idle,
                    target_lang: None,
                    translated_count: 0,
                    limit_reached,
                    skipped_count: total_skipped,
                    reason: Some("toctou_page_changed".into()),
                };
            };
            let post_norm = validate_translatable_url(&post_snap.main_frame_url)
                .ok()
                .map(|(_, norm)| norm);
            let same_page_now = !post_snap.is_off_the_record
                && post_snap.browser_id == snap.browser_id
                && post_snap.main_frame_id == snap.main_frame_id
                && post_norm.as_deref() == Some(normalized_url.as_str());
            if !same_page_now {
                let page_navigated = post_snap.main_frame_id != snap.main_frame_id
                    || post_norm.as_deref() != Some(normalized_url.as_str());
                if !page_navigated {
                    let _ = driver.cdp_eval_in_world(
                        snap.browser_id,
                        ctx_id,
                        &build_clear_pending_script(),
                    );
                }
                let final_phase = if !page_navigated && (total_applied > 0 || prev_phase == TranslatePhase::Translated) {
                    TranslatePhase::Translated
                } else {
                    TranslatePhase::Idle
                };
                let final_lang = if final_phase == TranslatePhase::Translated {
                    if total_applied > 0 {
                        Some(target_lang.to_owned())
                    } else {
                        prev_lang
                    }
                } else {
                    None
                };
                let final_count = if final_phase == TranslatePhase::Translated {
                    if total_applied > 0 {
                        total_applied
                    } else {
                        prev_count
                    }
                } else {
                    0
                };
                reset_guard.commit(page_navigated, final_phase, final_lang.clone(), final_count, limit_reached);
                return PageTranslateApiResult {
                    ok: false,
                    state: final_phase,
                    target_lang: final_lang,
                    translated_count: final_count,
                    limit_reached,
                    skipped_count: total_skipped,
                    reason: Some("toctou_page_changed".into()),
                };
            }

            // Reassemble split oversized text node segments ACROSS batches so long nodes are
            // applied losslessly in one shot only after all pieces have completed translation.
            let mut assembled: Vec<(usize, String)> = Vec::new();
            for (&node_id, piece_text) in batch.segments.iter().zip(resp.translations.iter()) {
                let expected_total = expected_pieces.get(&node_id).copied().unwrap_or(1);
                if expected_total <= 1 {
                    assembled.push((node_id, piece_text.clone()));
                } else {
                    let parts = pending_chunks.entry(node_id).or_default();
                    parts.push(piece_text.clone());
                    if parts.len() == expected_total {
                        if let Some(done_parts) = pending_chunks.remove(&node_id) {
                            assembled.push((node_id, done_parts.concat()));
                        }
                    }
                }
            }
            let clear_after = batch_idx + 1 == total_batches;
            if assembled.is_empty() {
                if clear_after {
                    let _ = driver.cdp_eval_in_world(
                        snap.browser_id,
                        ctx_id,
                        &build_clear_pending_script(),
                    );
                }
                continue;
            }
            let apply_pairs: Vec<(usize, &str)> = assembled
                .iter()
                .map(|(id, text)| (*id, text.as_str()))
                .collect();
            let apply_script = match build_apply_script(&apply_pairs, target_lang, clear_after) {
                Ok(s) => s,
                Err(_) => {
                    let _ = driver.cdp_eval_in_world(
                        snap.browser_id,
                        ctx_id,
                        &build_clear_pending_script(),
                    );
                    let final_phase = if total_applied > 0 {
                        TranslatePhase::Translated
                    } else {
                        prev_phase
                    };
                    let final_lang = if total_applied > 0 {
                        Some(target_lang.to_owned())
                    } else {
                        prev_lang
                    };
                    let final_count = if total_applied > 0 {
                        total_applied
                    } else {
                        prev_count
                    };
                    reset_guard.commit(false, final_phase, final_lang.clone(), final_count, limit_reached);
                    return PageTranslateApiResult {
                        ok: false,
                        state: final_phase,
                        target_lang: final_lang,
                        translated_count: final_count,
                        limit_reached,
                        skipped_count: total_skipped,
                        reason: Some("apply_script_error".into()),
                    };
                }
            };

            let apply_raw = match driver.cdp_eval_in_world(snap.browser_id, ctx_id, &apply_script) {
                Some(v) => v,
                None => {
                    let final_phase = if total_applied > 0 {
                        TranslatePhase::Translated
                    } else {
                        prev_phase
                    };
                    let final_lang = if total_applied > 0 {
                        Some(target_lang.to_owned())
                    } else {
                        prev_lang
                    };
                    let final_count = if total_applied > 0 {
                        total_applied
                    } else {
                        prev_count
                    };
                    reset_guard.commit(false, final_phase, final_lang.clone(), final_count, limit_reached);
                    return PageTranslateApiResult {
                        ok: false,
                        state: final_phase,
                        target_lang: final_lang,
                        translated_count: final_count,
                        limit_reached,
                        skipped_count: total_skipped,
                        reason: Some("cdp_unavailable".into()),
                    };
                }
            };

            let apply_val = match parse_cdp_eval_result(apply_raw) {
                Ok(v) => v,
                Err(CdpEvalError::ContextDestroyed) => {
                    // Addendum §1.1: Do NOT recreate Isolated World; fail closed immediately.
                    reset_guard.commit(true, TranslatePhase::Idle, None, 0, false);
                    return PageTranslateApiResult {
                        ok: false,
                        state: TranslatePhase::Idle,
                        target_lang: None,
                        translated_count: 0,
                        limit_reached,
                        skipped_count: total_skipped,
                        reason: Some("toctou_page_changed".into()),
                    };
                }
                Err(_) => {
                    let _ = driver.cdp_eval_in_world(
                        snap.browser_id,
                        ctx_id,
                        &build_clear_pending_script(),
                    );
                    let final_phase = if total_applied > 0 {
                        TranslatePhase::Translated
                    } else {
                        prev_phase
                    };
                    let final_lang = if total_applied > 0 {
                        Some(target_lang.to_owned())
                    } else {
                        prev_lang
                    };
                    let final_count = if total_applied > 0 {
                        total_applied
                    } else {
                        prev_count
                    };
                    reset_guard.commit(false, final_phase, final_lang.clone(), final_count, limit_reached);
                    return PageTranslateApiResult {
                        ok: false,
                        state: final_phase,
                        target_lang: final_lang,
                        translated_count: final_count,
                        limit_reached,
                        skipped_count: total_skipped,
                        reason: Some("cdp_eval_failed".into()),
                    };
                }
            };

            if apply_val.get("ok").and_then(Value::as_bool) != Some(true) {
                let reason = apply_val
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("toctou_page_changed")
                    .to_owned();
                let final_phase = if total_applied > 0 || prev_phase == TranslatePhase::Translated {
                    TranslatePhase::Translated
                } else {
                    TranslatePhase::Idle
                };
                let final_lang = if total_applied > 0 {
                    Some(target_lang.to_owned())
                } else if final_phase == TranslatePhase::Translated {
                    prev_lang
                } else {
                    None
                };
                let final_count = if total_applied > 0 {
                    total_applied
                } else {
                    prev_count
                };
                reset_guard.commit(false, final_phase, final_lang.clone(), final_count, limit_reached);
                return PageTranslateApiResult {
                    ok: false,
                    state: final_phase,
                    target_lang: final_lang,
                    translated_count: final_count,
                    limit_reached,
                    skipped_count: total_skipped,
                    reason: Some(reason),
                };
            }

            let applied = apply_val
                .get("appliedCount")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            let skipped = apply_val
                .get("skippedCount")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            total_applied = total_applied.saturating_add(applied);
            total_skipped = total_skipped.saturating_add(skipped);
        }

        let final_phase = if total_applied > 0 || prev_phase == TranslatePhase::Translated {
            TranslatePhase::Translated
        } else {
            TranslatePhase::Idle
        };
        let final_lang = if total_applied > 0 {
            Some(target_lang.to_owned())
        } else if final_phase == TranslatePhase::Translated {
            prev_lang
        } else {
            Some(target_lang.to_owned())
        };
        let final_count = if total_applied > 0 {
            total_applied
        } else {
            prev_count
        };

        reset_guard.commit(
            false,
            final_phase,
            final_lang.clone(),
            final_count,
            limit_reached,
        );
        PageTranslateApiResult {
            ok: true,
            state: final_phase,
            target_lang: final_lang,
            translated_count: final_count,
            limit_reached,
            skipped_count: total_skipped,
            reason: None,
        }
    }
}

struct NodeBatch {
    segments: Vec<usize>, // nodeId corresponding to each item in `texts`
    texts: Vec<String>,
}

fn split_chunks_by_chars(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start_byte = 0usize;
    let mut count = 0usize;
    for (idx, _) in text.char_indices() {
        if count == max_chars {
            chunks.push(text[start_byte..idx].to_owned());
            start_byte = idx;
            count = 0;
        }
        count += 1;
    }
    if start_byte < text.len() {
        chunks.push(text[start_byte..].to_owned());
    }
    chunks
}

fn partition_nodes_into_batches(nodes: &[(usize, String)]) -> (Vec<NodeBatch>, usize) {
    let mut batches = Vec::new();
    let mut cur_segments = Vec::new();
    let mut cur_texts = Vec::new();
    let mut cur_chars = 0usize;
    let mut skipped = 0usize;

    for (node_id, text) in nodes {
        let char_len = text.chars().count();
        if char_len <= MAX_BATCH_CHARS {
            let would_exceed_nodes = cur_texts.len() >= MAX_BATCH_NODES;
            let would_exceed_chars =
                !cur_texts.is_empty() && cur_chars.saturating_add(char_len) > MAX_BATCH_CHARS;
            if would_exceed_nodes || would_exceed_chars {
                batches.push(NodeBatch {
                    segments: cur_segments,
                    texts: cur_texts,
                });
                cur_segments = Vec::new();
                cur_texts = Vec::new();
                cur_chars = 0;
            }
            cur_segments.push(*node_id);
            cur_texts.push(text.clone());
            cur_chars = cur_chars.saturating_add(char_len);
        } else {
            let pieces = split_chunks_by_chars(text, MAX_BATCH_CHARS);
            if pieces.is_empty() || pieces.len() > MAX_BATCH_NODES {
                skipped = skipped.saturating_add(1);
                continue;
            }
            if !cur_texts.is_empty() {
                batches.push(NodeBatch {
                    segments: cur_segments,
                    texts: cur_texts,
                });
                cur_segments = Vec::new();
                cur_texts = Vec::new();
                cur_chars = 0;
            }
            for piece in pieces {
                let piece_len = piece.chars().count();
                if !cur_texts.is_empty()
                    && (cur_texts.len() >= MAX_BATCH_NODES
                        || cur_chars.saturating_add(piece_len) > MAX_BATCH_CHARS)
                {
                    batches.push(NodeBatch {
                        segments: cur_segments,
                        texts: cur_texts,
                    });
                    cur_segments = Vec::new();
                    cur_texts = Vec::new();
                    cur_chars = 0;
                }
                cur_segments.push(*node_id);
                cur_texts.push(piece);
                cur_chars = cur_chars.saturating_add(piece_len);
            }
            if !cur_texts.is_empty() {
                batches.push(NodeBatch {
                    segments: cur_segments,
                    texts: cur_texts,
                });
                cur_segments = Vec::new();
                cur_texts = Vec::new();
                cur_chars = 0;
            }
        }
    }

    if !cur_texts.is_empty() {
        batches.push(NodeBatch {
            segments: cur_segments,
            texts: cur_texts,
        });
    }
    (batches, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    #[derive(Clone)]
    struct MockNode {
        id: usize,
        text: String,
        original: Option<String>,
        is_connected: bool,
        skip: bool,
    }

    struct MockCdpDomDriver {
        snapshot_queue: RefCell<Vec<Option<PageTranslateTabSnapshot>>>,
        default_snapshot: RefCell<Option<PageTranslateTabSnapshot>>,
        world_counter: Cell<i64>,
        created_worlds: RefCell<Vec<(i32, String)>>,
        eval_calls: RefCell<Vec<(i32, i64, String)>>,
        next_context_destroyed_on_apply: Cell<bool>,
        vault_injected_before_apply: Cell<bool>,
        mutate_node_id_before_apply: Cell<Option<(usize, String)>>,
        fail_batch_number: Cell<Option<usize>>,
        batch_calls: Cell<usize>,
        cancelled: Cell<bool>,
        dom_nodes: RefCell<Vec<MockNode>>,
        pending: RefCell<BTreeMap<usize, String>>,
    }

    impl MockCdpDomDriver {
        fn new(url: &str, is_otr: bool, texts: Vec<(&str, bool)>) -> Self {
            let nodes = texts
                .into_iter()
                .enumerate()
                .map(|(id, (text, skip))| MockNode {
                    id,
                    text: text.to_owned(),
                    original: None,
                    is_connected: true,
                    skip,
                })
                .collect();
            Self {
                snapshot_queue: RefCell::new(Vec::new()),
                default_snapshot: RefCell::new(Some(PageTranslateTabSnapshot {
                    browser_id: 101,
                    main_frame_id: "FRAME-MAIN".into(),
                    main_frame_url: url.into(),
                    is_off_the_record: is_otr,
                })),
                world_counter: Cell::new(40),
                created_worlds: RefCell::new(Vec::new()),
                eval_calls: RefCell::new(Vec::new()),
                next_context_destroyed_on_apply: Cell::new(false),
                vault_injected_before_apply: Cell::new(false),
                mutate_node_id_before_apply: Cell::new(None),
                fail_batch_number: Cell::new(None),
                batch_calls: Cell::new(0),
                cancelled: Cell::new(false),
                dom_nodes: RefCell::new(nodes),
                pending: RefCell::new(BTreeMap::new()),
            }
        }
    }

    impl PageTranslateCdpDriver for MockCdpDomDriver {
        fn snapshot_main_frame(&self, _tab_id: Option<i32>) -> Option<PageTranslateTabSnapshot> {
            let mut q = self.snapshot_queue.borrow_mut();
            if !q.is_empty() {
                q.remove(0)
            } else {
                self.default_snapshot.borrow().clone()
            }
        }

        fn cdp_create_isolated_world(&self, browser_id: i32, frame_id: &str) -> Option<i64> {
            self.created_worlds
                .borrow_mut()
                .push((browser_id, frame_id.to_owned()));
            let next = self.world_counter.get() + 1;
            self.world_counter.set(next);
            Some(next)
        }

        fn cdp_eval_in_world(
            &self,
            browser_id: i32,
            context_id: i64,
            expr: &str,
        ) -> Option<Value> {
            self.eval_calls
                .borrow_mut()
                .push((browser_id, context_id, expr.to_owned()));

            if expr.contains("state.pendingNodes.clear();\n    const showText") {
                // extract script
                let mut pending = self.pending.borrow_mut();
                pending.clear();
                let mut items = Vec::new();
                for node in self.dom_nodes.borrow().iter() {
                    if node.skip || node.text.trim().is_empty() {
                        continue;
                    }
                    let id = items.len();
                    let source_text = node.original.as_ref().unwrap_or(&node.text).clone();
                    pending.insert(id, node.text.clone());
                    items.push(json!({ "id": id, "text": source_text }));
                }
                return Some(json!({
                    "result": {
                        "value": {
                            "ok": true,
                            "origin": "https://example.com",
                            "limitReached": false,
                            "items": items
                        }
                    }
                }));
            }

            if expr.contains("((entries, targetLang, clearAfter) =>") {
                if self.next_context_destroyed_on_apply.replace(false) {
                    return Some(json!({
                        "error": {
                            "code": -32000,
                            "message": "Cannot find context with specified id"
                        }
                    }));
                }
                if self.vault_injected_before_apply.get() {
                    self.pending.borrow_mut().clear();
                    return Some(json!({
                        "result": {
                            "value": {
                                "ok": false,
                                "reason": "vault_document_forbidden",
                                "appliedCount": 0,
                                "skippedCount": 0
                            }
                        }
                    }));
                }
                if let Some((mut_id, new_val)) = self.mutate_node_id_before_apply.take() {
                    if let Some(node) = self.dom_nodes.borrow_mut().iter_mut().find(|n| n.id == mut_id) {
                        node.text = new_val;
                    }
                }
                let start = expr.rfind("})(").unwrap() + 3;
                let end = expr.rfind(')').unwrap();
                let args_slice = &expr[start..end];
                let json_args: Value = serde_json::from_str(&format!("[{args_slice}]")).unwrap();
                let entries = json_args[0].as_array().unwrap();
                let clear_after = json_args[2].as_bool().unwrap();
                let mut applied = 0usize;
                let mut skipped = 0usize;
                let mut pending = self.pending.borrow_mut();
                let mut dom = self.dom_nodes.borrow_mut();
                for entry in entries {
                    let id = entry["id"].as_u64().unwrap() as usize;
                    let translated = entry["text"].as_str().unwrap();
                    let expected = pending.remove(&id);
                    let mut iter = dom.iter_mut().filter(|n| !n.skip && !n.text.trim().is_empty());
                    if let (Some(exp), Some(node)) = (expected, iter.nth(id)) {
                        if !node.is_connected || node.skip || node.text != exp {
                            skipped += 1;
                            continue;
                        }
                        if node.original.is_none() {
                            node.original = Some(node.text.clone());
                        }
                        node.text = sanitize_display_text(translated);
                        applied += 1;
                    } else {
                        skipped += 1;
                    }
                }
                if clear_after {
                    pending.clear();
                }
                return Some(json!({
                    "result": {
                        "value": {
                            "ok": true,
                            "appliedCount": applied,
                            "skippedCount": skipped
                        }
                    }
                }));
            }

            if expr.contains("state.originals.delete(node);") {
                self.pending.borrow_mut().clear();
                let mut restored = 0usize;
                for node in self.dom_nodes.borrow_mut().iter_mut() {
                    if let Some(orig) = node.original.take() {
                        node.text = orig;
                        restored += 1;
                    }
                }
                return Some(json!({
                    "result": {
                        "value": {
                            "ok": true,
                            "restoredCount": restored
                        }
                    }
                }));
            }

            if expr.contains("state.pendingNodes.clear();") {
                self.pending.borrow_mut().clear();
                return Some(json!({ "result": { "value": { "ok": true } } }));
            }

            None
        }

        fn translate_batch(
            &self,
            req: &TranslateBatchRequest,
        ) -> Result<TranslateBatchResponse, String> {
            let n = self.batch_calls.get() + 1;
            self.batch_calls.set(n);
            if self.fail_batch_number.get() == Some(n) {
                return Err("batch_failed".into());
            }
            let translations = req
                .items
                .iter()
                .map(|t| format!("[{}]\u{202E}{t}\u{0007}", req.target_lang))
                .collect();
            Ok(TranslateBatchResponse {
                target_lang: req.target_lang.clone(),
                translations,
            })
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled.get()
        }
    }

    #[test]
    fn cdp_payloads_and_request_parser_enforce_security_contracts() {
        let world_payload = build_cdp_create_isolated_world_payload(7, "F-MAIN");
        assert_eq!(world_payload["method"], "Page.createIsolatedWorld");
        assert_eq!(world_payload["params"]["frameId"], "F-MAIN");
        assert_eq!(world_payload["params"]["worldName"], "naru_page_translate");
        assert_eq!(world_payload["params"]["grantUniveralAccess"], false);

        let eval_payload = build_cdp_eval_in_world_payload(8, 42, "1+1");
        assert_eq!(eval_payload["method"], "Runtime.evaluate");
        assert_eq!(eval_payload["params"]["contextId"], 42);
        assert_eq!(eval_payload["params"]["returnByValue"], true);
        assert_eq!(eval_payload["params"]["awaitPromise"], false);
        assert_eq!(eval_payload["params"]["userGesture"], false);
        assert_eq!(eval_payload["params"]["disableBreaks"], true);
        assert_eq!(eval_payload["params"]["silent"], true);
        assert_eq!(CDP_EVAL_TIMEOUT, Duration::from_secs(5));

        assert_eq!(
            parse_page_translate_request(br#"{"action":"translate","target_lang":"ko","tab_id":3}"#).unwrap(),
            PageTranslateAction::Translate {
                target_lang: "ko".into(),
                tab_id: Some(3)
            }
        );
        assert!(parse_page_translate_request(br#"{"action":"translate","target_lang":"xx"}"#).is_err());
        assert!(parse_page_translate_request(br#"{"action":"translate","target_lang":"ko","extra":1}"#).is_err());
        assert!(parse_page_translate_request(br#"{"action":"restore","target_lang":"ko"}"#).is_err());
        let oversized = vec![b' '; MAX_PAGE_TRANSLATE_BODY_BYTES + 1];
        assert!(parse_page_translate_request(&oversized).is_err());
    }

    #[test]
    fn blocks_otr_naru_api_localhost_and_non_web_schemes() {
        let reg = PageTranslateStateRegistry::new();

        let otr = MockCdpDomDriver::new("https://example.com/news", true, vec![("Hello", false)]);
        let res = reg.translate_tab("ko", None, &otr);
        assert!(!res.ok);
        assert_eq!(res.reason.as_deref(), Some("off_the_record_forbidden"));
        assert!(otr.created_worlds.borrow().is_empty());

        for bad_url in [
            "https://naru-api.localhost/vault.html",
            "https://sub.naru-api.localhost/panel",
            "chrome-extension://abcdef/sidepanel.html",
            "file:///C:/secret.html",
            "about:blank",
        ] {
            let drv = MockCdpDomDriver::new(bad_url, false, vec![("Secret", false)]);
            let r = reg.translate_tab("ko", None, &drv);
            assert!(!r.ok, "expected failure for {bad_url}");
            assert!(drv.created_worlds.borrow().is_empty());
        }
    }

    #[test]
    fn caches_isolated_world_across_retranslate_and_restore_and_never_recreates_on_context_loss() {
        let reg = PageTranslateStateRegistry::new();
        let drv = MockCdpDomDriver::new(
            "https://example.com/article",
            false,
            vec![("Hello", false), ("World", false), ("var x = 1;", true)],
        );

        // 1. Translate -> ko (creates Isolated World ONCE)
        let r1 = reg.translate_tab("ko", None, &drv);
        assert!(r1.ok);
        assert_eq!(r1.state, TranslatePhase::Translated);
        assert_eq!(r1.translated_count, 2);
        assert_eq!(drv.created_worlds.borrow().len(), 1);
        assert_eq!(drv.dom_nodes.borrow()[0].text, "[ko]Hello");
        assert_eq!(drv.dom_nodes.borrow()[1].text, "[ko]World");
        assert_eq!(drv.dom_nodes.borrow()[2].text, "var x = 1;");

        // 2. Re-translate -> ja (reuses cached Isolated World & preserves original English!)
        let r2 = reg.translate_tab("ja", None, &drv);
        assert!(r2.ok);
        assert_eq!(r2.translated_count, 2);
        assert_eq!(drv.created_worlds.borrow().len(), 1);
        assert_eq!(drv.dom_nodes.borrow()[0].text, "[ja]Hello");
        assert_eq!(drv.dom_nodes.borrow()[1].text, "[ja]World");

        // 3. Restore -> original English 100% restored, still NO second createIsolatedWorld!
        let r3 = reg.restore_tab(None, &drv);
        assert!(r3.ok);
        assert_eq!(r3.state, TranslatePhase::Idle);
        assert_eq!(drv.created_worlds.borrow().len(), 1);
        assert_eq!(drv.dom_nodes.borrow()[0].text, "Hello");
        assert_eq!(drv.dom_nodes.borrow()[1].text, "World");

        // 4. Context invalidation mid-flight ("Cannot find context with specified id") ->
        //    MUST abort with toctou_page_changed and NEVER recreate Isolated World!
        let drv2 = MockCdpDomDriver::new("https://example.org/a", false, vec![("Alpha", false)]);
        drv2.next_context_destroyed_on_apply.set(true);
        let r4 = reg.translate_tab("ko", None, &drv2);
        assert!(!r4.ok);
        assert_eq!(r4.reason.as_deref(), Some("toctou_page_changed"));
        assert_eq!(drv2.created_worlds.borrow().len(), 1);
        assert_eq!(drv2.dom_nodes.borrow()[0].text, "Alpha");
    }

    #[test]
    fn guards_against_spa_in_place_mutation_and_batch2_toctou_navigation() {
        let reg = PageTranslateStateRegistry::new();

        // 1. SPA mutates node #0 in-place while AI request is running -> skipped!
        let drv_spa = MockCdpDomDriver::new(
            "https://spa.example.com/chat",
            false,
            vec![("Old message", false), ("Static header", false)],
        );
        drv_spa
            .mutate_node_id_before_apply
            .set(Some((0, "Live incoming message".to_owned())));
        let r_spa = reg.translate_tab("ko", None, &drv_spa);
        assert!(r_spa.ok);
        assert_eq!(r_spa.translated_count, 1);
        assert_eq!(r_spa.skipped_count, 1);
        assert_eq!(drv_spa.dom_nodes.borrow()[0].text, "Live incoming message");
        assert_eq!(drv_spa.dom_nodes.borrow()[1].text, "[ko]Static header");

        // 2. Batch #1 succeeds (40 nodes), then SPA navigates before Batch #2 apply -> toctou_page_changed
        let mut many: Vec<(&str, bool)> = Vec::new();
        for _ in 0..45 {
            many.push(("Paragraph", false));
        }
        let drv_nav = MockCdpDomDriver::new("https://news.example.com/1", false, many);
        // Snapshot sequence:
        // 0: preflight (page 1)
        // 1: post-AI batch 1 (page 1 -> OK, applies 40 nodes)
        // 2: post-AI batch 2 (page 2 -> MISMATCH!)
        let snap1 = PageTranslateTabSnapshot {
            browser_id: 101,
            main_frame_id: "FRAME-MAIN".into(),
            main_frame_url: "https://news.example.com/1".into(),
            is_off_the_record: false,
        };
        let snap2 = PageTranslateTabSnapshot {
            browser_id: 101,
            main_frame_id: "FRAME-MAIN".into(),
            main_frame_url: "https://news.example.com/2".into(),
            is_off_the_record: false,
        };
        *drv_nav.snapshot_queue.borrow_mut() = vec![Some(snap1.clone()), Some(snap1), Some(snap2)];
        let r_nav = reg.translate_tab("ko", None, &drv_nav);
        assert!(!r_nav.ok);
        assert_eq!(r_nav.reason.as_deref(), Some("toctou_page_changed"));
        assert_eq!(drv_nav.dom_nodes.borrow()[0].text, "[ko]Paragraph");
        assert_eq!(drv_nav.dom_nodes.borrow()[40].text, "Paragraph");

        // 3. Batch #1 succeeds (40 nodes), Batch #2 fails -> partial state remains restorable
        let mut many2: Vec<(&str, bool)> = Vec::new();
        for _ in 0..45 {
            many2.push(("Line", false));
        }
        let drv_partial = MockCdpDomDriver::new("https://docs.example.com/guide", false, many2);
        drv_partial.fail_batch_number.set(Some(2));
        let r_partial = reg.translate_tab("ko", None, &drv_partial);
        assert!(!r_partial.ok);
        assert_eq!(r_partial.state, TranslatePhase::Translated);
        assert_eq!(r_partial.translated_count, 40);
        assert!(reg.can_restore_on_page(101, "FRAME-MAIN", "https://docs.example.com/guide", false));
        let r_restore = reg.restore_tab(None, &drv_partial);
        assert!(r_restore.ok);
        assert_eq!(drv_partial.dom_nodes.borrow()[0].text, "Line");

        // 4. [data-naru-vault] injected before apply -> vault_document_forbidden
        let drv_vault = MockCdpDomDriver::new("https://example.net/", false, vec![("Text", false)]);
        drv_vault.vault_injected_before_apply.set(true);
        let r_vault = reg.translate_tab("ko", None, &drv_vault);
        assert!(!r_vault.ok);
        assert_eq!(r_vault.reason.as_deref(), Some("vault_document_forbidden"));
        assert_eq!(drv_vault.dom_nodes.borrow()[0].text, "Text");
    }

    #[test]
    fn executes_status_translate_restore_cycle_serializes_dto_and_splits_oversized_node() {
        let reg = PageTranslateStateRegistry::new();
        let oversized_text = "A".repeat(MAX_BATCH_CHARS + 500);
        let drv = MockCdpDomDriver::new(
            "https://long.example.com/essay#part1",
            false,
            vec![(&oversized_text, false)],
        );

        assert!(is_page_translatable_for_menu("https://long.example.com/essay", false));
        assert!(!is_page_translatable_for_menu("https://long.example.com/essay", true));
        assert!(!is_page_translatable_for_menu("https://naru-api.localhost/", false));
        assert!(build_status_script().contains("isTranslated"));

        let s0 = reg.execute_action(&PageTranslateAction::Status { tab_id: None }, &drv);
        assert!(s0.ok);
        assert_eq!(s0.state, TranslatePhase::Idle);

        let t1 = reg.execute_action(
            &PageTranslateAction::Translate {
                target_lang: "en".into(),
                tab_id: None,
            },
            &drv,
        );
        assert!(t1.ok);
        assert_eq!(t1.state, TranslatePhase::Translated);
        assert_eq!(t1.translated_count, 1);
        let dto = t1.to_json_value();
        assert_eq!(dto["ok"], true);
        assert_eq!(dto["state"], "translated");
        assert_eq!(dto["targetLang"], "en");
        assert_eq!(dto["translatedCount"], 1);

        let s1 = reg.execute_action(&PageTranslateAction::Status { tab_id: None }, &drv);
        assert!(s1.ok);
        assert_eq!(s1.state, TranslatePhase::Translated);

        let r1 = reg.execute_action(&PageTranslateAction::Restore { tab_id: None }, &drv);
        assert!(r1.ok);
        assert_eq!(r1.state, TranslatePhase::Idle);
        assert_eq!(drv.dom_nodes.borrow()[0].text, oversized_text);

        reg.clear_tab(101);
        assert!(reg.get_snapshot(101).is_none());
    }

    #[test]
    fn splits_long_node_losslessly_across_multiple_batches_and_preserves_order() {
        let reg = PageTranslateStateRegistry::new();
        let part_a = "A".repeat(MAX_BATCH_CHARS);
        let part_b = "B".repeat(500);
        let long_text = format!("{part_a}{part_b}");
        let drv = MockCdpDomDriver::new(
            "https://docs.example.com/long",
            false,
            vec![(&long_text, false)],
        );

        let res = reg.translate_tab("en", None, &drv);
        assert!(res.ok, "expected ok, got reason={:?}", res.reason);
        assert_eq!(res.state, TranslatePhase::Translated);
        assert_eq!(res.translated_count, 1);
        assert!(drv.batch_calls.get() >= 2);
        assert_eq!(
            drv.dom_nodes.borrow()[0].text,
            format!("[en]{part_a}[en]{part_b}")
        );

        let restored = reg.restore_tab(None, &drv);
        assert!(restored.ok);
        assert_eq!(drv.dom_nodes.borrow()[0].text, long_text);
    }

    #[test]
    fn aborts_translation_cleanly_when_driver_is_cancelled() {
        let reg = PageTranslateStateRegistry::new();
        let drv = MockCdpDomDriver::new(
            "https://docs.example.com/cancel",
            false,
            vec![("Hello world", false)],
        );
        drv.cancelled.set(true);

        let res = reg.translate_tab("ko", None, &drv);
        assert!(!res.ok);
        assert_eq!(res.reason.as_deref(), Some("cancelled"));
        assert_eq!(res.state, TranslatePhase::Idle);
        assert_eq!(drv.batch_calls.get(), 0);
        assert_eq!(drv.dom_nodes.borrow()[0].text, "Hello world");
    }
}
