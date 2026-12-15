//! User-triggered, bounded visible-page extraction. This module performs no I/O.
//! The host must bind the callback to its tab ID, navigation generation and URL,
//! discard stale responses, and execute the script only after an explicit click.
use serde::{Deserialize, Serialize};

pub const MAX_TEXT_CHARS: usize = 24_000;
const MAX_TITLE_CHARS: usize = 200;
const MAX_URL_BYTES: usize = 8_192;
const MAX_CALLBACK_BYTES: usize = 512 * 1024;

/// What an attachment holds: the visible text of a tab ([`EXTRACTION_SCRIPT`]),
/// the text the user selected in it ([`SELECTION_SCRIPT`]), or a file the
/// user uploaded: its text or an image (docs/CEF_C11_FILES.md).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    #[default]
    Page,
    Selection,
    File,
    Image,
}

impl ContextKind {
    /// Read from a tab, as opposed to uploaded.
    pub fn from_tab(self) -> bool {
        matches!(self, Self::Page | Self::Selection)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PageSnapshot {
    pub title: String,
    pub url: String,
    pub text: String,
    pub truncated: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireSnapshot {
    title: String,
    url: String,
    text: String,
    truncated: bool,
}

pub(crate) fn excluded_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Attached text as it is kept: `\n` line ends, and no control or
/// bidirectional override character other than line feed and tab.
pub(crate) fn clean_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !excluded_control(*c))
        .collect()
}

/// Wry's callback serializes the JavaScript return value. EXTRACTION_SCRIPT
/// returns JSON.stringify(...), so exactly one outer JSON string is required.
/// Reject direct objects, nested string wrappers, unknown fields and excess size.
pub fn parse_snapshot(raw: &str) -> Result<PageSnapshot, String> {
    if raw.len() > MAX_CALLBACK_BYTES {
        return Err("페이지 본문 응답이 크기 상한을 넘었습니다.".into());
    }
    let inner: String = serde_json::from_str(raw)
        .map_err(|_| "페이지 본문 응답의 외부 JSON 문자열이 올바르지 않습니다.")?;
    let wire: WireSnapshot = serde_json::from_str(&inner)
        .map_err(|_| "페이지 본문 응답의 필드 또는 JSON 형식이 올바르지 않습니다.")?;
    if wire.title.chars().count() > MAX_TITLE_CHARS {
        return Err("페이지 제목이 200자 상한을 넘었습니다.".into());
    }
    if wire.url.len() > MAX_URL_BYTES {
        return Err("페이지 주소가 8192바이트 상한을 넘었습니다.".into());
    }
    if wire.text.chars().count() > MAX_TEXT_CHARS {
        return Err("페이지 본문이 24000자 상한을 넘었습니다.".into());
    }
    if wire
        .url
        .chars()
        .any(|c| excluded_control(c) || c.is_whitespace())
    {
        return Err("페이지 주소에 공백 또는 제어 문자가 있습니다.".into());
    }
    let parsed = url::Url::parse(&wire.url).map_err(|_| "페이지 주소가 올바르지 않습니다.")?;
    if !matches!(parsed.scheme(), "http" | "https") && parsed.as_str() != "about:blank" {
        return Err("본문을 읽을 수 없는 페이지 주소 형식입니다.".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("페이지 주소에 로그인 정보가 포함되어 있습니다.".into());
    }
    let canonical_url = parsed.to_string();
    if canonical_url.len() > MAX_URL_BYTES {
        return Err("정규화된 페이지 주소가 크기 상한을 넘었습니다.".into());
    }
    let title = wire
        .title
        .chars()
        .filter(|c| !excluded_control(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = clean_text(&wire.text);
    Ok(PageSnapshot {
        title,
        url: canonical_url,
        text,
        truncated: wire.truncated,
    })
}

/// Returns a JSON string, never posts IPC or accesses storage, frames or tabs.
/// Limits: 24k Unicode scalars, 20k text nodes, 50ms traversal, 128 ancestors.
pub const EXTRACTION_SCRIPT: &str = r#"(() => {
  'use strict';
  const MAX_CHARS = 24000, MAX_NODES = 20000, MAX_DEPTH = 128;
  const deadline = performance.now() + 50;
  const excludedTags = new Set(['SCRIPT','STYLE','TEMPLATE','NOSCRIPT','SVG','IFRAME','OBJECT','EMBED','FORM','INPUT','TEXTAREA','SELECT','OPTION']);
  const cache = new WeakMap();
  let truncated = false, count = 0, used = 0;
  const chunks = [];
  const clean = value => value.replace(/\r\n?/g, '\n').replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/gu, '');
  function take(value, max) {
    let result = '', length = 0;
    for (const character of value) { if (length === max) break; result += character; length++; }
    return { value: result, length };
  }
  function excluded(element) {
    const chain = [];
    let current = element, result = false;
    while (current) {
      if (performance.now() > deadline || chain.length === MAX_DEPTH) { truncated = true; return true; }
      if (cache.has(current)) { result = cache.get(current); break; }
      chain.push(current);
      // SVG/XML tagName keeps lowercase spelling unlike HTML tagName.
      if (excludedTags.has(current.tagName.toUpperCase()) || current.hidden ||
          (current.getAttribute('aria-hidden') || '').trim().toLowerCase() === 'true' ||
          current.isContentEditable || (current.getAttribute('role') || '').trim().toLowerCase().split(/\s+/u).includes('textbox')) { result = true; break; }
      try {
        const style = getComputedStyle(current);
        if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || style.contentVisibility === 'hidden') { result = true; break; }
      } catch (_) { result = true; break; }
      current = current.parentElement;
    }
    // Only ancestors inspected up to a blocked node inherit the same result.
    for (const item of chain) cache.set(item, result);
    return result;
  }
  if (document.body) {
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      if (count === MAX_NODES || performance.now() > deadline) { truncated = true; break; }
      count++;
      if (!node.parentElement || excluded(node.parentElement)) continue;
      const remaining = MAX_CHARS - used;
      if (remaining <= 1) { truncated = true; break; }
      const original = node.nodeValue || '';
      // Slice before cleaning to bound work even on a multi-megabyte text node.
      const bounded = original.slice(0, remaining * 2 + 8);
      const value = clean(bounded).replace(/\s+/gu, ' ').trim();
      if (!value) { if (bounded.length < original.length) truncated = true; continue; }
      const part = take(value, remaining - (chunks.length ? 1 : 0));
      if (chunks.length) used++;
      chunks.push(part.value); used += part.length;
      if (bounded.length < original.length || part.value.length < value.length) { truncated = true; break; }
    }
  }
  const title = take(clean(String(document.title || '').slice(0, 808)).replace(/\s+/gu, ' ').trim(), 200).value;
  const url = String(location.href || '').slice(0, 8193);
  return JSON.stringify({ title, url, text: chunks.join('\n'), truncated });
})()"#;

/// The text the user selected in the page, in the same wire format as
/// [`EXTRACTION_SCRIPT`] (parse it with [`parse_snapshot`]). Only the document
/// selection counts: text selected inside form fields, editable regions and
/// password boxes is never part of `getSelection()` output here, and an empty
/// selection returns an empty `text`.
pub const SELECTION_SCRIPT: &str = r#"(() => {
  'use strict';
  const MAX_CHARS = 24000;
  const clean = value => value.replace(/\r\n?/g, '\n').replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/gu, '');
  function take(value, max) {
    let result = '', length = 0;
    for (const character of value) { if (length === max) break; result += character; length++; }
    return { value: result, length, cut: length === max && result.length < value.length };
  }
  let text = '', truncated = false;
  const selection = window.getSelection ? window.getSelection() : null;
  const focused = document.activeElement;
  const inField = focused && (focused.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(focused.tagName));
  if (selection && !selection.isCollapsed && !inField) {
    const raw = String(selection.toString()).slice(0, MAX_CHARS * 2 + 8);
    const part = take(clean(raw).trim(), MAX_CHARS);
    text = part.value;
    truncated = part.cut || raw.length === MAX_CHARS * 2 + 8;
  }
  const title = take(clean(String(document.title || '').slice(0, 808)).replace(/\s+/gu, ' ').trim(), 200).value;
  const url = String(location.href || '').slice(0, 8193);
  return JSON.stringify({ title, url, text, truncated });
})()"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn callback(value: serde_json::Value) -> String {
        serde_json::to_string(&value.to_string()).unwrap()
    }
    fn snapshot(text: String) -> serde_json::Value {
        json!({"title":"제목", "url":"https://example.com/page", "text":text, "truncated":false})
    }
    #[test]
    fn parses_one_string_wrapper_and_sanitizes_controls() {
        let mut value = snapshot("본문\r\n두줄\u{202e}\u{0000}".into());
        value["title"] = json!("  제목\u{202e}  두개 ");
        let result = parse_snapshot(&callback(value)).unwrap();
        assert_eq!(result.title, "제목 두개");
        assert_eq!(result.text, "본문\n두줄");
        assert!(!result.truncated);
    }
    #[test]
    fn unicode_scalar_bounds_are_enforced() {
        assert!(parse_snapshot(&callback(snapshot("😀".repeat(MAX_TEXT_CHARS)))).is_ok());
        assert!(parse_snapshot(&callback(snapshot("가".repeat(MAX_TEXT_CHARS + 1)))).is_err());
        let mut value = snapshot(String::new());
        value["title"] = json!("가".repeat(201));
        assert!(parse_snapshot(&callback(value)).is_err());
    }
    #[test]
    fn rejects_malformed_wrappers_and_fields() {
        let value = snapshot("text".into());
        for raw in [
            "null".to_string(),
            value.to_string(),
            serde_json::to_string(&callback(value.clone())).unwrap(),
            "\"{bad}\"".into(),
        ] {
            assert!(parse_snapshot(&raw).is_err(), "accepted {raw}");
        }
        let mut extra = value.clone();
        extra["cookies"] = json!("forbidden");
        assert!(parse_snapshot(&callback(extra)).is_err());
        let mut wrong = value.clone();
        wrong["truncated"] = json!("false");
        assert!(parse_snapshot(&callback(wrong)).is_err());
        assert!(parse_snapshot(&" ".repeat(MAX_CALLBACK_BYTES + 1)).is_err());
    }
    #[test]
    fn rejects_unsafe_or_oversized_addresses() {
        for address in [
            "javascript:alert(1)".to_string(),
            "https://user:secret@example.com/".into(),
            "https://example.com/\nspoof".into(),
            format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES)),
        ] {
            let mut value = snapshot(String::new());
            value["url"] = json!(address);
            assert!(parse_snapshot(&callback(value)).is_err());
        }
    }
}
