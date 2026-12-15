//! What a composer asks the browser, outside of any session
//! (docs/CEF_R5_CONTEXT.md, 4.1, 4.2 and 5.1): the tabs a message may name,
//! and the text the user selected in one of them.
//!
//! Neither is a tool call of the agent: the user's own screen asks, so no
//! permission evaluator is consulted. The address policy still holds: a tab
//! that shows a page of Naru or of the browser itself is not listed and
//! nothing is read from it. Both calls wait for the engine and belong on a
//! thread that may.

use super::engine::Endpoint;
use super::{BrowserHost, OpError};
use crate::agent_rt::attachments::{SourceKind, MAX_SELECTION_CHARS};
use crate::agent_url_policy as policy;
use serde_json::{json, Value};
use std::time::Duration;

/// The most tabs a list has.
pub const MAX_LISTED_TABS: usize = 200;
/// The longest wait for one answer of the engine.
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// The isolated world the selection is read in: the scripts of the page
/// cannot change what runs there.
const SELECTION_WORLD: &str = "naru-context";

/// A tab of the user a message may name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenTab {
    pub target_id: String,
    pub title: String,
    pub url: String,
    /// The tab the user is at.
    pub active: bool,
}

/// The text the user selected in a tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSelection {
    /// At most [`MAX_SELECTION_CHARS`] characters.
    pub text: String,
    /// `document`, or the kind of field the selection is in.
    pub source_kind: SourceKind,
    /// The number of characters of `text`.
    pub chars: usize,
    /// The selection was longer than what is kept.
    pub truncated: bool,
}

/// Reads the selection of the document it runs in. The focused element is
/// followed into open shadow roots. A text field gives the selected part of
/// its value; a password field gives nothing at all. What is far beyond the
/// limit is not copied out of the page.
pub const SELECTION_JS: &str = r#"(() => {
  'use strict';
  const HARD = 48008;
  let node = document.activeElement;
  while (node && node.shadowRoot && node.shadowRoot.activeElement) node = node.shadowRoot.activeElement;
  const tag = node && node.tagName ? String(node.tagName).toUpperCase() : '';
  let kind = 'document', raw = '', secret = false;
  if (tag === 'INPUT' || tag === 'TEXTAREA') {
    kind = tag === 'INPUT' ? 'input' : 'textarea';
    if (tag === 'INPUT' && String(node.type || '').toLowerCase() === 'password') {
      secret = true;
    } else {
      try {
        const start = node.selectionStart, end = node.selectionEnd;
        if (typeof start === 'number' && typeof end === 'number' && end > start) {
          raw = String(node.value).slice(start, Math.min(end, start + HARD));
        }
      } catch (error) { raw = ''; }
    }
  } else {
    if (node && node.isContentEditable) kind = 'contenteditable';
    const selection = window.getSelection ? window.getSelection() : null;
    if (selection && !selection.isCollapsed) raw = String(selection.toString()).slice(0, HARD);
  }
  return JSON.stringify({ text: secret ? '' : raw, sourceKind: kind, long: raw.length >= HARD });
})()"#;

/// Characters that are no part of a text a user reads: control characters
/// but the line break and the tab, and the marks that turn the direction of
/// writing.
fn excluded(c: char) -> bool {
    matches!(c,
        '\u{0000}'..='\u{0008}'
        | '\u{000b}'
        | '\u{000c}'
        | '\u{000e}'..='\u{001f}'
        | '\u{007f}'..='\u{009f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}')
}

/// The selection the script of [`SELECTION_JS`] reported: the value of its
/// evaluation, a JSON text. `None` when nothing is selected, and for
/// anything that is not such a report. The text is cleaned and cut here
/// again, whatever the page gave.
pub fn parse_selection(value: &Value) -> Option<PageSelection> {
    let report: Value = serde_json::from_str(value.as_str()?).ok()?;
    let raw = report["text"].as_str()?;
    // A selection is never the kind of a region or of an answer.
    let source_kind = report["sourceKind"]
        .as_str()
        .and_then(SourceKind::parse)
        .filter(|kind| !matches!(kind, SourceKind::Region | SourceKind::Chat))
        .unwrap_or_default();
    let cleaned: String = raw
        .replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|c| !excluded(*c))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    let mut chars = 0;
    let mut end = cleaned.len();
    let mut cut = false;
    for (at, _) in cleaned.char_indices() {
        if chars == MAX_SELECTION_CHARS {
            end = at;
            cut = true;
            break;
        }
        chars += 1;
    }
    Some(PageSelection {
        text: cleaned[..end].to_owned(),
        source_kind,
        chars,
        truncated: cut || report["long"] == true,
    })
}

impl BrowserHost {
    fn query_timeout(&self) -> Duration {
        self.options().command_timeout.min(QUERY_TIMEOUT)
    }

    /// The tabs of the user a message may name: those the agent could work
    /// with, at most [`MAX_LISTED_TABS`]. A page of Naru or of the browser
    /// itself is not among them.
    pub fn open_tabs(&self) -> Result<Vec<OpenTab>, OpError> {
        let engine = self.engine()?;
        let listed = self.ask("list_tabs", self.query_timeout(), None, |id| {
            engine.list_tabs(id)
        })?;
        let text = |tab: &Value, name: &str| tab[name].as_str().unwrap_or_default().to_owned();
        Ok(listed["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tab| {
                tab["targetId"].as_str().is_some_and(|id| !id.is_empty())
                    && policy::allowed_agent_url(tab["url"].as_str().unwrap_or_default())
            })
            .take(MAX_LISTED_TABS)
            .map(|tab| OpenTab {
                target_id: text(tab, "targetId"),
                title: text(tab, "title"),
                url: text(tab, "url"),
                active: tab["active"] == true,
            })
            .collect())
    }

    /// The text the user selected in a tab, read once in an isolated world
    /// of its main document. `None` when nothing is selected, when the
    /// selection is in a password field, and for a tab at an address the
    /// agent does not work on: nothing runs in such a page.
    pub fn read_selection(&self, target_id: &str) -> Result<Option<PageSelection>, OpError> {
        Ok(self
            .evaluate_selection(target_id, SELECTION_JS, None)?
            .as_ref()
            .and_then(parse_selection))
    }

    /// Let the user draw on the active web tab. The isolated-world picker
    /// removes itself after one minute or when the document is hidden.
    pub fn pick_region(&self, target_id: &str) -> Result<Option<Value>, OpError> {
        if !self
            .open_tabs()?
            .iter()
            .any(|tab| tab.active && tab.target_id == target_id)
        {
            return Ok(None);
        }
        self.evaluate_selection(
            target_id,
            include_str!("region-picker.js"),
            Some(Duration::from_secs(65)),
        )
    }

    fn evaluate_selection(
        &self,
        target_id: &str,
        expression: &str,
        interaction: Option<Duration>,
    ) -> Result<Option<Value>, OpError> {
        let engine = self.engine()?;
        let endpoint = Endpoint::Tab(target_id.to_owned());
        let timeout = self.query_timeout();
        let send = |method: &str, params: Value| {
            let sent = self.start(engine.as_ref(), &endpoint, None, method, params);
            self.wait(sent, timeout, None)
        };
        let probe_frames_clean = |ids: &[String]| -> Result<bool, OpError> {
            // G-3: 영역 캡처(pick_region) 전·후 모든 프레임과 열린 Shadow DOM에서 `[data-naru-vault]` 마커를 검증한다.
            for fid in ids {
                let probe_world = send(
                    "Page.createIsolatedWorld",
                    json!({"frameId": fid, "worldName": SELECTION_WORLD}),
                )?;
                let Some(probe_ctx) = probe_world["executionContextId"].as_i64() else {
                    return Ok(false);
                };
                let probe_req = self.start(
                    engine.as_ref(),
                    &endpoint,
                    None,
                    "Runtime.evaluate",
                    json!({
                        "expression": VAULT_MARKER_PROBE_JS,
                        "contextId": probe_ctx,
                        "returnByValue": true
                    }),
                );
                let probe_ans = self.wait(probe_req, timeout, None)?;
                if !probe_ans["exceptionDetails"].is_null() {
                    return Ok(false);
                }
                if probe_ans["result"].get("value").and_then(Value::as_bool) != Some(false) {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let tree = send("Page.getFrameTree", json!({}))?;
        let mut frame_ids = Vec::new();
        if !collect_allowed_frame_ids(&tree["frameTree"], &mut frame_ids) {
            return Ok(None);
        }
        let frame_id = frame_ids
            .first()
            .cloned()
            .ok_or_else(|| OpError::new("The tab did not report its main frame."))?;
        if interaction.is_some() && !probe_frames_clean(&frame_ids)? {
            return Ok(None);
        }
        let world = send(
            "Page.createIsolatedWorld",
            json!({"frameId": frame_id, "worldName": SELECTION_WORLD}),
        )?;
        let context = world["executionContextId"]
            .as_i64()
            .ok_or_else(|| OpError::new("The tab did not make an isolated world."))?;
        let mut params =
            json!({"expression":expression, "contextId":context, "returnByValue":true});
        if interaction.is_some() {
            params["awaitPromise"] = json!(true);
        }
        let request = self.start(engine.as_ref(), &endpoint, None, "Runtime.evaluate", params);
        let answer = self.wait(request, interaction.unwrap_or(timeout), None)?;
        if !answer["exceptionDetails"].is_null() {
            return Err(OpError::new("The selection could not be read."));
        }
        let extracted = answer["result"]
            .get("value")
            .filter(|value| !value.is_null())
            .cloned();
        if interaction.is_some() && extracted.is_some() {
            // 드래그 선택 도중 네비게이션/Vault 마운트 TOCTOU 차단.
            let post_tree = send("Page.getFrameTree", json!({}))?;
            let mut post_frame_ids = Vec::new();
            if !collect_allowed_frame_ids(&post_tree["frameTree"], &mut post_frame_ids) {
                return Ok(None);
            }
            if !probe_frames_clean(&post_frame_ids)? {
                return Ok(None);
            }
        }
        Ok(extracted)
    }
}

const VAULT_MARKER_PROBE_JS: &str = r#"(function(){
  try {
    var root = document.documentElement || document.body;
    if (!root) return false;
    var stack = [root];
    while (stack.length > 0) {
      var cur = stack.pop();
      if (cur && cur.hasAttribute && cur.hasAttribute('data-naru-vault')) return true;
      var kids = cur && cur.children ? cur.children : [];
      for (var i = 0; i < kids.length; i++) {
        stack.push(kids[i]);
      }
      if (cur && cur.shadowRoot) stack.push(cur.shadowRoot);
    }
    return false;
  } catch (_) { return true; }
})()"#;

fn collect_allowed_frame_ids(node: &Value, out: &mut Vec<String>) -> bool {
    let url = node["frame"]["url"].as_str().unwrap_or_default();
    if !policy::allowed_agent_url(url) {
        return false;
    }
    let Some(id) = node["frame"]["id"].as_str() else {
        return false;
    };
    out.push(id.to_owned());
    if let Some(children) = node["childFrames"].as_array() {
        for child in children {
            if !collect_allowed_frame_ids(child, out) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::fake::FakeEngine;
    use super::super::BrowserOptions;
    use super::*;
    use std::sync::{Arc, Mutex};

    fn report(text: &str, kind: &str, long: bool) -> Value {
        Value::String(json!({"text": text, "sourceKind": kind, "long": long}).to_string())
    }

    #[test]
    fn a_selection_report_is_read_by_where_it_was_made() {
        for (kind, expected) in [
            ("document", SourceKind::Document),
            ("input", SourceKind::Input),
            ("textarea", SourceKind::Textarea),
            ("contenteditable", SourceKind::Contenteditable),
            // Not the kind of a selection of a page.
            ("chat", SourceKind::Document),
            ("region", SourceKind::Document),
            ("nonsense", SourceKind::Document),
        ] {
            let selection = parse_selection(&report(
                "  고른 글\r\n둘째 줄\r셋째\u{0007} \u{202e}",
                kind,
                false,
            ))
            .unwrap();
            assert_eq!(selection.text, "고른 글\n둘째 줄\n셋째", "{kind}");
            assert_eq!(selection.source_kind, expected, "{kind}");
            assert_eq!(selection.chars, 12);
            assert!(!selection.truncated);
        }
        // Nothing selected, a password field, and what is no report.
        assert_eq!(parse_selection(&report("", "document", false)), None);
        assert_eq!(parse_selection(&report(" \n\t ", "textarea", false)), None);
        assert_eq!(parse_selection(&report("", "input", false)), None);
        assert_eq!(parse_selection(&Value::Null), None);
        assert_eq!(parse_selection(&json!({"text": "x"})), None);
        assert_eq!(parse_selection(&json!("not json")), None);
        assert_eq!(parse_selection(&json!("{\"text\": 5}")), None);
        // Without a kind it is a selection of the document.
        let bare = parse_selection(&json!("{\"text\": \"x\"}")).unwrap();
        assert_eq!(bare.source_kind, SourceKind::Document);
    }

    #[test]
    fn a_selection_is_cut_at_24000_characters() {
        let exact = parse_selection(&report(
            &"가".repeat(MAX_SELECTION_CHARS),
            "document",
            false,
        ))
        .unwrap();
        assert_eq!(exact.chars, MAX_SELECTION_CHARS);
        assert!(!exact.truncated);
        let long = parse_selection(&report(
            &format!("{}끝", "😀".repeat(MAX_SELECTION_CHARS)),
            "document",
            false,
        ))
        .unwrap();
        assert_eq!(long.chars, MAX_SELECTION_CHARS);
        assert_eq!(long.text.chars().count(), MAX_SELECTION_CHARS);
        assert!(long.truncated && !long.text.ends_with('끝'));
        // The page had more than the script copied.
        let told = parse_selection(&report("짧은 글", "document", true)).unwrap();
        assert!(told.truncated);
        assert_eq!(told.chars, 4);
    }

    #[test]
    fn the_script_reads_fields_and_never_a_password() {
        // The rules the script follows, as far as its text can show them.
        assert!(SELECTION_JS.is_ascii());
        assert!(SELECTION_JS.contains("=== 'password'"));
        assert!(SELECTION_JS.contains("secret ? '' : raw"));
        assert!(SELECTION_JS.contains("selectionStart"));
        assert!(SELECTION_JS.contains("isContentEditable"));
        assert!(SELECTION_JS.contains("shadowRoot.activeElement"));
    }

    fn host(engine: &Arc<FakeEngine>) -> Arc<BrowserHost> {
        let host = BrowserHost::new(BrowserOptions {
            command_timeout: Duration::from_secs(3),
            ..BrowserOptions::default()
        });
        host.attach_engine(Arc::new(Arc::clone(engine)));
        host
    }

    #[test]
    fn the_tabs_a_message_may_name_leave_out_the_pages_of_the_browser_itself() {
        let engine = FakeEngine::new();
        engine.add_tab("T1", "https://example.com/a", "첫 탭", false);
        engine.add_tab("T2", "chrome://settings/", "설정", false);
        engine.add_tab("T3", "https://naru-api.localhost/v1/state", "API", false);
        engine.add_tab(
            "T4",
            "chrome-extension://abcdefgh/conversation.html",
            "대화",
            false,
        );
        engine.add_tab("T5", "file:///C:/secret.txt", "파일", false);
        engine.add_tab("T6", "http://127.0.0.1:4000/form", "시험", true);
        engine.add_tab("T7", "about:blank", "", false);
        engine.add_tab("", "https://example.com/no-id", "id 없음", false);
        let host = host(&engine);
        assert_eq!(
            host.open_tabs().unwrap(),
            [
                OpenTab {
                    target_id: "T1".into(),
                    title: "첫 탭".into(),
                    url: "https://example.com/a".into(),
                    active: false,
                },
                OpenTab {
                    target_id: "T6".into(),
                    title: "시험".into(),
                    url: "http://127.0.0.1:4000/form".into(),
                    active: true,
                },
            ]
        );
        // No more than two hundred.
        for number in 0..MAX_LISTED_TABS + 20 {
            engine.add_tab(&format!("N{number}"), "https://example.org/", "많음", false);
        }
        assert_eq!(host.open_tabs().unwrap().len(), MAX_LISTED_TABS);
        // Without an engine nothing can be listed.
        let bare = BrowserHost::new(BrowserOptions::default());
        assert_eq!(
            bare.open_tabs().unwrap_err().message,
            super::super::NO_BROWSER
        );
        assert_eq!(
            bare.read_selection("T1").unwrap_err().message,
            super::super::NO_BROWSER
        );
    }

    #[test]
    fn a_selection_is_read_in_an_isolated_world_and_never_from_a_page_of_the_browser() {
        let engine = FakeEngine::new();
        engine.add_tab("T1", "https://example.com/a", "첫 탭", true);
        engine.add_tab("T2", "chrome://settings/", "설정", false);
        engine.add_tab("T3", "https://example.com/secret", "비밀번호", false);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        engine.on_tab(move |target, _, method, params| {
            if method != "Runtime.evaluate" {
                return None;
            }
            seen.lock().unwrap().push((target.to_owned(), params.clone()));
            let text = if target == "T3" { "" } else { "선택한 문장" };
            Some(Ok(json!({"result": {"type": "string",
                "value": json!({"text": text, "sourceKind": "input", "long": false}).to_string()}})))
        });
        let host = host(&engine);
        assert_eq!(
            host.read_selection("T1").unwrap(),
            Some(PageSelection {
                text: "선택한 문장".into(),
                source_kind: SourceKind::Input,
                chars: 6,
                truncated: false,
            })
        );
        assert_eq!(
            engine.tab_methods("T1"),
            [
                "Page.getFrameTree",
                "Page.createIsolatedWorld",
                "Runtime.evaluate"
            ]
        );
        assert_eq!(
            engine.tab_params("T1", "Page.createIsolatedWorld"),
            [json!({"frameId": "F-T1", "worldName": "naru-context"})]
        );
        let evaluated = asked.lock().unwrap().clone();
        assert_eq!(evaluated.len(), 1);
        assert_eq!(evaluated[0].1["expression"], SELECTION_JS);
        assert!(evaluated[0].1["contextId"].is_i64());
        assert_eq!(evaluated[0].1["returnByValue"], true);
        // A password field: the script reports nothing.
        assert_eq!(host.read_selection("T3").unwrap(), None);
        // A page of the browser: asked for its address and nothing more.
        assert_eq!(host.read_selection("T2").unwrap(), None);
        assert_eq!(engine.tab_methods("T2"), ["Page.getFrameTree"]);
        // A tab that is gone.
        assert!(host.read_selection("T9").is_err());
    }

    #[test]
    fn pick_region_blocks_vault_marker_mounted_during_drag_toctou() {
        let engine = FakeEngine::new();
        engine.add_tab("T1", "https://example.com/a", "첫 탭", true);
        let probe_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&probe_calls);
        engine.on_tab(move |_, _, method, params| {
            if method != "Runtime.evaluate" {
                return None;
            }
            let expr = params["expression"].as_str().unwrap_or_default();
            if expr == VAULT_MARKER_PROBE_JS {
                let n = calls_ref.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                // 1차(드래그 전)에는 깨끗함(false), 2차(드래그 완료 직후)에는 Vault 마커 마운트됨(true)
                return Some(Ok(json!({
                    "result": {"type": "boolean", "value": n >= 1}
                })));
            }
            Some(Ok(json!({
                "result": {"type": "object", "value": {"x": 10, "y": 10, "width": 50, "height": 50}}
            })))
        });
        let host = host(&engine);
        assert_eq!(host.pick_region("T1").unwrap(), None);
        assert_eq!(probe_calls.load(std::sync::atomic::Ordering::Acquire), 2);
        // 중복 ShadowRoot push 회귀 검증
        assert!(!VAULT_MARKER_PROBE_JS.contains("kids[i].shadowRoot"));
    }
}
